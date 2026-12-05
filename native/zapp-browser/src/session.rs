//! One recorded browser session: Chrome driven through chromiumoxide, the page recorded as WebM (CDP screencast
//! piped to ffmpeg) with console, network and steps on one clock. The events have the shapes `src/record.js`
//! produces, so the report looks the same as one from the Playwright fixture.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use chromiumoxide::{
    Browser, BrowserConfig, Page,
    cdp::{
        browser_protocol::{
            input::{DispatchKeyEventParams, DispatchKeyEventType},
            network::{
                EnableParams as NetworkEnable, EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent, EventResponseReceived,
                GetResponseBodyParams,
            },
            page::{EventScreencastFrame, ScreencastFrameAckParams, StartScreencastFormat, StartScreencastParams, StopScreencastParams},
        },
        js_protocol::runtime::{EventConsoleApiCalled, EventExceptionThrown},
    },
    detection::DetectionOptions,
    handler::viewport::Viewport,
    keys::USKEYBOARD_LAYOUT,
    page::ScreenshotParams,
};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, process::Child, task::JoinHandle};

use crate::{
    clean::{self, clean_headers, clean_text, clean_url},
    locator::{RESOLVE_JS, SNAPSHOT_JS, describe_target},
};

const MAX_EVENTS: usize = 6000;
const MAX_BODY_READS: usize = 50;
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
pub const EXPECT_TIMEOUT: Duration = Duration::from_secs(5);
const MARK: &str = "[data-zapp-target=\"1\"]";

pub fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

// Recording

#[derive(Default)]
struct Inner {
    events: Vec<Value>,
    warnings: Vec<String>,
    requests: HashMap<String, Pending>,
    body_reads: usize,
}

struct Pending {
    at: u64,
    timestamp: f64,
    data: Value,
    details: Value,
}

/// Events on the session's clock. Cheap to clone.
#[derive(Clone)]
pub struct Recorder {
    started: Instant,
    pub started_at_ms: u64,
    inner: Arc<Mutex<Inner>>,
}

impl Recorder {
    fn new() -> Recorder {
        let started_at_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64);
        Recorder { started: Instant::now(), started_at_ms, inner: Arc::default() }
    }

    pub fn offset(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn add(&self, category: &str, kind: &str, data: Value, details: Option<Value>, at: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.events.len() < MAX_EVENTS {
            let mut event = json!({ "category": category, "kind": kind, "offsetMs": at, "data": data });
            if let Some(details) = details {
                event["details"] = details;
            }
            inner.events.push(event);
        } else if inner.warnings.is_empty() {
            inner.warnings.push("Diagnostic data reached the capture limit.".to_owned());
        }
    }

    /// Puts a step on the timeline.
    pub fn mark(&self, label: &str, failed: bool) {
        self.add("action", "action.step", json!({ "type": "test.step", "targetLabel": clean_text(label, 300), "failed": failed }), None, self.offset());
    }
}

/// What `src/record.js`'s `stop()` returns.
pub struct Recording {
    pub duration_ms: u64,
    pub url: Option<String>,
    pub events: Vec<Value>,
    pub warnings: Vec<String>,
}

