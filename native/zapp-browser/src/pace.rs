use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use chromiumoxide::{Page, cdp::browser_protocol::page::EventLoadEventFired};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::{task::JoinHandle, time::sleep};

use crate::{
    clean::clean_text,
    session::{ACTION_TIMEOUT, Recorder, err, locate},
};

const OVERLAY: &str = include_str!("../../../src/overlay.page.js");
const MOVE_MS: u64 = 500;
const FOCUS_MS: u64 = 300;
const LABEL_MS: u64 = 800;
const RIPPLE_MS: u64 = 400;
const TYPE_MS: u64 = 1500;
const LETTER_MS: u64 = 45;
const LETTERS: usize = 80;
const CARD_MS: u64 = 2000;
const DRAW_TIMEOUT: Duration = Duration::from_secs(1);
pub const HOLD_ACTION: u64 = 800;
const HOLD_PASS: u64 = 1200;
const HOLD_FAIL: u64 = 1800;

const LOAD_MAX_MS: u64 = 10_000;
const RENDER_MS: u64 = 300;
const LEAD_MS: u64 = 300;
const MIN_CUT_MS: u64 = 1000;
const FPS: u64 = 25;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(120);

pub type Span = (u64, u64);

pub enum Show {
    Nothing,
    Click,
    Type(String),
    Label(String),
}

struct State {
    x: f64,
    y: f64,
    caption: String,
}

pub struct Pace {
    page: Page,
    rec: Recorder,
    viewport: (u32, u32),
    state: Arc<Mutex<State>>,
    pub shown: Vec<Span>,
    hold_until: u64,
    from: Option<u64>,
}

async fn draw(page: &Page, state: &Mutex<State>, mut command: Value) -> Value {
    {
        let state = state.lock().unwrap();
        command["state"] = json!({ "x": state.x, "y": state.y, "caption": state.caption });
    }
    let drawn = tokio::time::timeout(DRAW_TIMEOUT, page.evaluate(format!("({})({command})", OVERLAY.trim()))).await;
    drawn.ok().and_then(Result::ok).and_then(|result| result.into_value().ok()).unwrap_or_default()
}

fn short(text: &str, max: usize) -> String {
    let clean = clean_text(text, 1000);
    if clean.chars().count() <= max {
        return clean;
    }
    clean.chars().take(max - 1).chain(['…']).collect()
}

pub fn check_text(args: &Value, pass: bool) -> String {
    if let Some(url) = args["url"].as_str() {
        return format!("URL {} {url}", if pass { "contains" } else { "does not contain" });
    }
    if let Some(text) = args["text"].as_str() {
        return format!("{} \"{text}\"", if pass { "Contains" } else { "Does not contain" });
    }
    let name = ["name", "text", "label", "testId", "selector", "role"].iter().find_map(|key| args["target"][key].as_str()).unwrap_or_default();
    format!("\"{name}\" is {}", if args["visible"] == pass { "visible" } else { "not visible" })
}

fn reading_ms(text: &str) -> u64 {
    (text.chars().count() as u64 * 60).saturating_sub(1300).clamp(700, 2700)
}

impl Pace {
    pub async fn new(page: Page, rec: Recorder, viewport: (u32, u32)) -> Result<(Pace, JoinHandle<()>), String> {
        let state = Arc::new(Mutex::new(State { x: f64::from(viewport.0 / 2), y: f64::from(viewport.1 / 2), caption: String::new() }));
        let mut loads = page.event_listener::<EventLoadEventFired>().await.map_err(err)?;
        let (shared, current) = (state.clone(), page.clone());
        let task = tokio::spawn(async move {
            while loads.next().await.is_some() {
                draw(&current, &shared, json!({ "kind": "restore" })).await;
            }
        });
        Ok((Pace { page, rec, viewport, state, shown: Vec::new(), hold_until: 0, from: None }, task))
    }

    async fn draw(&self, command: Value) -> Value {
        draw(&self.page, &self.state, command).await
    }

    pub async fn begin(&mut self) {
        sleep(Duration::from_millis(self.hold_until.saturating_sub(self.rec.offset()))).await;
        self.from = Some(self.rec.offset());
    }

    pub fn end(&mut self, hold: u64) {
        if let Some(from) = self.from.take() {
            self.hold_until = self.rec.offset() + hold;
            self.shown.push((from, self.hold_until));
        }
    }

