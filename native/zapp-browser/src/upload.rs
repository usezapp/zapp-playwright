//! The capture flow the extension and `src/reporter.js` use: draft, upload the video and the gzipped debugger
//! events, then publish. Same endpoints, same headers.

use std::io::Write;

use flate2::{Compression, write::GzEncoder};
use reqwest::{Client, Method};
use serde_json::{Value, json};

pub struct Report {
    pub title: String,
    pub description: String,
    pub environment: Value,
    pub video: Vec<u8>,
    pub events: Vec<Value>,
    pub duration_ms: f64,
}

struct Api<'a> {
    client: Client,
    url: &'a str,
    token: &'a str,
    workspace: &'a str,
}

impl Api<'_> {
    async fn call(&self, method: Method, path: &str, content_type: &str, body: Vec<u8>, idempotency: Option<String>) -> Result<Value, String> {
        let url = url::Url::parse(self.url).and_then(|base| base.join(path)).map_err(|e| format!("{path}: {e}"))?;
        let mut request = self
            .client
            .request(method, url)
            .bearer_auth(self.token)
            .header("X-Zapp-Workspace", self.workspace)
            .header("Content-Type", content_type)
            .body(body);
        if let Some(key) = idempotency {
            request = request.header("Idempotency-Key", key);
        }
        let response = request.send().await.map_err(|e| format!("{path}: {e}"))?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|e| format!("{path}: {e}"))?;
        let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(format!("{path}: {}", data["message"].as_str().map_or(format!("HTTP {}", status.as_u16()), str::to_owned)));
        }
        Ok(data)
    }
}

fn uuid() -> String {
    // A random v4 id from the process's randomness; the server only needs it unique per upload.
    let mut bytes = [0u8; 16];
    let state = std::collections::hash_map::RandomState::new();
    for (index, chunk) in bytes.chunks_mut(8).enumerate() {
        let hash = std::hash::BuildHasher::hash_one(&state, (index, std::time::SystemTime::now(), std::process::id()));
        chunk.copy_from_slice(&hash.to_le_bytes());
    }
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

pub struct Upload {
    key: String,
    id: Option<String>,
    ready_to_finalize: bool,
}

impl Default for Upload {
    fn default() -> Self {
        Self {
            key: uuid(),
            id: None,
            ready_to_finalize: false,
        }
    }
}

pub fn client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("configure HTTP client")
}

pub async fn publish(
    url: &str,
    token: &str,
    workspace: &str,
    report: Report,
    upload: &mut Upload,
) -> Result<(String, String), String> {
    let api = Api {
        client: client(),
        url,
        token,
        workspace,
    };
    let json_type = "application/json";
    if upload.id.is_none() {
        let draft = api
            .call(
                Method::POST,
                "/api/v1/captures/upload-sessions",
                json_type,
                json!({
                    "attachmentType": "video", "captureContentType": "video/webm", "hasDebuggerPayload": true,
                    "title": report.title, "description": report.description, "environment": report.environment,
                })
                .to_string()
                .into_bytes(),
                Some(upload.key.clone()),
            )
            .await?;
        let id = draft["bugReportId"]
            .as_str()
            .ok_or("upload-sessions: no bugReportId in the response")?;
        upload.id = Some(url::form_urlencoded::byte_serialize(id.as_bytes()).collect());
    }
    let id = upload
        .id
        .as_deref()
        .ok_or("The report draft was not created.")?;
    if !upload.ready_to_finalize {
        api.call(
            Method::PUT,
            &format!("/api/v1/captures/{id}/upload/capture"),
            "video/webm",
            report.video,
            None,
        )
        .await?;
        let mut payload = json!({ "events": report.events });
        let rounded = report.duration_ms.round();
        if rounded > 0.0 {
            payload["durationMs"] = json!(rounded as i64);
        }
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(payload.to_string().as_bytes())
            .map_err(|e| e.to_string())?;
        let gzipped = gzip.finish().map_err(|e| e.to_string())?;
        api.call(
            Method::PUT,
            &format!("/api/v1/captures/{id}/upload/debugger"),
            json_type,
            gzipped,
            None,
        )
        .await?;
        upload.ready_to_finalize = true;
    }
    let published = api
        .call(
            Method::POST,
            &format!("/api/v1/captures/{id}/finalize"),
            json_type,
            json!({ "debuggerContentEncoding": "gzip" })
                .to_string()
                .into_bytes(),
            None,
        )
        .await?;
    let link = published["shareUrl"]
        .as_str()
        .ok_or("finalize: no shareUrl in the response")?;
    Ok((id.to_owned(), link.to_owned()))
}

pub async fn save_test(
    url: &str,
    token: &str,
    workspace: &str,
    id: &str,
    test: &Value,
) -> Result<(), String> {
    let api = Api {
        client: client(),
        url,
        token,
        workspace,
    };
    api.call(
        Method::PUT,
        &format!("/api/v1/captures/{id}/browser-test"),
        "application/json",
        test.to_string().into_bytes(),
        None,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
async fn upload(url: &str, token: &str, workspace: &str, report: Report) -> Result<String, String> {
    publish(url, token, workspace, report, &mut Upload::default())
        .await
        .map(|(_, link)| link)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::fake::{Fake, ok};

    #[tokio::test]
    async fn upload_drafts_sends_the_video_and_gzipped_events_then_publishes() {
        let fake = Fake::start(|request| match request.path.as_str() {
            "/api/v1/captures/upload-sessions" => ok(r#"{"bugReportId":"r1"}"#),
            p if p.ends_with("/finalize") => ok(r#"{"shareUrl":"https://zapp.test/s/r1"}"#),
            _ => (204, String::new()),
        });
        let link = upload(&fake.origin, "zk_test", "w1", Report {
            title: "PASS · demo".into(), description: "d".into(), environment: json!({}), video: b"webm".to_vec(),
            events: vec![json!({ "category": "console", "kind": "console.log", "offsetMs": 5, "data": { "message": "hi" } })], duration_ms: 1234.4,
        })
        .await
        .unwrap();
        assert_eq!(link, "https://zapp.test/s/r1");
        let seen = fake.seen();
        let calls: Vec<String> = seen.iter().map(|call| format!("{} {}", call.method, call.path)).collect();
        assert_eq!(calls, ["POST /api/v1/captures/upload-sessions", "PUT /api/v1/captures/r1/upload/capture", "PUT /api/v1/captures/r1/upload/debugger", "POST /api/v1/captures/r1/finalize"]);
        assert!(seen.iter().all(|call| call.header("authorization") == Some("Bearer zk_test") && call.header("x-zapp-workspace") == Some("w1")));
        assert!(seen[0].header("idempotency-key").is_some());
        assert_eq!(seen[1].body_bytes, b"webm");
        let mut text = String::new();
        flate2::read::GzDecoder::new(&seen[2].body_bytes[..]).read_to_string(&mut text).unwrap();
        let payload: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((payload["durationMs"].as_i64(), payload["events"].as_array().map(Vec::len)), (Some(1234), Some(1)));
        assert_eq!(serde_json::from_str::<Value>(&seen[3].body).unwrap(), json!({ "debuggerContentEncoding": "gzip" }));
    }
}
