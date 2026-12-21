//! End to end: the real binary over stdio, a real Chrome, ffmpeg, `example/server.js`, and a fake Zapp that records
//! the upload. Skips (passes with a note) when Chrome, ffmpeg or node is missing.

#[path = "../src/fake.rs"]
#[allow(dead_code)]
mod fake;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use serde_json::{Value, json};

fn available(program: &str, flag: &str) -> bool {
    Command::new(program).arg(flag).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Client {
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        writeln!(self.stdin, "{}", json!({ "jsonrpc": "2.0", "id": self.next, "method": method, "params": params })).unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line}"))
    }

    /// (is_error, the tool's JSON result, or its text when it is not JSON)
    fn call(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let response = self.request("tools/call", json!({ "name": name, "arguments": arguments }));
        let content = &response["result"]["content"][0];
        if content["type"] == "image" {
            return (false, json!({ "image": content["data"].as_str().map_or(0, str::len) }));
        }
        let text = content["text"].as_str().unwrap_or_default();
        (response["result"]["isError"] == true, serde_json::from_str(text).unwrap_or_else(|_| json!(text)))
    }
}

/// The server under test, always headless, signed in to the fake Zapp.
fn spawn_client(zapp: &str) -> Client {
    let mut child = Command::new(env!("CARGO_BIN_EXE_zapp-browser"))
        .env("ZAPP_URL", zapp).env("ZAPP_TOKEN", "zk_test").env("ZAPP_WORKSPACE", "w1").env("ZAPP_CONFIG_DIR", "/nonexistent")
        .env_remove("ZAPP_HEADED")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let (stdin, stdout) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
    Client { child, stdin, stdout, next: 0 }
}

