//! Spike: the Kangaroo browse scenario from the Playwright test, driven from Rust with chromiumoxide, to compare
//! memory and CPU. Records the page with CDP screencast piped to ffmpeg, and collects console and network events
//! like the Playwright fixture does. Read-only: never touches Turn ON/Off, Export, Download or Add machine.
//!
//! Usage: spike-chromiumoxide <session.json> <out-dir>

use std::{process::Stdio, sync::Arc, time::{Duration, Instant}};

use base64::Engine;
use chromiumoxide::{
    Browser, BrowserConfig, Page,
    cdp::browser_protocol::{
        network::{
            EnableParams as NetworkEnable, EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent,
            EventResponseReceived, GetResponseBodyParams,
        },
        page::{
            AddScriptToEvaluateOnNewDocumentParams, EventScreencastFrame, ScreencastFrameAckParams,
            StartScreencastFormat, StartScreencastParams, StopScreencastParams,
        },
    },
    cdp::js_protocol::runtime::EventConsoleApiCalled,
    handler::viewport::Viewport,
};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, sync::Mutex};

const SHELL: &str = "Library/Caches/ms-playwright/chromium_headless_shell-1255/chrome-headless-shell-mac-arm64/chrome-headless-shell";
const MACHINES: [&str; 4] = ["Low Pressure 1 (LP1)", "Low Pressure 2 (LP2)", "Vacuum Pump 1 (VP1)", "Vacuum Pump 2 (VP2)"];

type Events = Arc<Mutex<Vec<Value>>>;

// Finds the visible element with this role and text, marks it, and returns its selector, so chromiumoxide can click
// it with real mouse events (Radix menus open on pointer events, not element.click()).
const FIND: &str = r#"(role, name, exact, last) => {
  const roles = { link: 'a[href]', button: 'button', radio: '[role=radio]', combobox: '[role=combobox]', option: '[role=option]' }
  const all = [...document.querySelectorAll(roles[role])].filter((el) => el.offsetParent !== null || el.getClientRects().length)
  const text = (el) => (el.innerText || el.getAttribute('aria-label') || '').trim().replace(/\s+/g, ' ')
  const hits = all.filter((el) => name === null || (exact ? text(el) === name : text(el).includes(name)))
  const el = last ? hits.at(-1) : hits[0]
  if (!el) return null
  document.querySelectorAll('[data-spike]').forEach((other) => other.removeAttribute('data-spike'))
  el.setAttribute('data-spike', '1')
  return '[data-spike="1"]'
}"#;

async fn mark(page: &Page, role: &str, name: Option<&str>, exact: bool, last: bool) -> Option<String> {
    let call = format!("({FIND})({}, {}, {exact}, {last})", json!(role), json!(name));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(result) = page.evaluate(call.as_str()).await {
            if let Ok(Some(selector)) = result.into_value::<Option<String>>() {
                return Some(selector);
            }
        }
        if Instant::now() > deadline { return None }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// React can re-render the element between marking and clicking ("Node is detached"), so find it again and retry,
// the way Playwright locators re-resolve on every action.
async fn click(page: &Page, role: &str, name: Option<&str>, exact: bool, last: bool) -> Result<(), String> {
    let mut error = String::new();
    for _ in 0..5 {
        let selector = mark(page, role, name, exact, last).await
            .ok_or_else(|| format!("no {role} {name:?} within 10 s"))?;
        let attempt = async {
            let element = page.find_element(selector).await?;
            element.scroll_into_view().await?;
            element.click().await?;
            Ok::<_, chromiumoxide::error::CdpError>(())
        };
        match attempt.await {
            Ok(()) => return Ok(()),
            Err(failure) => error = failure.to_string(),
        }
        pause(150).await;
    }
    Err(format!("clicking {role} {name:?}: {error}"))
}

async fn wait_for(page: &Page, condition: &str, what: &str) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(result) = page.evaluate(condition).await {
            if result.into_value::<bool>().unwrap_or(false) { return Ok(()) }
        }
        if Instant::now() > deadline { return Err(format!("timed out waiting for {what}")) }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn pause(ms: u64) { tokio::time::sleep(Duration::from_millis(ms)).await }

async fn pick_machine(page: &Page, name: &str) -> Result<(), String> {
    click(page, "combobox", None, false, false).await?;
    click(page, "option", Some(name), true, false).await?;
    wait_for(page, &format!("document.querySelector('[role=combobox]')?.innerText.includes({})", json!(name)), name).await
}

async fn search(page: &Page, placeholder: &str, queries: &[&str]) -> Result<(), String> {
    // Case-insensitive like Playwright's getByPlaceholder ("Search Report" on the page). The URL changes before the
    // page renders its content, so wait for the input itself (Playwright auto-waits).
    let selector = format!("input[placeholder={} i]", json!(placeholder));
    wait_for(page, &format!("!!document.querySelector({})", json!(selector)), placeholder).await?;
    for query in queries {
        // The page re-renders the input while results change, so a held node goes stale mid-typing. Set the value in
        // one call with the native setter and an input event, which React treats like typing.
        let set = format!(
            "(() => {{ const el = document.querySelector({s}); el.focus();
               Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, {q});
               el.dispatchEvent(new Event('input', {{ bubbles: true }})); }})()",
            s = json!(selector), q = json!(query),
        );
        page.evaluate(set).await.map_err(|e| e.to_string())?;
        pause(1000).await;
    }
    Ok(())
}

