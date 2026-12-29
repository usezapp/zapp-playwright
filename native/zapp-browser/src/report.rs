//! Reading a report from its share link without a browser: a port of `src/report-read.js`.

use reqwest::Client;
use serde_json::{Value, json};
use url::Url;

use crate::auth::Config;

const ANONYMOUS_PAGE: u32 = 250;
const HOSTED_PAGE: u32 = 100;
const MAX_PAGES: usize = 40;
const BODY_CHARS: usize = 4000;

const PRIVATE: &str = "This report is not readable without signing in. Call login (or run `bunx @usezapp/playwright login`), then try again.";
const SIGN_IN: &str = "This needs a sign-in. Call login (or run `bunx @usezapp/playwright login`), then try again.";

#[derive(Debug, PartialEq)]
pub struct Link {
    pub origin: String,
    pub base: String,
    pub id: String,
    pub share_token: Option<String>,
}

pub fn parse_link(value: &str) -> Result<Link, String> {
    let url = Url::parse(value).map_err(|_| format!("{value} is not a valid absolute URL"))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        return Err("A report link must be an https URL.".to_owned());
    }
    let (prefix, id) = url
        .path()
        .trim_end_matches('/')
        .rsplit_once("/s/")
        .filter(|(_, id)| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()))
        .ok_or("This is not a Zapp report link; it should end in /s/<id>.")?;
    let share_token = url
        .fragment()
        .and_then(|fragment| url::form_urlencoded::parse(fragment.as_bytes()).find(|(key, _)| key == "share").map(|(_, token)| token.into_owned()))
        .filter(|token| !token.is_empty());
    let origin = url.origin().ascii_serialization();
    Ok(Link { base: format!("{origin}{prefix}"), origin, id: id.to_owned(), share_token })
}

pub fn is_failed_request(data: &Value) -> bool {
    let status = data["status"].as_i64().or_else(|| data["statusCode"].as_i64());
    let answered = status.is_some_and(|status| status < 400);
    (data["failed"] == true && !answered) || status.is_some_and(|status| status >= 400)
}

fn clock(offset_ms: i64) -> String {
    let seconds = offset_ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn trim_body(body: &Value) -> Value {
    if body["state"] != "captured" {
        return body.clone();
    }
    let text = match &body["value"] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.chars().count() <= BODY_CHARS {
        return body.clone();
    }
    let mut trimmed = body.clone();
    trimmed["value"] = json!(format!("{}… (trimmed)", text.chars().take(BODY_CHARS).collect::<String>()));
    trimmed
}

fn query(params: &[(&str, Option<String>)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        if let Some(value) = value.as_deref().filter(|value| !value.is_empty()) {
            serializer.append_pair(key, value);
        }
    }
    let query = serializer.finish();
    if query.is_empty() { query } else { format!("?{query}") }
}

pub fn ffmpeg_args(url: &str, seconds: f64) -> Result<Vec<String>, String> {
    let parsed = Url::parse(url).map_err(|_| "The recording URL is not valid.".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("The recording must be an http(s) URL.".to_owned());
    }
    Ok(["-v", "error", "-protocol_whitelist", "https,http,tls,tcp,crypto", "-ss", &seconds.to_string(), "-i", url, "-frames:v", "1", "-vf", "scale='min(1280,iw)':-2", "-f", "image2pipe", "-vcodec", "png", "-"]
        .into_iter()
        .map(str::to_owned)
        .collect())
}

async fn extract_frame(url: &str, seconds: f64) -> Result<Vec<u8>, String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        tokio::process::Command::new("ffmpeg").args(ffmpeg_args(url, seconds)?).stdin(std::process::Stdio::null()).kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| "ffmpeg took too long to read the recording.".to_owned())?
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound { "ffmpeg was not found. Ask the user to install it (for example `brew install ffmpeg`), then try again.".to_owned() } else { error.to_string() }
    })?;
    if output.stdout.is_empty() {
        let last = String::from_utf8_lossy(&output.stderr).trim().lines().last().unwrap_or("ffmpeg gave nothing").to_owned();
        return Err(format!("No frame could be read at that time: {last}"));
    }
    Ok(output.stdout)
}

pub struct Reader {
    client: Client,
    link: Link,
    token: Option<String>,
}