/// The request's body as text, from the post data entries the protocol sends with the request.
fn post_body(request: &chromiumoxide::cdp::browser_protocol::network::Request) -> Option<String> {
    let entries = request.post_data_entries.as_ref()?;
    let mut bytes = Vec::new();
    for entry in entries {
        let encoded: &str = entry.bytes.as_ref()?.as_ref();
        bytes.extend(base64::engine::general_purpose::STANDARD.decode(encoded).ok()?);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

async fn capture(page: &Page, rec: &Recorder) -> Result<Vec<JoinHandle<()>>, String> {
    let mut tasks = Vec::new();

    let mut console = page.event_listener::<EventConsoleApiCalled>().await.map_err(err)?;
    let log = rec.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(event) = console.next().await {
            let message: Vec<String> =
                event.args.iter().map(|arg| arg.value.as_ref().map(text_of).or_else(|| arg.description.clone()).unwrap_or_default()).collect();
            let level = serde_json::to_value(&event.r#type).ok().and_then(|level| level.as_str().map(str::to_owned)).unwrap_or_else(|| "log".to_owned());
            log.add("console", "console.log", json!({ "level": level, "message": clean_text(&message.join(" "), 1024) }), None, log.offset());
        }
    }));

    let mut thrown = page.event_listener::<EventExceptionThrown>().await.map_err(err)?;
    let log = rec.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(event) = thrown.next().await {
            let details = &event.exception_details;
            let message = details.exception.as_ref().and_then(|exception| exception.description.clone()).unwrap_or_else(|| details.text.clone());
            log.add("console", "console.log", json!({ "level": "error", "message": clean_text(&message, 1024) }), None, log.offset());
        }
    }));

    // Network detail (headers, bodies, timing), as the Playwright fixture collects it from the same protocol.
    page.execute(NetworkEnable {
        max_total_buffer_size: Some(4 * 1024 * 1024),
        max_resource_buffer_size: Some(65_536),
        max_post_data_size: Some(32_768),
        ..Default::default()
    })
    .await
    .map_err(err)?;

    let mut sent = page.event_listener::<EventRequestWillBeSent>().await.map_err(err)?;
    let log = rec.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(event) = sent.next().await {
            let Some(url) = clean_url(&event.request.url) else { continue };
            let resource = serde_json::to_value(&event.r#type).unwrap_or(Value::Null);
            let pending = Pending {
                at: log.offset(),
                timestamp: *event.timestamp.inner(),
                data: json!({ "method": event.request.method, "url": url, "transport": "http", "resourceType": resource }),
                details: json!({ "request": {
                    "method": event.request.method, "url": url, "headers": clean_headers(event.request.headers.inner()),
                    "body": clean::body(post_body(&event.request).as_deref(), false),
                } }),
            };
            log.inner.lock().unwrap().requests.insert(event.request_id.inner().clone(), pending);
        }
    }));

    let mut received = page.event_listener::<EventResponseReceived>().await.map_err(err)?;
    let log = rec.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(event) = received.next().await {            if let Some(request) = log.inner.lock().unwrap().requests.get_mut(event.request_id.inner()) {
                request.data["status"] = json!(event.response.status);
                request.details["response"] = json!({
                    "status": event.response.status, "statusText": clean_text(&event.response.status_text, 1024),
                    "headers": clean_headers(event.response.headers.inner()), "contentType": clean_text(&event.response.mime_type, 1024),
                    "body": { "state": "unavailable" },
                });
            }
        }
    }));

    let mut finished = page.event_listener::<EventLoadingFinished>().await.map_err(err)?;
    let (log, body_page) = (rec.clone(), page.clone());
    tasks.push(tokio::spawn(async move {
        while let Some(event) = finished.next().await {
            // Each event type has its own stream, so `loadingFinished` can be handled before the `responseReceived`
            // that preceded it. Give the response a moment to land.
            for _ in 0..20 {
                let has_response = log.inner.lock().unwrap().requests.get(event.request_id.inner()).is_none_or(|request| request.details.get("response").is_some());
                if has_response {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let Some(mut request) = log.inner.lock().unwrap().requests.remove(event.request_id.inner()) else { continue };
            request.data["durationMs"] = json!(((*event.timestamp.inner() - request.timestamp) * 1000.0).round().max(0.0) as i64);
            request.details["timing"] = json!({ "durationMs": request.data["durationMs"] });
            let wanted = matches!(request.data["resourceType"].as_str(), Some("XHR" | "Fetch" | "Document"));
            if wanted && request.details.get("response").is_some() {
                if event.encoded_data_length > 65_536.0 {
                    request.details["response"]["body"] = json!({ "state": "truncated" });
                } else {
                    let read = {
                        let mut inner = log.inner.lock().unwrap();
                        inner.body_reads += 1;
                        inner.body_reads <= MAX_BODY_READS
                    };
                    if read {
                        if let Ok(response) = body_page.execute(GetResponseBodyParams::new(event.request_id.clone())).await {
                            request.details["response"]["body"] = clean::body(Some(&response.result.body), response.result.base64_encoded);
                        }
                    }
                }
            }
            log.add("network", "http.request", request.data, Some(request.details), request.at);
        }
    }));

    let mut failed = page.event_listener::<EventLoadingFailed>().await.map_err(err)?;
    let log = rec.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(event) = failed.next().await {            let Some(mut request) = log.inner.lock().unwrap().requests.remove(event.request_id.inner()) else { continue };
            request.data["durationMs"] = json!(((*event.timestamp.inner() - request.timestamp) * 1000.0).round().max(0.0) as i64);
            request.details["timing"] = json!({ "durationMs": request.data["durationMs"] });
            request.data["failed"] = json!(true);
            request.details["failure"] = json!(clean_text(&event.error_text, 1024));
            log.add("network", "http.request", request.data, Some(request.details), request.at);
        }
    }));
    Ok(tasks)
}

