//! One recorded browser session: Chrome driven through chromiumoxide, the page recorded as WebM (CDP screencast
//! piped to ffmpeg) with console, network and steps on one clock. The events have the shapes `src/record.js`
//! produces, so the report looks the same as one from the Playwright fixture.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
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
    handler::{HandlerConfig, viewport::Viewport},
    keys::USKEYBOARD_LAYOUT,
    page::ScreenshotParams,
};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, process::Child, task::JoinHandle};

use crate::{
    guide::{Note, Shot},
    clean::{self, clean_headers, clean_text, clean_url},
    locator::{RESOLVE_JS, SNAPSHOT_JS, describe_target},
    pace::{Pace, trim_idle},
};

const MAX_EVENTS: usize = 6000;
const MAX_BODY_READS: usize = 50;
const BROWSER_BARS: u32 = 200;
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
    /// Response and ending events that arrived before their `requestWillBeSent` (each event type has its own channel).
    early: HashMap<String, Early>,
    /// Requests we do not record (data: URLs and the like), so their later events are dropped.
    ignored: HashSet<String>,
    body_reads: usize,
}

struct Pending {
    at: u64,
    timestamp: f64,
    data: Value,
    details: Value,
    ending: Option<Ending>,
}

#[derive(Default)]
struct Early {
    response: Option<(i64, Value)>,
    ending: Option<Ending>,
}

enum Ending {
    Finished { timestamp: f64, encoded_length: f64 },
    Failed { timestamp: f64, text: String },
}

fn apply_response(request: &mut Pending, status: i64, response: Value) {
    request.data["status"] = json!(status);
    request.details["response"] = response;
}

/// A request is done once it has an ending and, unless it failed, its response.
fn take_done(inner: &mut Inner, id: &str) -> Option<(Pending, Ending)> {
    let request = inner.requests.get(id)?;
    if request.ending.is_none() || (matches!(request.ending, Some(Ending::Finished { .. })) && request.details.get("response").is_none()) {
        return None;
    }
    let mut request = inner.requests.remove(id)?;
    let ending = request.ending.take()?;
    Some((request, ending))
}

const MAX_EARLY: usize = 1000;

/// Events on the session's clock. Cheap to clone.
#[derive(Clone)]
pub struct Recorder {
    started: Instant,
    pub started_at_ms: u64,
    inner: Arc<Mutex<Inner>>,
    /// Network completions still running (reading a response body), which `stop` waits for.
    inflight: Arc<AtomicUsize>,
}