async fn open(page: &Page, link: &str, path: &str) -> Result<(), String> {
    click(page, "link", Some(link), true, false).await?;
    wait_for(page, &format!("location.pathname.startsWith({})", json!(path)), path).await
}

async fn scenario(page: &Page, base: &str, steps: &Events, started: Instant) -> Result<(), String> {
    let step = |title: String| {
        let steps = steps.clone();
        async move { steps.lock().await.push(json!({ "category": "action", "kind": "action.step", "offsetMs": started.elapsed().as_millis() as u64, "data": { "targetLabel": title } })) }
    };
    step("Open the dashboard".into()).await;
    page.goto(format!("{base}/dashboard")).await.map_err(|e| e.to_string())?;
    wait_for(page, "!!document.querySelector('[role=combobox]')", "dashboard").await?;
    for round in 1..=2 {
        step(format!("Dashboard: switch machines, round {round}")).await;
        for name in MACHINES { pick_machine(page, name).await?; pause(1500).await; }
    }
    step("Open history".into()).await;
    open(page, "History", "/history").await?;
    for name in MACHINES {
        step(format!("History: {name}")).await;
        pick_machine(page, name).await?;
        for range in ["1 hour", "24 hours", "7 days"] {
            click(page, "radio", Some(range), true, false).await?;
            click(page, "button", Some("Apply Filters"), true, false).await?;
            pause(700).await;
        }
        for tab in ["Temperature", "Pressure", "Status"] {
            click(page, "button", Some(tab), true, false).await?;
            pause(800).await;
        }
    }
    step("Report: search and page size".into()).await;
    open(page, "Report", "/report").await?;
    search(page, "Search report", &["LP", "VP", ""]).await?;
    click(page, "combobox", None, false, false).await?;
    click(page, "option", None, false, true).await?;
    pause(1000).await;
    step("Machine: search and page size".into()).await;
    open(page, "Machine", "/manage-machine").await?;
    search(page, "Search machine", &["Pump", "Pressure", ""]).await?;
    click(page, "combobox", None, false, false).await?;
    click(page, "option", None, false, true).await?;
    pause(1000).await;
    step("Back to the dashboard".into()).await;
    open(page, "Dashboard", "/dashboard").await?;
    pause(2000).await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let session_file = args.next().ok_or("usage: spike-chromiumoxide <session.json> <out-dir>")?;
    let out_dir = args.next().ok_or("usage: spike-chromiumoxide <session.json> <out-dir>")?;
    std::fs::create_dir_all(&out_dir)?;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&session_file)?)?;
    let base = saved["sessionStorage"]["origin"].as_str().ok_or("session file has no sessionStorage origin")?.to_owned();

    let viewport = Viewport { width: 1440, height: 900, device_scale_factor: Some(1.0), emulating_mobile: false, is_landscape: true, has_touch: false };
    let config = BrowserConfig::builder()
        .chrome_executable(std::path::Path::new(&std::env::var("HOME")?).join(SHELL))
        .window_size(1440, 900)
        .viewport(viewport)
        .build()?;
    let (mut browser, mut handler) = Browser::launch(config).await?;
    let handler_task = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let page = browser.new_page("about:blank").await?;

    // The login lives in sessionStorage: restore it before the app's own scripts run.
    let restore = format!(
        "if (location.origin === {origin}) for (const [k, v] of Object.entries({items})) sessionStorage.setItem(k, v)",
        origin = json!(base), items = saved["sessionStorage"]["items"],
    );
    page.execute(AddScriptToEvaluateOnNewDocumentParams::new(restore)).await?;

    let started = Instant::now();
    let events: Events = Arc::new(Mutex::new(Vec::new()));

    // Console.
    let mut console = page.event_listener::<EventConsoleApiCalled>().await?;
    let console_events = events.clone();
    tokio::spawn(async move {
        while let Some(event) = console.next().await {
            let message: Vec<String> = event.args.iter().map(|arg| arg.value.as_ref().map(|v| v.to_string())
                .or_else(|| arg.description.clone()).unwrap_or_default()).collect();
            console_events.lock().await.push(json!({ "category": "console", "kind": "console.log", "offsetMs": started.elapsed().as_millis() as u64,
                "data": { "level": format!("{:?}", event.r#type).to_lowercase(), "message": message.join(" ").chars().take(1024).collect::<String>() } }));
        }
    });

    // Network: request, response, and up to 50 Fetch/XHR bodies, as the Playwright fixture does.
    page.execute(NetworkEnable::default()).await?;
    let requests: Arc<Mutex<std::collections::HashMap<String, Value>>> = Arc::default();
    let mut sent = page.event_listener::<EventRequestWillBeSent>().await?;
    let pending = requests.clone();
    tokio::spawn(async move {
        while let Some(event) = sent.next().await {
            pending.lock().await.insert(event.request_id.inner().clone(), json!({ "category": "network", "kind": "http.request",
                "offsetMs": started.elapsed().as_millis() as u64,
                "data": { "method": event.request.method, "url": event.request.url, "transport": "http", "resourceType": event.r#type.as_ref().map(|t| format!("{t:?}")) },
                "details": { "request": { "method": event.request.method, "url": event.request.url, "headers": event.request.headers.inner() } } }));
        }
    });
    let mut received = page.event_listener::<EventResponseReceived>().await?;
    let pending = requests.clone();
    tokio::spawn(async move {
        while let Some(event) = received.next().await {
            if let Some(request) = pending.lock().await.get_mut(event.request_id.inner()) {
                request["data"]["status"] = json!(event.response.status);
                request["details"]["response"] = json!({ "status": event.response.status, "headers": event.response.headers.inner(), "contentType": event.response.mime_type });
            }
        }
    });
    let mut finished = page.event_listener::<EventLoadingFinished>().await?;
    let (pending, done, body_page) = (requests.clone(), events.clone(), page.clone());
    tokio::spawn(async move {
        let mut reads = 0;
        while let Some(event) = finished.next().await {
            let Some(mut request) = pending.lock().await.remove(event.request_id.inner()) else { continue };
            let wanted = matches!(request["data"]["resourceType"].as_str(), Some("Fetch" | "Xhr"));
            if wanted && reads < 50 && event.encoded_data_length <= 65_536.0 {
                reads += 1;
                if let Ok(body) = body_page.execute(GetResponseBodyParams::new(event.request_id.clone())).await {
                    request["details"]["response"]["body"] = serde_json::from_str::<Value>(&body.result.body)
                        .map(|value| json!({ "state": "captured", "value": value })).unwrap_or(json!({ "state": "omitted" }));
                }
            }
            done.lock().await.push(request);
        }
    });
    let mut failed = page.event_listener::<EventLoadingFailed>().await?;
    let (pending, done) = (requests.clone(), events.clone());
    tokio::spawn(async move {
        while let Some(event) = failed.next().await {
            if let Some(mut request) = pending.lock().await.remove(event.request_id.inner()) {
                request["data"]["failed"] = json!(true);
                done.lock().await.push(request);
            }
        }
    });

    // Video: screencast JPEG frames into ffmpeg, timestamped by arrival, encoded like Playwright (VP8, realtime).
    let video = format!("{out_dir}/zapp.webm");
    let mut ffmpeg = tokio::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-y", "-f", "image2pipe", "-use_wallclock_as_timestamps", "1", "-c:v", "mjpeg", "-i", "-",
               "-c:v", "vp8", "-qmin", "0", "-qmax", "50", "-crf", "8", "-deadline", "realtime", "-speed", "8", "-b:v", "1M",
               "-fps_mode", "vfr", &video])
        .stdin(Stdio::piped()).spawn()?;
    let mut ffmpeg_in = ffmpeg.stdin.take().ok_or("ffmpeg stdin")?;
    let mut frames = page.event_listener::<EventScreencastFrame>().await?;
    let ack_page = page.clone();
    let frames_task = tokio::spawn(async move {
        while let Some(frame) = frames.next().await {
            let _ = ack_page.execute(ScreencastFrameAckParams::new(frame.session_id)).await;
            let data: &str = frame.data.as_ref();
            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
                if ffmpeg_in.write_all(&bytes).await.is_err() { break }
            }
        }
    });
    page.execute(StartScreencastParams::builder().format(StartScreencastFormat::Jpeg).quality(80).max_width(1440).max_height(900).build()).await?;

    let result = scenario(&page, &base, &events, started).await;
    pause(1000).await; // keep the final state on screen, as the Playwright fixture does
    let _ = page.execute(StopScreencastParams::default()).await;

    let duration_ms = started.elapsed().as_millis();
    let mut events = events.lock().await.clone();
    events.sort_by_key(|event| event["offsetMs"].as_u64().unwrap_or(0));
    std::fs::write(format!("{out_dir}/events.json"), serde_json::to_string(&json!({ "durationMs": duration_ms, "events": events }))?)?;

    browser.close().await?;
    let _ = browser.wait().await;
    handler_task.abort();
    frames_task.abort(); // drops ffmpeg's stdin, so it finishes the file
    drop(page);
    ffmpeg.wait().await?;

    let count = |category: &str| events.iter().filter(|event| event["category"] == category).count();
    match result {
        Ok(()) => println!("PASS  browse Kangaroo and switch filters (chromiumoxide)  {video}"),
        Err(error) => println!("FAIL  browse Kangaroo and switch filters (chromiumoxide)  {video}\n      {error}"),
    }
    println!("      {} ms · network {} · console {} · steps {}", duration_ms, count("network"), count("console"), count("action"));
    Ok(())
}