// Browser

/// The user's Chrome, Chromium or Edge (chromiumoxide looks at `CHROME`, the PATH and the usual install places per
/// OS), else a Chromium downloaded once into `~/.cache/zapp/chromium`.
async fn find_chrome() -> Result<PathBuf, String> {
    if let Ok(path) = chromiumoxide::detection::default_executable(DetectionOptions { msedge: true, unstable: false }) {
        return Ok(path);
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).ok_or("no home folder to keep a Chromium download in")?;
    let dir = PathBuf::from(home).join(".cache").join("zapp").join("chromium");
    std::fs::create_dir_all(&dir).map_err(err)?;
    eprintln!("zapp-browser: no Chrome, Chromium or Edge found; downloading Chromium once into {} (this can take a minute)", dir.display());
    let options = chromiumoxide::fetcher::BrowserFetcherOptions::builder().with_path(&dir).build().map_err(err)?;
    let info = chromiumoxide::fetcher::BrowserFetcher::new(options).fetch().await.map_err(|e| format!("could not download Chromium: {e}"))?;
    Ok(info.executable_path)
}

pub async fn ffmpeg_present() -> Result<(), String> {
    match tokio::process::Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().await {
        Ok(status) if status.success() => Ok(()),
        _ => Err("ffmpeg was not found on the PATH. It encodes the session video. Install it (macOS: `brew install ffmpeg`, Debian/Ubuntu: `sudo apt install ffmpeg`, Windows: `winget install ffmpeg`) and try again.".to_owned()),
    }
}

pub struct Session {
    pub title: String,
    pub viewport: (u32, u32),
    pub dir: PathBuf,
    pub video_path: PathBuf,
    pub page: Page,
    pub rec: Recorder,
    pub asserts: (u32, u32),
    pub filled: HashSet<String>,
    pub stopped: Option<Recording>,
    browser: Browser,
    tasks: Vec<JoinHandle<()>>,
    ffmpeg: Child,
    ffmpeg_in: Arc<tokio::sync::Mutex<Option<tokio::process::ChildStdin>>>,
    last_frame: Arc<Mutex<Option<Vec<u8>>>>,
}