impl Reader {
    pub fn new(url: &str, config: &Config) -> Result<Self, String> {
        let link = parse_link(url)?;
        let same_server = config.url.as_deref().and_then(|url| Url::parse(url).ok()).is_some_and(|url| url.origin().ascii_serialization() == link.origin);
        let token = config.token.clone().filter(|_| same_server);
        let client = Client::builder().redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())?;
        Ok(Self { client, link, token })
    }

    fn hosted(&self) -> bool {
        self.token.is_some()
    }

    fn page_size(&self) -> u32 {
        if self.hosted() { HOSTED_PAGE } else { ANONYMOUS_PAGE }
    }

    async fn get(&self, path: &str) -> Result<Value, String> {
        let url = format!("{}/api/v1/reports/{}{path}", self.link.base, self.link.id);
        let mut request = self.client.get(url).header("Accept", "application/json");
        if let Some(share) = &self.link.share_token {
            request = request.header("X-Zapp-Share-Token", share);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        match response.status().as_u16() {
            401 | 403 | 404 => Err(PRIVATE.to_owned()),
            status if !(200..300).contains(&status) => Err(format!("The report API answered HTTP {status}.")),
            _ => response.json().await.map_err(|e| e.to_string()),
        }
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        let token = self.token.as_deref().ok_or(SIGN_IN)?;
        let mut arguments = json!({ "reportId": self.link.id });
        if let (Some(target), Some(extra)) = (arguments.as_object_mut(), args.as_object()) {
            target.extend(extra.clone());
        }
        let response = self
            .client
            .post(format!("{}/mcp", self.link.base))
            .bearer_auth(token)
            .header("Accept", "application/json")
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": arguments } }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        match response.status().as_u16() {
            401 | 403 => return Err(PRIVATE.to_owned()),
            status if !(200..300).contains(&status) => return Err(format!("Zapp answered HTTP {status}.")),
            _ => {}
        }
        let body: Value = response.json().await.map_err(|e| e.to_string())?;
        if let Some(message) = body["error"]["message"].as_str() {
            return Err(message.to_owned());
        }
        if body["result"]["isError"] == true {
            return Err(body["result"]["content"][0]["text"].as_str().unwrap_or("The report could not be read.").to_owned());
        }
        Ok(body["result"]["structuredContent"].clone())
    }

    async fn page(&self, category: &str, text: Option<&str>, cursor: Option<&str>) -> Result<Value, String> {
        if self.hosted() {
            let mut args = json!({ "limit": HOSTED_PAGE });
            if category != "network" {
                args["category"] = json!(category);
            }
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                args["text"] = json!(text);
            }
            if let Some(cursor) = cursor {
                args["cursor"] = json!(cursor);
            }
            return self.call(if category == "network" { "list_network_requests" } else { "list_report_events" }, args).await;
        }
        let search = query(&[("category", Some(category.to_owned())), ("search", text.map(str::to_owned)), ("limit", Some(ANONYMOUS_PAGE.to_string())), ("cursor", cursor.map(str::to_owned))]);
        self.get(&format!("/events{search}")).await
    }

    async fn scan(&self, category: &str, text: Option<&str>, limit: usize, keep: impl Fn(&Value) -> bool) -> Result<(Vec<Value>, bool, Value), String> {
        let (mut items, mut cursor, mut summary) = (Vec::new(), None::<String>, Value::Null);
        for _ in 0..MAX_PAGES {
            let page = self.page(category, text, cursor.as_deref()).await?;
            if summary.is_null() {
                summary = page["summary"].clone();
            }
            for item in page["items"].as_array().into_iter().flatten() {
                if items.len() < limit && keep(item) {
                    items.push(item.clone());
                }
            }
            cursor = page["nextCursor"].as_str().filter(|_| items.len() < limit).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok((items, cursor.is_some(), summary))
    }

    pub async fn report(&self) -> Result<Value, String> {
        let (mut report, summary) = if self.hosted() {
            let mut data = self.call("get_report", json!({})).await?;
            let summary = data.as_object_mut().and_then(|map| map.remove("summary")).unwrap_or(Value::Null);
            (data, summary)
        } else {
            let report = self.get("").await?;
            let page = self.get(&format!("/events{}", query(&[("category", Some("action".to_owned())), ("limit", Some("1".to_owned()))]))).await.ok();
            let summary = page.map(|page| page["summary"].clone()).unwrap_or(Value::Null);
            let pick = |key: &str| report[key].clone();
            (json!({
                "id": pick("id"), "title": pick("title"), "description": pick("description"), "createdAt": pick("createdAt"), "visibility": pick("visibility"),
                "reporter": pick("reporter"), "environment": pick("environment"), "preRollMs": report["preRollMs"].as_i64().unwrap_or(0), "debuggerStatus": pick("debuggerStatus"),
            }), summary)
        };
        if !summary.is_null() {
            let failures: Vec<Value> = summary["failures"].as_array().into_iter().flatten().map(|failure| {
                let mut failure = failure.clone();
                failure["at"] = json!(clock(failure["offsetMs"].as_i64().unwrap_or(0)));
                failure
            }).collect();
            report["diagnosis"] = json!({
                "consoleErrors": summary["consoleErrors"], "failedRequests": summary["failedRequests"], "firstError": summary["firstError"],
                "failedStep": summary["failedStep"], "lastAction": summary["lastAction"], "failures": failures,
            });
        }
        Ok(report)
    }

    pub async fn actions(&self, limit: usize) -> Result<Value, String> {
        let (items, truncated, _) = self.scan("action", None, limit, |_| true).await?;
        let actions: Vec<Value> = items.iter().map(|item| {
            let (offset, data) = (item["offsetMs"].as_i64().unwrap_or(0), &item["data"]);
            json!({ "id": item["id"], "at": clock(offset), "offsetMs": offset, "label": data["targetLabel"], "type": data["type"], "failed": data["failed"], "message": data["message"], "durationMs": data["durationMs"] })
        }).collect();
        Ok(json!({ "count": actions.len(), "truncated": truncated, "actions": actions }))
    }

    pub async fn console_logs(&self, level: Option<&str>, search: Option<&str>, limit: usize) -> Result<Value, String> {
        let (items, truncated, _) = self.scan("console", search, limit, |item| level.is_none_or(|level| item["data"]["level"] == level)).await?;
        let logs: Vec<Value> = items.iter().map(|item| {
            let offset = item["offsetMs"].as_i64().unwrap_or(0);
            json!({ "id": item["id"], "at": clock(offset), "offsetMs": offset, "level": item["data"]["level"], "message": item["data"]["message"] })
        }).collect();
        Ok(json!({ "count": logs.len(), "truncated": truncated, "logs": logs }))
    }

    pub async fn network(&self, failed_only: bool, search: Option<&str>, limit: usize) -> Result<Value, String> {
        let (items, truncated, summary) = self.scan("network", search, limit, |item| !failed_only || is_failed_request(&item["data"])).await?;
        let requests: Vec<Value> = items.iter().map(|item| {
            let (offset, data) = (item["offsetMs"].as_i64().unwrap_or(0), &item["data"]);
            let status = if data["status"].is_null() && data["failed"] == true { json!("failed") } else { data["status"].clone() };
            json!({ "id": item["id"], "at": clock(offset), "offsetMs": offset, "method": data["method"], "status": status, "url": data["url"], "resourceType": data["resourceType"], "durationMs": data["durationMs"] })
        }).collect();
        Ok(json!({ "count": requests.len(), "truncated": truncated, "failedRequestsInReport": summary["failedRequests"], "requests": requests }))
    }

    pub async fn request(&self, request_id: &str) -> Result<Value, String> {
        let id = if request_id.contains(':') { request_id.to_owned() } else { format!("{}:{request_id}", self.link.id) };
        let detail = if self.hosted() {
            self.call("get_network_request", json!({ "requestId": id })).await?
        } else {
            self.get(&format!("/network/{}", url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>())).await?
        };
        let (event, details) = (&detail["event"], &detail["details"]);
        let mut out = json!({ "id": event["id"], "at": clock(event["offsetMs"].as_i64().unwrap_or(0)) });
        if let (Some(target), Some(data)) = (out.as_object_mut(), event["data"].as_object()) {
            target.extend(data.clone());
        }
        for side in ["request", "response"] {
            if !details[side].is_null() {
                let mut part = details[side].clone();
                part["body"] = trim_body(&details[side]["body"]);
                out[side] = part;
            }
        }
        out["timing"] = details["timing"].clone();
        Ok(out)
    }

    pub async fn steps(&self) -> Result<Value, String> {
        self.call("get_user_steps", json!({})).await
    }

    pub async fn chapters(&self) -> Result<Value, String> {
        self.call("get_report_chapters", json!({})).await
    }

    pub async fn screens(&self) -> Result<Value, String> {
        self.call("list_screens", json!({})).await
    }

    pub async fn screen_at(&self, at_ms: i64) -> Result<Value, String> {
        self.call("get_screen_at", json!({ "atMs": at_ms })).await
    }

    pub async fn frame(&self, at_ms: i64) -> Result<String, String> {
        use base64::Engine;
        let report = if self.hosted() {
            let report = self.call("get_report", json!({})).await?;
            if report["videoUrl"].is_null() {
                return Err("This Zapp server does not give agents the recording yet. It needs an update.".to_owned());
            }
            json!({ "url": report["videoUrl"], "type": report["attachmentType"], "preRollMs": report["preRollMs"] })
        } else {
            let report = self.get("").await?;
            json!({ "url": report["attachmentUrl"], "type": report["attachmentType"], "preRollMs": report["preRollMs"] })
        };
        let url = report["url"].as_str().unwrap_or_default();
        let seconds = if report["type"] == "video" { (at_ms - report["preRollMs"].as_i64().unwrap_or(0)).max(0) as f64 / 1000.0 } else { 0.0 };
        let png = extract_frame(url, seconds).await?;
        Ok(base64::engine::general_purpose::STANDARD.encode(png))
    }

    pub async fn comment(&self, body: &str, offset_ms: Option<i64>) -> Result<Value, String> {
        let mut args = json!({ "body": body });
        if let Some(offset) = offset_ms {
            args["offsetMs"] = json!(offset);
        }
        self.call("add_comment", args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_link_gives_the_origin_the_id_and_the_share_token() {
        assert_eq!(
            parse_link("https://7rfq6.usezapp.app/app/s/4BVXW3FJA5CB21ANC347Z9MQ45").unwrap(),
            Link { origin: "https://7rfq6.usezapp.app".into(), base: "https://7rfq6.usezapp.app/app".into(), id: "4BVXW3FJA5CB21ANC347Z9MQ45".into(), share_token: None }
        );
        assert_eq!(parse_link("https://zapp.test/s/ABC123/#share=tok").unwrap().share_token.as_deref(), Some("tok"));
        assert_eq!(parse_link("http://localhost:3000/app/s/ABC").unwrap().origin, "http://localhost:3000");
        assert_eq!(parse_link("https://zapp.test/s/ABC").unwrap().base, "https://zapp.test");
    }

    #[test]
    fn only_report_links_on_https_or_localhost_are_read() {
        assert!(parse_link("nope").unwrap_err().contains("not a valid absolute URL"));
        assert!(parse_link("http://zapp.test/s/ABC").unwrap_err().contains("https"));
        assert!(parse_link("file:///etc/passwd").unwrap_err().contains("https"));
        assert!(parse_link("https://zapp.test/app/reports").unwrap_err().contains("not a Zapp report link"));
    }

    #[test]
    fn ffmpeg_only_opens_http_and_seeks_before_it_reads() {
        let args = ffmpeg_args("https://media.test/v.webm?sig=1", 12.5).unwrap();
        let at = |flag: &str| args.iter().position(|arg| arg == flag).unwrap();
        assert_eq!(args[at("-protocol_whitelist") + 1], "https,http,tls,tcp,crypto");
        assert!(at("-ss") < at("-i"));
        assert_eq!(args[at("-ss") + 1], "12.5");
        assert!(ffmpeg_args("file:///etc/passwd", 0.0).unwrap_err().contains("http(s)"));
    }

    #[test]
    fn a_request_that_got_a_2xx_or_3xx_answer_is_not_a_failure() {
        assert!(!is_failed_request(&json!({ "status": 206, "failed": true })));
        assert!(!is_failed_request(&json!({ "status": 200 })));
        assert!(is_failed_request(&json!({ "failed": true })));
        assert!(is_failed_request(&json!({ "status": 404 })));
        assert!(is_failed_request(&json!({ "status": 500, "failed": true })));
    }

    #[test]
    fn the_sign_in_is_only_used_on_the_server_it_belongs_to() {
        let config = |url: &str| Config { url: Some(url.to_owned()), token: Some("zk_secret".into()), workspace: None };
        assert!(Reader::new("https://zapp.test/app/s/ABC", &config("https://zapp.test/app")).unwrap().hosted());
        assert!(!Reader::new("https://elsewhere.test/app/s/ABC", &config("https://zapp.test/app")).unwrap().hosted());
        assert!(!Reader::new("https://zapp.test/app/s/ABC", &Config::default()).unwrap().hosted());
    }

    #[tokio::test]
    async fn a_report_is_read_from_the_path_its_link_is_under() {
        let fake = crate::fake::Fake::start(|_| crate::fake::ok(r#"{"result":{"structuredContent":{"id":"ABC"}}}"#));
        let signed_in = Config { url: Some(format!("{}/app", fake.origin)), token: Some("zk_secret".into()), workspace: None };
        for (link, config) in [("/app/s/ABC", &signed_in), ("/app/s/ABC", &Config::default()), ("/s/ABC", &signed_in)] {
            let reader = Reader::new(&format!("{}{link}", fake.origin), config).unwrap();
            if reader.hosted() { reader.call("get_report", json!({})).await.unwrap() } else { reader.get("").await.unwrap() };
        }
        let paths: Vec<String> = fake.seen().into_iter().map(|request| request.path).collect();
        assert_eq!(paths, ["/app/mcp", "/app/api/v1/reports/ABC", "/mcp"]);
    }
}