    pub async fn present(&mut self, target: Option<&Value>, show: Show) -> Result<(), String> {
        let hit = match target {
            Some(target) => match locate(&self.page, target, ACTION_TIMEOUT).await? {
                Some(area) => Some(self.point(area).await),
                None => return Ok(()),
            },
            None => None,
        };
        match (show, hit) {
            (Show::Click, _) => {
                self.draw(json!({ "kind": "click" })).await;
                sleep(Duration::from_millis(RIPPLE_MS)).await;
            }
            (Show::Type(value), Some((area, typable))) if !value.is_empty() => {
                let text: String = if typable { value.chars().take(LETTERS).collect() } else { "•".repeat(8) };
                let delay = TYPE_MS.min(text.chars().count() as u64 * LETTER_MS);
                self.draw(json!({ "kind": "type", "box": area, "text": text, "delay": delay })).await;
                sleep(Duration::from_millis(delay + 100)).await;
            }
            (Show::Label(text), hit) => {
                self.draw(json!({ "kind": "label", "text": short(&text, 80), "box": hit.map(|(area, _)| area) })).await;
                sleep(Duration::from_millis(LABEL_MS)).await;
            }
            _ => {}
        }
        Ok(())
    }

    async fn point(&self, area: Value) -> (Value, bool) {
        let side = |key: &str| area[key].as_f64().unwrap_or(0.0);
        let inside = |value: f64, size: u32| value.max(4.0).min(f64::from(size) - 4.0);
        let from = {
            let mut state = self.state.lock().unwrap();
            let from = json!({ "x": state.x, "y": state.y });
            state.x = inside(side("x") + side("width") / 2.0, self.viewport.0);
            state.y = inside(side("y") + side("height") / 2.0, self.viewport.1);
            from
        };
        let drawn = self.draw(json!({ "kind": "move", "from": from, "box": area, "delay": MOVE_MS })).await;
        sleep(Duration::from_millis(MOVE_MS + FOCUS_MS)).await;
        (area, drawn["typable"] == true)
    }

    pub async fn restore(&self) {
        self.draw(json!({ "kind": "restore" })).await;
    }

    pub async fn caption(&self, text: &str) -> u64 {
        let caption = short(text, 200);
        let hold = reading_ms(&caption);
        self.state.lock().unwrap().caption = caption;
        self.restore().await;
        hold
    }

    pub async fn check(&self, pass: bool, text: &str, target: Option<&Value>) -> u64 {
        let area = match target {
            Some(target) => locate(&self.page, target, Duration::ZERO).await.ok().flatten(),
            None => None,
        };
        self.draw(json!({ "kind": "check", "pass": pass, "text": short(text, 120), "box": area })).await;
        if pass { HOLD_PASS } else { HOLD_FAIL }
    }

    pub async fn card(&self, pass: bool, title: &str, summary: &str, asserts: (u32, u32)) {
        let counts = format!("{} passed · {} failed", asserts.0, asserts.1);
        self.draw(json!({ "kind": "card", "pass": pass, "title": short(title, 120), "text": short(summary, 280), "counts": counts })).await;
        sleep(Duration::from_millis(CARD_MS)).await;
    }

    pub async fn visible(&self, visible: bool) {
        self.draw(json!({ "kind": if visible { "show" } else { "hide" } })).await;
    }
}

pub fn idle_cuts(shown: &[Span], events: &[Value]) -> Vec<Span> {
    let at = |event: &Value| event["offsetMs"].as_u64().unwrap_or(0);
    let mut requests: Vec<&Value> =
        events.iter().filter(|event| event["kind"] == "http.request" && matches!(event["data"]["resourceType"].as_str(), Some("Document" | "XHR" | "Fetch"))).collect();
    requests.sort_by_key(|event| at(event));
    let pages: Vec<u64> = requests.iter().filter(|event| event["data"]["resourceType"] == "Document").map(|event| at(event)).collect();
    let loads: Vec<Span> = requests
        .iter()
        .map(|event| {
            let start = at(event);
            let done = event["data"]["durationMs"].as_u64().map(|duration| start + duration);
            (start, done.unwrap_or_else(|| pages.iter().copied().find(|page| *page > start).unwrap_or(u64::MAX).min(start + LOAD_MAX_MS)))
        })
        .collect();
    shown
        .windows(2)
        .filter_map(|pair| {
            let end = pair[0].1;
            let keep = loads.iter().fold(end, |keep, (start, done)| if *start <= keep && *done > keep { (done + RENDER_MS).min(end + LOAD_MAX_MS) } else { keep });
            let until = pair[1].0.saturating_sub(LEAD_MS);
            (until > keep + MIN_CUT_MS).then_some((keep, until))
        })
        .collect()
}

pub fn shifted(at: u64, cuts: &[Span]) -> u64 {
    at - cuts.iter().map(|(from, to)| at.saturating_sub(*from).min(to - from)).sum::<u64>()
}

fn trim_filter(cuts: &[Span]) -> String {
    let gone: Vec<String> = cuts.iter().map(|(from, to)| format!("gte(t,{:.3})*lt(t,{:.3})", *from as f64 / 1000.0, *to as f64 / 1000.0)).collect();
    format!("fps={FPS},select='not({})',setpts=N/({FPS}*TB)", gone.join("+"))
}