impl Session {
    /// Launches Chrome and starts recording a blank page.
    pub async fn start(title: String, viewport: (u32, u32), dir: PathBuf) -> Result<Session, String> {
        ffmpeg_present().await?;
        let executable = find_chrome().await?;
        let (width, height) = viewport;
        let mut config = BrowserConfig::builder()
            .chrome_executable(executable)
            .user_data_dir(dir.join("profile"))
            .window_size(width, height)
            .viewport(Viewport { width, height, device_scale_factor: Some(1.0), emulating_mobile: false, is_landscape: width >= height, has_touch: false });
        if std::env::var_os("ZAPP_HEADED").is_some_and(|value| !value.is_empty()) {
            config = config.with_head();
        }
        let (browser, mut handler) = Browser::launch(config.build()?).await.map_err(|e| format!("could not start the browser: {e}"))?;
        let mut tasks = vec![tokio::spawn(async move { while handler.next().await.is_some() {} })];
        let page = browser.new_page("about:blank").await.map_err(err)?;

        let rec = Recorder::new();
        tasks.extend(capture(&page, &rec).await?);

        // Video: JPEG screencast frames into ffmpeg, timestamped by arrival, VP8 at about 1.5 Mbps.
        let video_path = dir.join("zapp.webm");
        let mut ffmpeg = tokio::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "image2pipe", "-use_wallclock_as_timestamps", "1", "-c:v", "mjpeg", "-i", "-"])
            .args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2", "-c:v", "vp8", "-b:v", "1500k", "-qmin", "0", "-qmax", "50", "-crf", "8"])
            .args(["-deadline", "realtime", "-speed", "8", "-fps_mode", "vfr"])
            .arg(&video_path)
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(err)?;
        let ffmpeg_in = Arc::new(tokio::sync::Mutex::new(ffmpeg.stdin.take()));
        let last_frame: Arc<Mutex<Option<Vec<u8>>>> = Arc::default();
        let mut frames = page.event_listener::<EventScreencastFrame>().await.map_err(err)?;
        let (ack, sink, keep) = (page.clone(), ffmpeg_in.clone(), last_frame.clone());
        tasks.push(tokio::spawn(async move {
            while let Some(frame) = frames.next().await {
                let _ = ack.execute(ScreencastFrameAckParams::new(frame.session_id)).await;
                let data: &str = frame.data.as_ref();
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else { continue };
                if let Some(stdin) = sink.lock().await.as_mut() {
                    if stdin.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                *keep.lock().unwrap() = Some(bytes);
            }
        }));
        page.execute(StartScreencastParams::builder().format(StartScreencastFormat::Jpeg).quality(80).max_width(width as i64).max_height(height as i64).build())
            .await
            .map_err(err)?;

        Ok(Session {
            title, viewport, dir, video_path, page, rec, asserts: (0, 0), filled: HashSet::new(), stopped: None,
            browser, tasks, ffmpeg, ffmpeg_in, last_frame,
        })
    }

    /// Ends the recording: holds the last state on screen for a second, then finishes the video.
    pub async fn stop(&mut self) -> Result<(), String> {
        if self.stopped.is_some() {
            return Ok(());
        }
        // ponytail: fixed hold like record.js, wait for the next frame if 1s proves too short or too long.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let url = self.page.url().await.ok().flatten().and_then(|url| clean_url(&url));
        let (events, warnings, duration_ms) = {
            let mut inner = self.rec.inner.lock().unwrap();
            let incomplete: Vec<(String, Pending)> = inner.requests.drain().collect();
            drop(inner);
            for (_, request) in incomplete {
                let mut details = request.details;
                details["state"] = json!("incomplete");
                self.rec.add("network", "http.request", request.data, Some(details), request.at);
            }
            let inner = self.rec.inner.lock().unwrap();
            (inner.events.clone(), inner.warnings.clone(), self.rec.offset())
        };
        let _ = self.page.execute(StopScreencastParams::default()).await;
        // The screencast only sends frames when the page changes: write the last one again now so the video
        // lasts until the end of the session, then close ffmpeg's input so it finishes the file.
        if let Some(mut stdin) = self.ffmpeg_in.lock().await.take() {
            let last = self.last_frame.lock().unwrap().clone();
            if let Some(bytes) = last {
                let _ = stdin.write_all(&bytes).await;
            }
            let _ = stdin.shutdown().await;
        }
        let status = tokio::time::timeout(Duration::from_secs(30), self.ffmpeg.wait()).await.map_err(|_| "ffmpeg did not finish".to_owned())?.map_err(err)?;
        let _ = self.browser.close().await;
        let _ = self.browser.wait().await;
        for task in self.tasks.drain(..) {
            task.abort();
        }
        let size = std::fs::metadata(&self.video_path).map_or(0, |meta| meta.len());
        if !status.success() || size == 0 {
            return Err("The video could not be encoded: ffmpeg produced no output (no frames were captured).".to_owned());
        }
        self.stopped = Some(Recording { duration_ms, url, events, warnings });
        Ok(())
    }

    /// Throws everything away.
    pub async fn cancel(mut self) {
        let _ = self.browser.close().await;
        let _ = self.browser.wait().await;
        for task in self.tasks.drain(..) {
            task.abort();
        }
        let _ = self.ffmpeg.kill().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// Actions

fn expression(target: &Value, mode: &str) -> String {
    format!("({RESOLVE_JS})({target}, {})", json!(mode))
}

/// Waits until the target is the one element it matches, and marks it. More than one match is an error, like
/// Playwright's strict mode.
async fn mark(page: &Page, target: &Value, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let what = describe_target(target)?;
    loop {
        match page.evaluate(expression(target, "mark")).await {
            Ok(result) => match result.into_value::<i64>().unwrap_or(0) {
                1 => return Ok(()),
                0 => {}
                count => return Err(format!("strict mode violation: {what} resolved to {count} elements; make the target more specific")),
            },
            Err(error) if error.to_string().contains("SyntaxError") || error.to_string().contains("not a valid selector") => return Err(format!("{what}: {error}")),
            Err(_) => {}
        }
        if Instant::now() > deadline {
            return Err(format!("Timeout {}ms exceeded waiting for {what}", timeout.as_millis()));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn run_js(page: &Page, script: String) -> Result<(), String> {
    let result: Value = page.evaluate(script).await.map_err(err)?.into_value().map_err(err)?;
    match result["error"].as_str() {
        Some(message) => Err(message.to_owned()),
        None => Ok(()),
    }
}

pub async fn click(page: &Page, target: &Value) -> Result<(), String> {
    let mut last = String::new();
    // The page can re-render between marking and clicking, so resolve again and retry, as Playwright does.
    for _ in 0..5 {
        mark(page, target, ACTION_TIMEOUT).await?;
        let attempt = async {
            let element = page.find_element(MARK).await?;
            element.scroll_into_view().await?;
            element.click().await?;
            Ok::<_, chromiumoxide::error::CdpError>(())
        };
        match attempt.await {
            Ok(()) => return Ok(()),
            Err(error) => last = error.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    Err(format!("clicking {}: {last}", describe_target(target)?))
}

pub async fn fill(page: &Page, target: &Value, value: &str) -> Result<(), String> {
    mark(page, target, ACTION_TIMEOUT).await?;
    run_js(page, format!(
        r#"(() => {{
          const el = document.querySelector('{MARK}'), value = {}
          if (!el) return {{ error: 'the element went away' }}
          el.focus()
          if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {{
            const proto = el instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype
            Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value)
          }} else if (el.isContentEditable) el.textContent = value
          else return {{ error: 'Element is not an <input>, <textarea> or [contenteditable] element' }}
          el.dispatchEvent(new Event('input', {{ bubbles: true }}))
          el.dispatchEvent(new Event('change', {{ bubbles: true }}))
          return {{}}
        }})()"#,
        json!(value),
    ))
    .await
}

pub async fn select(page: &Page, target: &Value, value: &str) -> Result<(), String> {
    mark(page, target, ACTION_TIMEOUT).await?;
    run_js(page, format!(
        r#"(() => {{
          const el = document.querySelector('{MARK}'), wanted = {}
          if (!(el instanceof HTMLSelectElement)) return {{ error: 'Element is not a <select> element' }}
          const option = [...el.options].find((o) => o.value === wanted) || [...el.options].find((o) => o.label === wanted || o.textContent.trim() === wanted)
          if (!option) return {{ error: 'No option with value or label ' + JSON.stringify(wanted) }}
          el.value = option.value
          el.dispatchEvent(new Event('input', {{ bubbles: true }}))
          el.dispatchEvent(new Event('change', {{ bubbles: true }}))
          return {{}}
        }})()"#,
        json!(value),
    ))
    .await
}