impl Client {
    /// Asks the server to stop the way a terminal or a parent does, and waits for it to leave.
    fn terminate(&mut self) -> bool {
        let _ = Command::new("kill").arg("-TERM").arg(self.child.id().to_string()).status();
        for _ in 0..150 {
            if self.child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Stop it gracefully so a failed test does not leave Chrome running; kill it if it does not leave.
        if !self.terminate() {
            let _ = self.child.kill();
        }
    }
}

const FORM_SERVER: &str = r#"
const page = `<label>Secret<input></label><button onclick="fetch('/save',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({secret:document.querySelector('input').value,keep:'visible'})})">Send</button>`
require('node:http').createServer((request, response) => {
  if (request.method === 'POST') { request.resume(); return response.end('{}') }
  response.setHeader('Content-Type', 'text/html')
  response.end(page)
}).listen(Number(process.env.PORT), '127.0.0.1')
"#;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn wait_for(url: &str) {
    for _ in 0..100 {
        if std::net::TcpStream::connect(url).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("{url} did not start");
}

#[test]
fn a_session_against_the_example_app_records_steps_and_uploads_once() {
    let chrome = chromiumoxide::detection::default_executable(Default::default());
    if chrome.is_err() || !available("ffmpeg", "-version") || !available("node", "--version") {
        eprintln!("skipped: needs Chrome, ffmpeg and node");
        return;
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let port = free_port();
    let app = Command::new("node").arg(repo.join("example/server.js")).env("PORT", port.to_string()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let _app = Kill(app);
    wait_for(&format!("127.0.0.1:{port}"));
    let base = format!("http://127.0.0.1:{port}");

    // A page that posts what was typed in: the typed value must not reach the report.
    let form_port = free_port();
    let form = Command::new("node")
        .args(["-e", FORM_SERVER])
        .env("PORT", form_port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _form = Kill(form);
    wait_for(&format!("127.0.0.1:{form_port}"));
    let form_origin = format!("http://127.0.0.1:{form_port}");
    let zapp = fake::Fake::start(|request| match request.path.as_str() {
        "/api/v1/captures/upload-sessions" => fake::ok(r#"{"bugReportId":"r1"}"#),
        p if p.ends_with("/finalize") => fake::ok(r#"{"shareUrl":"https://zapp.test/s/e2e"}"#),
        _ => (204, String::new()),
    });

    let mut client = spawn_client(&zapp.origin);

    assert_eq!(client.request("tools/list", json!({}))["result"]["tools"].as_array().unwrap().len(), 24);
    let (error, started) = client.call("start_session", json!({ "url": base, "title": "Orders load" }));
    assert!(!error, "{started}");
    assert_eq!(started["started"], true);
    assert!(client.call("start_session", json!({ "url": base, "title": "again" })).1.as_str().unwrap().contains("already running"));

    let (_, snapshot) = client.call("snapshot", json!({}));
    assert!(snapshot["tree"].as_str().unwrap().contains(r#"button "Load orders""#), "{snapshot}");
    assert!(snapshot["testIds"].as_array().unwrap().iter().any(|item| item["testId"] == "load"));
    assert!(client.call("screenshot", json!({})).1["image"].as_i64().unwrap() > 1000);

    client.call("note", json!({ "text": "Loading the orders list" }));
    assert_eq!(client.call("click", json!({ "target": { "role": "button", "name": "Load orders" } })).1["clicked"], true);
    assert_eq!(client.call("expect", json!({ "target": { "testId": "orders" }, "text": "#1002 Grinder" })).1["pass"], true);
    let (_, missing) = client.call("expect", json!({ "target": { "text": "Nothing like this" }, "visible": true }));
    assert_eq!(missing["pass"], false);
    assert!(missing["message"].is_string());
    assert_eq!(client.call("expect", json!({ "url": "/nowhere" })).1["pass"], false);
    let (error, message) = client.call("click", json!({ "target": { "testId": "absent" } }));
    assert!(error && message.as_str().unwrap().contains("Timeout"), "{message}");
    let (error, message) = client.call("click", json!({ "target": { "selector": "li" } }));
    assert!(error && message.as_str().unwrap().contains("strict mode violation"), "{message}");

    for bad in ["data:text/html,<p>x</p>", "file:///etc/hosts", "javascript:alert(1)", "chrome://version", "about:srcdoc", "nonsense"] {
        assert!(client.call("navigate", json!({ "url": bad })).0, "{bad}");
    }
    assert!(!client.call("navigate", json!({ "url": "about:blank" })).0);

    assert!(!client.call("navigate", json!({ "url": format!("{form_origin}/") })).0);
    assert_eq!(client.call("fill", json!({ "target": { "label": "Secret" }, "value": "hunter2-password" })).1["filled"], true);
    assert_eq!(client.call("click", json!({ "target": { "role": "button", "name": "Send" } })).1["clicked"], true);
    assert_eq!(client.call("press", json!({ "key": "Enter" })).1["pressed"], "Enter");
    // An agent is slower than this test: leave the page time to finish its requests before navigating away.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let (_, selected) = client.call("navigate", json!({ "url": format!("{base}/") }));
    assert!(selected["url"].is_string());

    let (error, done) = client.call("finish", json!({ "verdict": "pass", "summary": "Orders show up." }));
    assert!(!error, "{done}");
    assert_eq!((done["url"].as_str(), done["verdict"].as_str()), (Some("https://zapp.test/s/e2e"), Some("pass")));
    assert_eq!(done["assertions"], json!({ "passed": 1, "failed": 2 }));
    assert!(done["summary"].as_str().unwrap().contains("writes: POST /save 200"), "{done}");

    let seen = zapp.seen();
    let calls: Vec<String> = seen.iter().map(|call| format!("{} {}", call.method, call.path)).collect();
    assert_eq!(calls, ["POST /api/v1/captures/upload-sessions", "PUT /api/v1/captures/r1/upload/capture", "PUT /api/v1/captures/r1/upload/debugger", "POST /api/v1/captures/r1/finalize"]);
    assert!(seen.iter().all(|call| call.header("authorization") == Some("Bearer zk_test") && call.header("x-zapp-workspace") == Some("w1")));
    let draft: Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!(draft["title"], "PASS · Orders load");
    assert_eq!(draft["environment"]["browser"], "chromium");
    assert!(draft["environment"]["capturedAt"].as_str().unwrap().ends_with('Z'));
    assert!(seen[1].body_bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]), "the video is a WebM (EBML) file");
    let mut text = String::new();
    flate2::read::GzDecoder::new(&seen[2].body_bytes[..]).read_to_string(&mut text).unwrap();
    assert!(!text.contains("hunter2"), "a filled value reached the upload");
    let payload: Value = serde_json::from_str(&text).unwrap();
    let events = payload["events"].as_array().unwrap();
    let steps: Vec<(String, String, bool)> = events
        .iter()
        .filter(|event| event["category"] == "action")
        .map(|event| (event["kind"].as_str().unwrap().to_owned(), event["data"]["targetLabel"].as_str().unwrap().to_owned(), event["data"]["failed"] == true))
        .collect();
    let expected = [
        ("action.api", format!("goto {base}/"), false),
        ("action.step", "Note: Loading the orders list".to_owned(), false),
        ("action.api", r#"click getByRole("button", { name: "Load orders" })"#.to_owned(), false),
        ("action.expect", r##"expect getByTestId("orders") contains "#1002 Grinder""##.to_owned(), false),
        ("action.expect", r#"expect getByText("Nothing like this") visible"#.to_owned(), true),
    ];
    for (index, (kind, label, failed)) in expected.iter().enumerate() {
        assert_eq!(&steps[index], &(kind.to_string(), label.clone(), *failed), "step {index}");
    }
    assert!(steps.iter().any(|(kind, label, failed)| kind == "action.api" && label.starts_with(r#"fill getByLabel("Secret")"#) && !failed));
    assert!(steps.last().unwrap().1.starts_with("Verdict PASS: Orders show up."));
    assert!(events.iter().any(|event| event["category"] == "network" && event["data"]["url"].as_str().is_some_and(|url| url.ends_with("/api/orders")) && event["data"]["resourceType"] == "Fetch"));
    let orders = events.iter().find(|event| event["data"]["url"].as_str().is_some_and(|url| url.ends_with("/api/orders"))).unwrap();
    assert_eq!(orders["details"]["response"]["body"]["state"], "captured");
    assert!(events.iter().any(|event| event["category"] == "console" && event["data"]["message"] == "loading orders"));
    let post = events.iter().find(|event| event["details"]["request"]["method"] == "POST" && event["data"]["url"].as_str().is_some_and(|url| url.ends_with("/save"))).unwrap();
    assert_eq!(post["details"]["request"]["body"]["value"], json!({ "secret": "[REDACTED]", "keep": "visible" }));
    let offsets: Vec<u64> = events.iter().map(|event| event["offsetMs"].as_u64().unwrap()).collect();
    assert!(offsets.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(client.call("cancel", json!({})).1["cancelled"], false, "the session is over after finish");

    // A terminate signal in the middle of a session closes Chrome and removes the session's folder.
    let mut second = spawn_client(&zapp.origin);
    assert!(!second.call("start_session", json!({ "url": "about:blank", "title": "Signal" })).0);
    let prefix = format!("zapp-session-{}-", second.child.id());
    assert!(std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)));
    assert!(second.terminate(), "the server did not exit on SIGTERM");
    assert!(!std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)), "the session folder was left behind");
}

#[test]
fn a_guide_session_turns_each_action_into_a_step_and_creates_the_notes() {
    let chrome = chromiumoxide::detection::default_executable(Default::default());
    if chrome.is_err() || !available("node", "--version") {
        eprintln!("skipped: needs Chrome and node");
        return;
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let port = free_port();
    let app = Command::new("node").arg(repo.join("example/server.js")).env("PORT", port.to_string()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let _app = Kill(app);
    wait_for(&format!("127.0.0.1:{port}"));
    let base = format!("http://127.0.0.1:{port}");
    let zapp = fake::Fake::start(|request| match request.path.as_str() {
        "/api/v1/captures/upload-sessions" => fake::ok(r#"{"bugReportId":"g1"}"#),
        p if p.ends_with("/finalize") => fake::ok(r#"{"shareUrl":"https://zapp.test/app/s/g1"}"#),
        _ => (204, String::new()),
    });
    let mut client = spawn_client(&zapp.origin);

    let (error, started) = client.call("start_session", json!({ "url": base, "title": "Load the orders", "mode": "guide" }));
    assert!(!error, "{started}");
    assert_eq!((started["started"].as_bool(), started["step"].as_i64()), (Some(true), Some(1)));
    client.call("note", json!({ "text": "This fetches the list.", "title": "Load the orders" }));
    assert_eq!(client.call("click", json!({ "target": { "role": "button", "name": "Load orders" } })).1["step"], 2);
    assert_eq!(client.call("expect", json!({ "target": { "testId": "orders" }, "text": "#1002 Grinder" })).1["pass"], true);
    client.call("note", json!({ "text": "Every order is listed now." }));
    assert!(client.call("note", json!({ "text": "  " })).1.as_str().unwrap().contains("needs some text"));

    let (error, done) = client.call("finish", json!({ "summary": "How to load the orders" }));
    assert!(!error, "{done}");
    assert_eq!(done, json!({ "url": "https://zapp.test/app/s/g1", "notesUrl": "https://zapp.test/app/n/g1", "steps": 3 }));

    let seen = zapp.seen();
    let calls: Vec<String> = seen.iter().map(|call| format!("{} {}", call.method, call.path)).collect();
    assert_eq!(calls, [
        "POST /api/v1/captures/upload-sessions", "PUT /api/v1/captures/g1/upload/capture", "PUT /api/v1/captures/g1/upload/screenshot-0",
        "PUT /api/v1/captures/g1/upload/debugger", "POST /api/v1/captures/g1/finalize", "PUT /api/v1/reports/g1/note",
    ]);
    let draft: Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!((draft["attachmentType"].as_str(), draft["additionalScreenshotCount"].as_i64(), draft["title"].as_str()), (Some("screenshot"), Some(1), Some("Load the orders")));
    assert!(seen[1].body_bytes.starts_with(&[0x89, b'P', b'N', b'G']) && seen[2].body_bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    let note: Value = serde_json::from_str(&seen[5].body).unwrap();
    let steps = note["steps"].as_array().unwrap();
    assert!(steps[0]["title"].as_str().unwrap().starts_with("Go to 127.0.0.1"));
    assert_eq!((steps[1]["title"].as_str(), steps[1]["text"].as_str()), (Some("Load the orders"), Some("This fetches the list.")));
    let (x, y) = (steps[1]["mark"]["x"].as_f64().unwrap(), steps[1]["mark"]["y"].as_f64().unwrap());
    assert!(x > 0.0 && x < 1.0 && y > 0.0 && y < 1.0);
    assert_eq!((steps[2]["image"].is_null(), steps[2]["text"].as_str()), (true, Some("Every order is listed now.")));
    assert_eq!(client.call("cancel", json!({})).1["cancelled"], false);
}

/// Kills the child when the test ends, even when it fails.
struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}