async fn trim(video: &Path, cuts: &[Span]) -> Result<(), String> {
    let output = video.with_extension("trimmed.webm");
    let run = tokio::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-y", "-i"])
        .arg(video)
        .args(["-an", "-vf", &trim_filter(cuts), "-c:v", "libvpx", "-b:v", "2500k", "-qmin", "0", "-qmax", "50", "-crf", "8", "-deadline", "realtime", "-cpu-used", "8", "-threads", "4"])
        .arg(&output)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let done = tokio::time::timeout(FFMPEG_TIMEOUT, run).await.map_err(|_| "ffmpeg did not finish".to_owned())?.map_err(err)?;
    if !done.status.success() {
        return Err(String::from_utf8_lossy(&done.stderr).trim().lines().last().unwrap_or("ffmpeg did not finish").to_owned());
    }
    if std::fs::metadata(&output).map_or(0, |meta| meta.len()) == 0 {
        return Err("ffmpeg wrote no video".to_owned());
    }
    std::fs::rename(&output, video).map_err(err)
}

pub async fn trim_idle(video: &Path, video_from: u64, shown: &[Span], events: &mut [Value], duration_ms: &mut u64, warnings: &mut Vec<String>) {
    let mut cuts = idle_cuts(shown, events);
    if !cuts.is_empty() {
        let in_video: Vec<Span> = cuts.iter().map(|(from, to)| (from.saturating_sub(video_from), to.saturating_sub(video_from))).collect();
        match trim(video, &in_video).await {
            Ok(()) => {
                let removed: u64 = cuts.iter().map(|(from, to)| to - from).sum();
                warnings.push(format!("Idle time cut from the video: {:.1} s.", removed as f64 / 1000.0));
            }
            Err(error) => {
                warnings.push(format!("Idle time was not cut from the video: {}.", clean_text(&error, 200)));
                cuts.clear();
            }
        }
    }
    cuts.insert(0, (0, video_from));
    for event in events {
        event["offsetMs"] = json!(shifted(event["offsetMs"].as_u64().unwrap_or(0), &cuts));
    }
    *duration_ms = shifted(*duration_ms, &cuts);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(value: &Value) -> Vec<Span> {
        value.as_array().unwrap().iter().map(|pair| (pair[0].as_u64().unwrap(), pair[1].as_u64().unwrap())).collect()
    }

    #[test]
    fn idle_cuts_match_the_node_server() {
        let cases: Value = serde_json::from_str(include_str!("../../../test/idle-cuts.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let events: Vec<Value> = case["requests"]
                .as_array()
                .unwrap()
                .iter()
                .map(|request| json!({ "kind": "http.request", "offsetMs": request[0], "data": { "durationMs": request[1], "resourceType": request[2] } }))
                .collect();
            let cuts = idle_cuts(&spans(&case["shown"]), &events);
            assert_eq!(cuts, spans(&case["cuts"]), "{}", case["name"]);
            for (at, moved) in spans(&case["shifts"]) {
                assert_eq!(shifted(at, &cuts), moved, "{}", case["name"]);
            }
        }
    }

    #[test]
    fn captions_and_the_filter_match_the_node_server() {
        assert_eq!([reading_ms("Save"), reading_ms(&"x".repeat(40)), reading_ms(&"x".repeat(400))], [700, 1100, 2700]);
        assert_eq!(trim_filter(&[(1000, 2500), (4000, 9000)]), "fps=25,select='not(gte(t,1.000)*lt(t,2.500)+gte(t,4.000)*lt(t,9.000))',setpts=N/(25*TB)");
    }

    #[test]
    fn an_assertion_says_what_was_found() {
        let shown = json!({ "target": { "role": "button", "name": "Save" }, "visible": true });
        let hidden = json!({ "target": { "testId": "menu" }, "visible": false });
        assert_eq!([check_text(&shown, true), check_text(&shown, false)], ["\"Save\" is visible", "\"Save\" is not visible"]);
        assert_eq!([check_text(&hidden, true), check_text(&hidden, false)], ["\"menu\" is not visible", "\"menu\" is visible"]);
        assert_eq!(check_text(&json!({ "target": { "testId": "list" }, "text": "#1002" }), false), "Does not contain \"#1002\"");
        assert_eq!(check_text(&json!({ "url": "/done" }), true), "URL contains /done");
    }

    #[tokio::test]
    async fn a_video_that_cannot_be_cut_only_loses_the_time_before_its_first_frame() {
        let mut events = vec![json!({ "kind": "action.api", "offsetMs": 9000, "data": {} })];
        let (mut duration, mut warnings) = (11_000, Vec::new());
        trim_idle(Path::new("/nonexistent/zapp.webm"), 400, &[(500, 2000), (9000, 11_000)], &mut events, &mut duration, &mut warnings).await;
        assert_eq!((events[0]["offsetMs"].as_u64(), duration), (Some(8600), 10_600));
        assert!(warnings[0].starts_with("Idle time was not cut from the video: "), "{warnings:?}");
    }
}