/// Presses a key such as `Enter`, `a` or `Control+Shift+Tab` on whatever has focus.
pub async fn press(page: &Page, key: &str) -> Result<(), String> {
    let parts: Vec<&str> = if key.len() > 1 && key.ends_with('+') {
        let mut parts: Vec<&str> = key[..key.len() - 1].split('+').collect();
        parts.push("+");
        parts
    } else {
        key.split('+').collect()
    };
    let (main, modifiers) = parts.split_last().ok_or("empty key")?;
    let mut mask = 0;
    let mut definitions = Vec::new();
    for name in modifiers {
        let (bit, canonical) = match *name {
            "Alt" => (1, "Alt"),
            "Control" | "Ctrl" => (2, "Control"),
            "Meta" | "Command" | "Cmd" => (4, "Meta"),
            "Shift" => (8, "Shift"),
            other => return Err(format!("Unknown modifier {other}; use Alt, Control, Meta or Shift")),
        };
        mask |= bit;
        definitions.push((bit, definition(canonical)?));
    }
    let main_definition = definition(main)?;
    let send = |kind: DispatchKeyEventType, def: &chromiumoxide::keys::KeyDefinition, modifiers: i64, text: Option<&str>| {
        let mut command = DispatchKeyEventParams::builder()
            .r#type(kind)
            .modifiers(modifiers)
            .key(def.key)
            .code(def.code)
            .windows_virtual_key_code(def.key_code)
            .native_virtual_key_code(def.key_code);
        if let Some(text) = text {
            command = command.text(text);
        }
        command.build().map_err(err)
    };
    let mut held = 0;
    for (bit, def) in &definitions {
        held |= bit;
        page.execute(send(DispatchKeyEventType::RawKeyDown, def, held, None)?).await.map_err(err)?;
    }
    // A shortcut (Control, Alt or Meta held) types no text.
    let text = if mask & 0b111 != 0 { None } else { main_definition.text.or((main_definition.key.chars().count() == 1).then_some(main_definition.key)) };
    let down = if text.is_some() { DispatchKeyEventType::KeyDown } else { DispatchKeyEventType::RawKeyDown };
    page.execute(send(down, main_definition, mask, text)?).await.map_err(err)?;
    page.execute(send(DispatchKeyEventType::KeyUp, main_definition, mask, None)?).await.map_err(err)?;
    for (_, def) in definitions.iter().rev() {
        page.execute(send(DispatchKeyEventType::KeyUp, def, mask, None)?).await.map_err(err)?;
    }
    Ok(())
}