impl Recorder {
    fn new() -> Recorder {
        let started_at_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64);
        Recorder { started: Instant::now(), started_at_ms, inner: Arc::default(), inflight: Arc::default() }
    }

    /// `pending` is None for requests that are not recorded.
    fn request_sent(&self, page: &Page, id: String, pending: Option<Pending>) {
        let done = {
            let mut inner = self.inner.lock().unwrap();
            let Some(mut pending) = pending else {
                inner.early.remove(&id);
                inner.ignored.insert(id);
                return;
            };
            if let Some(early) = inner.early.remove(&id) {
                if let Some((status, response)) = early.response {
                    apply_response(&mut pending, status, response);
                }
                pending.ending = early.ending;
            }
            inner.requests.insert(id.clone(), pending);
            take_done(&mut inner, &id)
        };
        if let Some((request, ending)) = done {
            self.complete(page, id, request, ending);
        }
    }

    fn request_response(&self, page: &Page, id: String, status: i64, response: Value) {
        let done = {
            let mut inner = self.inner.lock().unwrap();
            if inner.ignored.contains(&id) {
                return;
            }
            if let Some(request) = inner.requests.get_mut(&id) {
                apply_response(request, status, response);
            } else if inner.early.len() < MAX_EARLY {
                inner.early.entry(id.clone()).or_default().response = Some((status, response));
            }
            take_done(&mut inner, &id)
        };
        if let Some((request, ending)) = done {
            self.complete(page, id, request, ending);
        }
    }

    fn request_ended(&self, page: &Page, id: String, ending: Ending) {
        let done = {
            let mut inner = self.inner.lock().unwrap();
            if inner.ignored.contains(&id) {
                return;
            }
            if let Some(request) = inner.requests.get_mut(&id) {
                request.ending = Some(ending);
            } else if inner.early.len() < MAX_EARLY {
                inner.early.entry(id.clone()).or_default().ending = Some(ending);
            }
            take_done(&mut inner, &id)
        };
        if let Some((request, ending)) = done {
            self.complete(page, id, request, ending);
        }
    }

    /// Adds the finished request to the timeline. Reading the body runs in its own task, so one slow read does not hold
    /// up the other requests.
    fn complete(&self, page: &Page, id: String, mut request: Pending, ending: Ending) {
        let (page, rec) = (page.clone(), self.clone());
        rec.inflight.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            let timestamp = match &ending {
                Ending::Finished { timestamp, .. } | Ending::Failed { timestamp, .. } => *timestamp,
            };
            request.data["durationMs"] = json!(((timestamp - request.timestamp) * 1000.0).round().max(0.0) as i64);
            request.details["timing"] = json!({ "durationMs": request.data["durationMs"] });
            match ending {
                Ending::Failed { text, .. } => {
                    request.data["failed"] = json!(true);
                    request.details["failure"] = json!(clean_text(&text, 1024));
                }
                Ending::Finished { encoded_length, .. } => {
                    let wanted = matches!(request.data["resourceType"].as_str(), Some("XHR" | "Fetch" | "Document"));
                    if wanted && request.details.get("response").is_some() {
                        if encoded_length > 65_536.0 {
                            request.details["response"]["body"] = json!({ "state": "truncated" });
                        } else {
                            let read = {
                                let mut inner = rec.inner.lock().unwrap();
                                inner.body_reads += 1;
                                inner.body_reads <= MAX_BODY_READS
                            };
                            if read {
                                let reply = tokio::time::timeout(Duration::from_secs(5), page.execute(GetResponseBodyParams::new(id))).await;
                                if let Ok(Ok(response)) = reply {
                                    request.details["response"]["body"] = clean::body(Some(&response.result.body), response.result.base64_encoded);
                                }
                            }
                        }
                    }
                }
            }
            rec.add("network", "http.request", request.data, Some(request.details), request.at);
            rec.inflight.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// Waits (briefly) for requests that are still reading their body.
    async fn settle(&self) {
        for _ in 0..60 {
            if self.inflight.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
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
    /// ISO timestamp of the start and the browser's IANA time zone, taken once when the session stops.
    pub captured_at: String,
    pub timezone: String,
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
    let (log, net_page) = (rec.clone(), page.clone());
    tasks.push(tokio::spawn(async move {
        while let Some(event) = sent.next().await {
            let resource = serde_json::to_value(&event.r#type).unwrap_or(Value::Null);
            let pending = clean_url(&event.request.url).map(|url| Pending {
                at: log.offset(),
                timestamp: *event.timestamp.inner(),
                data: json!({ "method": event.request.method, "url": url, "transport": "http", "resourceType": resource }),
                details: json!({ "request": {
                    "method": event.request.method, "url": url, "headers": clean_headers(event.request.headers.inner()),
                    "body": clean::body(post_body(&event.request).as_deref(), false),
                } }),
                ending: None,
            });
            log.request_sent(&net_page, event.request_id.inner().clone(), pending);
        }
    }));

    let mut received = page.event_listener::<EventResponseReceived>().await.map_err(err)?;
    let (log, net_page) = (rec.clone(), page.clone());
    tasks.push(tokio::spawn(async move {
        while let Some(event) = received.next().await {
            let response = json!({
                "status": event.response.status, "statusText": clean_text(&event.response.status_text, 1024),
                "headers": clean_headers(event.response.headers.inner()), "contentType": clean_text(&event.response.mime_type, 1024),
                "body": { "state": "unavailable" },
            });
            log.request_response(&net_page, event.request_id.inner().clone(), event.response.status, response);
        }
    }));

    let mut finished = page.event_listener::<EventLoadingFinished>().await.map_err(err)?;
    let (log, net_page) = (rec.clone(), page.clone());
    tasks.push(tokio::spawn(async move {
        while let Some(event) = finished.next().await {
            let ending = Ending::Finished { timestamp: *event.timestamp.inner(), encoded_length: event.encoded_data_length };
            log.request_ended(&net_page, event.request_id.inner().clone(), ending);
        }
    }));

    let mut failed = page.event_listener::<EventLoadingFailed>().await.map_err(err)?;
    let (log, net_page) = (rec.clone(), page.clone());
    tasks.push(tokio::spawn(async move {
        while let Some(event) = failed.next().await {
            let ending = Ending::Failed { timestamp: *event.timestamp.inner(), text: event.error_text.clone() };
            log.request_ended(&net_page, event.request_id.inner().clone(), ending);
        }
    }));
    Ok(tasks)
}

// Browser

/// The user's Chrome, Chromium or Edge (chromiumoxide looks at `CHROME`, the PATH and the usual install places per
/// OS), else a Chromium downloaded once into `~/.cache/zapp/chromium`.
async fn find_chrome(download: bool) -> Result<PathBuf, String> {
    if let Ok(path) = chromiumoxide::detection::default_executable(DetectionOptions { msedge: true, unstable: false }) {
        return Ok(path);
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).ok_or("no home folder to keep a Chromium download in")?;
    let cache = PathBuf::from(home).join(".cache").join("zapp");
    let (dir, marker) = (cache.join("chromium"), cache.join("chromium").join(CHROMIUM_MARKER));
    // The marker holds the executable's path inside the folder; it is written before the folder is moved into place.
    let installed = |dir: &Path| std::fs::read_to_string(dir.join(CHROMIUM_MARKER)).ok().map(|relative| dir.join(relative.trim())).filter(|path| path.exists());
    if marker.exists() {
        if let Some(path) = installed(&dir) {
            return Ok(path);
        }
    }
    if !download {
        return Err(NO_BROWSER.to_owned());
    }
    // Download into a folder of our own, then rename it into place: a half-finished download never looks installed, and
    // two sessions downloading at once do not write into the same folder.
    let temp = cache.join(format!("chromium-download-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).map_err(err)?;
    eprintln!("zapp-browser: no Chrome, Chromium or Edge found; downloading Chromium once into {} (this can take a minute)", dir.display());
    let result = async {
        let options = chromiumoxide::fetcher::BrowserFetcherOptions::builder().with_path(&temp).build().map_err(err)?;
        let info = chromiumoxide::fetcher::BrowserFetcher::new(options).fetch().await.map_err(|e| format!("could not download Chromium: {e}"))?;
        let relative = info.executable_path.strip_prefix(&temp).map_err(err)?.to_owned();
        std::fs::write(temp.join(CHROMIUM_MARKER), relative.to_string_lossy().as_bytes()).map_err(err)?;
        Ok::<_, String>(())
    }
    .await;
    let outcome = match result {
        Ok(()) => match std::fs::rename(&temp, &dir) {
            Ok(()) => installed(&dir).ok_or_else(|| "the downloaded Chromium has no executable".to_owned()),
            // Someone else finished first.
            Err(_) => installed(&dir).ok_or_else(|| format!("could not move the download into {}", dir.display())),
        },
        Err(error) => Err(error),
    };
    let _ = std::fs::remove_dir_all(&temp); // our own leftovers: a failed download, or the loser of a race
    outcome
}

const CHROMIUM_MARKER: &str = ".zapp-executable";

pub const NO_BROWSER: &str = "No Chrome, Chromium or Edge was found. Ask the user which of these to do, and do not choose for them: (1) download Chromium once into ~/.cache/zapp (about 150 MB): call start_session again with downloadChromium true; (2) use a browser that is already running with remote debugging, for example Moli at http://127.0.0.1:9333: call start_session again with cdpEndpoint set to its address.";

#[derive(Default)]
pub struct BrowserChoice {
    pub download: bool,
    pub cdp: Option<String>,
}

async fn release(browser: &mut Browser, page: &Page, attached: bool) {
    if attached {
        let _ = page.clone().close().await;
    } else {
        close_browser(browser).await;
    }
}

pub async fn ffmpeg_present() -> Result<(), String> {
    match tokio::process::Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().await {
        Ok(status) if status.success() => Ok(()),
        _ => Err("ffmpeg was not found on the PATH. It encodes the session video. Install it (macOS: `brew install ffmpeg`, Debian/Ubuntu: `sudo apt install ffmpeg`, Windows: `winget install ffmpeg`) and try again.".to_owned()),
    }
}

/// Closes Chrome, and kills it if it does not leave in five seconds.
pub(crate) async fn close_browser(browser: &mut Browser) {
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        let _ = browser.close().await;
        let _ = browser.wait().await;
    })
    .await;
    if closed.is_err() {
        let _ = browser.kill().await;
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
    pub guide: bool,
    pub shots: Vec<Shot>,
    pub pending: Option<Note>,
    pub pace: Option<Pace>,
    video_from: Arc<OnceLock<u64>>,
    browser: Browser,
    attached: bool,
    tasks: Vec<JoinHandle<()>>,
    ffmpeg: Option<Child>,
    ffmpeg_in: Arc<tokio::sync::Mutex<Option<tokio::process::ChildStdin>>>,
    last_frame: Arc<Mutex<Option<Vec<u8>>>>,
}

impl Session {
    /// Launches Chrome and starts recording a blank page.
    pub async fn start(title: String, viewport: (u32, u32), dir: PathBuf, choice: BrowserChoice, guide: bool) -> Result<Session, String> {
        if !guide {
            ffmpeg_present().await?;
        }
        let (width, height) = viewport;
        let size = || Viewport { width, height, device_scale_factor: Some(1.0), emulating_mobile: false, is_landscape: width >= height, has_touch: false };
        let (mut browser, mut handler, attached) = match &choice.cdp {
            Some(endpoint) => {
                let config = HandlerConfig { viewport: Some(size()), ..HandlerConfig::default() };
                let (browser, handler) = Browser::connect_with_config(endpoint.clone(), config)
                    .await
                    .map_err(|e| format!("could not connect to the browser at {endpoint}: {e}"))?;
                (browser, handler, true)
            }
            None => {
                let executable = find_chrome(choice.download).await?;
                let mut config = BrowserConfig::builder().chrome_executable(executable).user_data_dir(dir.join("profile")).window_size(width, height + BROWSER_BARS).viewport(size());
                if std::env::var_os("ZAPP_HEADED").is_some_and(|value| !value.is_empty()) {
                    config = config.with_head();
                }
                let (browser, handler) = Browser::launch(config.build()?).await.map_err(|e| format!("could not start the browser: {e}"))?;
                (browser, handler, false)
            }
        };
        let mut tasks = vec![tokio::spawn(async move { while handler.next().await.is_some() {} })];
        let page = browser.new_page("about:blank").await.map_err(err)?;

        let rec = Recorder::new();
        tasks.extend(capture(&page, &rec).await?);

        if guide {
            return Ok(Session {
                title, viewport, video_path: dir.join("zapp.webm"), dir, page, rec, asserts: (0, 0), filled: HashSet::new(), stopped: None,
                guide, shots: Vec::new(), pending: None, pace: None, video_from: Arc::default(), browser, attached, tasks, ffmpeg: None,
                ffmpeg_in: Arc::default(), last_frame: Arc::default(),
            });
        }

        // Video: JPEG screencast frames into ffmpeg, timestamped by arrival, VP8 at about 1.5 Mbps.
        let video_path = dir.join("zapp.webm");
        // ffmpeg's messages go to a file, so a full pipe can never stall it and a failure can be reported.
        let log_path = dir.join("ffmpeg.log");
        let log = std::fs::File::create(&log_path).map_err(err)?;
        let mut ffmpeg = tokio::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "image2pipe", "-use_wallclock_as_timestamps", "1", "-c:v", "mjpeg", "-i", "-"])
            .args(["-vf", &format!("crop='min(iw,{width})':'min(ih,{height})':0:0,scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,pad=ceil(iw/2)*2:ceil(ih/2)*2"), "-c:v", "vp8", "-b:v", "1500k", "-qmin", "0", "-qmax", "50", "-crf", "8"])
            .args(["-deadline", "realtime", "-speed", "8", "-threads", "2"])
            .arg(&video_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .kill_on_drop(true)
            .spawn()
            .map_err(err)?;
        // An ffmpeg that cannot start (bad build, no vp8 encoder) exits at once: say why now, not at the end.
        tokio::time::sleep(Duration::from_millis(300)).await;
        if let Ok(Some(status)) = ffmpeg.try_wait() {
            let why = std::fs::read_to_string(&log_path).unwrap_or_default();
            release(&mut browser, &page, attached).await;
            return Err(format!("ffmpeg stopped right after starting ({status}): {}", why.trim()));
        }
        let ffmpeg_in = Arc::new(tokio::sync::Mutex::new(ffmpeg.stdin.take()));
        let last_frame: Arc<Mutex<Option<Vec<u8>>>> = Arc::default();
        let mut frames = page.event_listener::<EventScreencastFrame>().await.map_err(err)?;
        let (ack, sink, keep) = (page.clone(), ffmpeg_in.clone(), last_frame.clone());
        let video_from: Arc<OnceLock<u64>> = Arc::default();
        let (first, clock) = (video_from.clone(), rec.clone());
        tasks.push(tokio::spawn(async move {
            while let Some(frame) = frames.next().await {
                let data: &str = frame.data.as_ref();
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
                    first.get_or_init(|| clock.offset());
                    if let Some(stdin) = sink.lock().await.as_mut() {
                        let _ = stdin.write_all(&bytes).await;
                    }
                    *keep.lock().unwrap() = Some(bytes);
                }
                // Acknowledge after the frame is written, so Chrome slows down when ffmpeg cannot keep up.
                let _ = ack.execute(ScreencastFrameAckParams::new(frame.session_id)).await;
            }
        }));
        page.execute(StartScreencastParams::builder().format(StartScreencastFormat::Jpeg).quality(80).max_width(width as i64).max_height((height + BROWSER_BARS) as i64).build())
            .await
            .map_err(err)?;
        let (pace, redraw) = Pace::new(page.clone(), rec.clone(), viewport).await?;
        tasks.push(redraw);

        Ok(Session {
            title, viewport, dir, video_path, page, rec, asserts: (0, 0), filled: HashSet::new(), stopped: None,
            guide, shots: Vec::new(), pending: None, pace: Some(pace), video_from, browser, attached, tasks, ffmpeg: Some(ffmpeg), ffmpeg_in, last_frame,
        })
    }

    pub fn add_shot(&mut self, png: Vec<u8>, title: String, mark: Option<(f64, f64)>) {
        let note = self.pending.take();
        let title = note.as_ref().and_then(|note| note.title.clone()).unwrap_or(title);
        self.shots.push(Shot { png: Some(png), title: Some(title), text: note.map(|note| note.text).unwrap_or_default(), mark });
    }

    pub fn flush_note(&mut self) {
        if let Some(note) = self.pending.take() {
            self.shots.push(Shot { png: None, title: note.title, text: note.text, mark: None });
        }
    }

    /// Ends the recording: holds the last state on screen for a second, then finishes the video.
    pub async fn stop(&mut self) -> Result<(), String> {
        if self.stopped.is_some() {
            return Ok(());
        }
        // ponytail: fixed hold like record.js, wait for the next frame if 1s proves too short or too long.
        if !self.guide {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        // Let responses that are still being read land before anything is called incomplete.
        self.rec.settle().await;
        let url = self.page.url().await.ok().flatten().and_then(|url| clean_url(&url));
        // Taken once here, so a retried `finish` reports the same values.
        let video_from = self.video_from.get().copied().unwrap_or(0);
        let (captured_at, timezone) = environment_bits(&self.page, self.rec.started_at_ms + video_from).await;
        let (mut events, mut warnings, mut duration_ms) = {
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
        if self.guide {
            release(&mut self.browser, &self.page, self.attached).await;
            for task in self.tasks.drain(..) {
                task.abort();
            }
            self.stopped = Some(Recording { captured_at, timezone, duration_ms, url, events, warnings });
            return Ok(());
        }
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
        let ffmpeg = self.ffmpeg.as_mut().ok_or("ffmpeg is not running")?;
        let status = match tokio::time::timeout(Duration::from_secs(30), ffmpeg.wait()).await {
            Ok(status) => status.map_err(err),
            Err(_) => {
                let _ = ffmpeg.kill().await;
                Err("ffmpeg did not finish".to_owned())
            }
        };
        release(&mut self.browser, &self.page, self.attached).await;
        for task in self.tasks.drain(..) {
            task.abort();
        }
        let status = status?;
        let size = std::fs::metadata(&self.video_path).map_or(0, |meta| meta.len());
        if !status.success() || size == 0 {
            let why = std::fs::read_to_string(self.dir.join("ffmpeg.log")).unwrap_or_default();
            return Err(format!("The video could not be encoded: ffmpeg produced no output (no frames were captured). {}", why.trim()));
        }
        if let Some(pace) = &self.pace {
            trim_idle(&self.video_path, video_from, &pace.shown, &mut events, &mut duration_ms, &mut warnings).await;
        }
        self.stopped = Some(Recording { captured_at, timezone, duration_ms, url, events, warnings });
        Ok(())
    }

    /// Throws everything away.
    pub async fn cancel(mut self) {
        release(&mut self.browser, &self.page, self.attached).await;
        for task in self.tasks.drain(..) {
            task.abort();
        }
        if let Some(ffmpeg) = self.ffmpeg.as_mut() {
            let _ = ffmpeg.kill().await;
        }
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

pub async fn locate(page: &Page, target: &Value, timeout: Duration) -> Result<Option<Value>, String> {
    mark(page, target, timeout).await?;
    let area = async {
        let element = page.find_element(MARK).await?;
        element.scroll_into_view().await?;
        element.bounding_box().await
    };
    Ok(area.await.ok().map(|area| json!({ "x": area.x, "y": area.y, "width": area.width, "height": area.height })))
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
    // Shift with a plain character types the shifted character: Shift+a is "A", Shift+1 is "!".
    let shifted = (mask & 0b1111 == 8).then(|| shifted_char(main)).flatten();
    let main_definition = definition(shifted.as_deref().unwrap_or(main))?;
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

/// The character a US keyboard types for `key` with Shift held, when `key` is one plain character.
fn shifted_char(key: &str) -> Option<String> {
    let mut chars = key.chars();
    let (first, None) = (chars.next()?, chars.next()) else { return None };
    const PLAIN: &str = "`1234567890-=[]\\;',./";
    const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
    if first.is_ascii_lowercase() {
        return Some(first.to_ascii_uppercase().to_string());
    }
    PLAIN.chars().position(|plain| plain == first).and_then(|index| SHIFTED.chars().nth(index)).map(String::from)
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

pub async fn guide_capture(page: &Page, target: Option<&Value>) -> Result<(Vec<u8>, Option<(f64, f64)>), String> {
    let mut center = None;
    if let Some(target) = target {
        mark(page, target, ACTION_TIMEOUT).await?;
        let element = page.find_element(MARK).await.map_err(err)?;
        element.scroll_into_view().await.map_err(err)?;
        let area = element.bounding_box().await.map_err(err)?;
        let view: Value = page.evaluate("({ width: innerWidth, height: innerHeight })".to_owned()).await.map_err(err)?.into_value().map_err(err)?;
        center = crate::guide::mark_from(area.x, area.y, area.width, area.height, (view["width"].as_f64().unwrap_or(0.0), view["height"].as_f64().unwrap_or(0.0)));
    }
    let png = page.screenshot(ScreenshotParams::builder().build()).await.map_err(err)?;
    Ok((png, center))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn pending() -> Pending {
        Pending { at: 0, timestamp: 1.0, data: json!({}), details: json!({ "request": {} }), ending: None }
    }

    #[test]
    fn shift_types_the_shifted_character() {
        assert_eq!(shifted_char("a").as_deref(), Some("A"));
        assert_eq!(shifted_char("1").as_deref(), Some("!"));
        assert_eq!(shifted_char("/").as_deref(), Some("?"));
        assert_eq!(shifted_char("Enter"), None);
        assert_eq!(shifted_char("A"), None);
        assert!(definition("A").is_ok() && definition("!").is_ok());
    }

    #[test]
    fn a_request_is_done_only_with_its_ending_and_its_response_whatever_the_event_order() {
        // finished before the response
        let mut inner = Inner::default();
        let mut request = pending();
        request.ending = Some(Ending::Finished { timestamp: 2.0, encoded_length: 2.0 });
        inner.requests.insert("a".into(), request);
        assert!(take_done(&mut inner, "a").is_none(), "still waiting for the response");
        apply_response(inner.requests.get_mut("a").unwrap(), 200, json!({ "status": 200 }));
        let (done, _) = take_done(&mut inner, "a").unwrap();
        assert_eq!(done.data["status"], 200);
        assert!(inner.requests.is_empty());

        // a failure needs no response
        let mut request = pending();
        request.ending = Some(Ending::Failed { timestamp: 2.0, text: "net::ERR".into() });
        inner.requests.insert("b".into(), request);
        assert!(take_done(&mut inner, "b").is_some());

        // no ending yet
        inner.requests.insert("c".into(), pending());
        assert!(take_done(&mut inner, "c").is_none());
    }
}