fn definition(key: &str) -> Result<&'static chromiumoxide::keys::KeyDefinition, String> {
    USKEYBOARD_LAYOUT.iter().find(|def| def.key == key).ok_or_else(|| format!("Unknown key {key}"))
}

/// Polls until `check` returns `Ok(true)`, or says why it never did.
async fn poll<F, Fut>(timeout: Duration, mut check: F) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool, String>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if check().await? {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("timed out after {}ms", timeout.as_millis()));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub enum Expectation<'a> {
    Visible(bool),
    Text(&'a str),
    Url(&'a str),
}

/// Checks one expectation, waiting up to five seconds. `Ok(())` is a pass; the error says why it failed.
pub async fn expect(page: &Page, target: Option<&Value>, what: Expectation<'_>) -> Result<(), String> {
    poll(EXPECT_TIMEOUT, || async {
        if let Expectation::Url(wanted) = what {
            return Ok(page.url().await.ok().flatten().is_some_and(|url| url.contains(wanted)));
        }
        let target = target.ok_or("expect needs a target")?;
        let state: Value = page.evaluate(expression(target, "state")).await.map_err(err)?.into_value().map_err(err)?;
        let count = state["count"].as_i64().unwrap_or(0);
        if count > 1 {
            return Err(format!("strict mode violation: {} resolved to {count} elements; make the target more specific", describe_target(target)?));
        }
        Ok(match what {
            Expectation::Visible(true) => count == 1 && state["visible"] == true,
            Expectation::Visible(false) => count == 0 || state["visible"] != true,
            Expectation::Text(wanted) => count == 1 && state["text"].as_str().is_some_and(|text| text.contains(wanted.trim())),
            Expectation::Url(_) => false,
        })
    })
    .await
    .map_err(|reason| match what {
        Expectation::Visible(true) => format!("expected the element to be visible: {reason}"),
        Expectation::Visible(false) => format!("expected the element to be hidden: {reason}"),
        Expectation::Text(wanted) => format!("expected the element to contain text {}: {reason}", json!(wanted)),
        Expectation::Url(wanted) => format!("expected the page URL to contain {}: {reason}", json!(wanted)),
    })
}

pub async fn screenshot(page: &Page) -> Result<String, String> {
    let bytes = page.screenshot(ScreenshotParams::builder().build()).await.map_err(err)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

const SNAPSHOT_LINES: usize = 250;
const SNAPSHOT_CHARS: usize = 12_000;

pub async fn snapshot(page: &Page) -> Result<Value, String> {
    let data: Value = page.evaluate(SNAPSHOT_JS.to_owned()).await.map_err(err)?.into_value().map_err(err)?;
    let lines: Vec<&str> = data["tree"].as_array().map(|lines| lines.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let mut tree: String = lines.iter().take(SNAPSHOT_LINES).copied().collect::<Vec<_>>().join("\n");
    let cut = lines.len() > SNAPSHOT_LINES || tree.chars().count() > SNAPSHOT_CHARS;
    tree = tree.chars().take(SNAPSHOT_CHARS).collect();
    if cut {
        tree.push_str("\n… (trimmed)");
    }
    let url = page.url().await.ok().flatten().and_then(|url| clean_url(&url));
    Ok(json!({ "url": url, "title": data["title"], "tree": tree, "testIds": data["testIds"] }))
}

/// `Intl` timezone and an ISO timestamp for the report environment, asked of the browser so no date crate is needed.
pub async fn environment_bits(page: &Page, started_at_ms: u64) -> (String, String) {
    let value: Value = match page.evaluate(format!("({{ at: new Date({started_at_ms}).toISOString(), tz: Intl.DateTimeFormat().resolvedOptions().timeZone }})")).await {
        Ok(result) => result.into_value().unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    (value["at"].as_str().unwrap_or_default().to_owned(), value["tz"].as_str().unwrap_or("UTC").to_owned())
}

pub fn temp_dir() -> Result<PathBuf, String> {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_nanos());
    let dir = std::env::temp_dir().join(format!("zapp-session-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(err)?;
    Ok(dir)
}
