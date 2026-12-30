//! The MCP tools: names, descriptions and argument schemas match `src/mcp.js`.

use serde_json::{Value, json};

use crate::{
    auth,
    clean::{clean_text, clean_url, first_lines, redact_filled},
    guide,
    locator::{check_target, check_url, describe_target},
    pace::{HOLD_ACTION, Show, check_text},
    report,
    session::{self, Expectation, Session, err},
    upload::{self, Report},
};

const PROTOCOL_VERSION: &str = "2025-03-26";

fn check_cdp_endpoint(value: &str) -> Result<(), String> {
    let url = url::Url::parse(value).map_err(|_| format!("{value} is not a valid URL"))?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") || !loopback {
        return Err("cdpEndpoint must be an http or ws URL on this machine (127.0.0.1 or localhost).".to_owned());
    }
    Ok(())
}

fn target_schema() -> Value {
    let string = json!({ "type": "string" });
    json!({
        "type": "object",
        "description": "The element: exactly one of role (with optional name), testId, label, text or selector.",
        "properties": { "role": string, "name": string, "testId": string, "label": string, "text": string, "selector": string },
    })
}

/// name, description, input schema: the same list and order as the Node server.
fn tools() -> Vec<(&'static str, &'static str, Value)> {
    let string = json!({ "type": "string" });
    let target = target_schema();
    vec![
        ("login", "Sign in to Zapp from here: opens the browser on the Zapp sign-in page and stores the sign-in. Call it when another tool says you are not signed in, then tell the user to finish signing in in the browser.", json!({
            "type": "object",
            "properties": { "workspace": { "type": "string", "description": "Workspace id; default the one the account opens in." } },
        })),
        ("start_session", "Start a browser and recording, and open url. Call first; one session at a time.", json!({
            "type": "object", "required": ["url", "title"],
            "properties": {
                "url": { "type": "string", "description": "The page to open." },
                "title": { "type": "string", "description": "What is being proven; becomes the report title." },
                "viewport": { "type": "object", "properties": { "width": { "type": "number" }, "height": { "type": "number" } }, "description": "Default 1280x720." },
                "downloadChromium": { "type": "boolean", "description": "Only after the user agreed: download Chromium once when no Chrome, Chromium or Edge is installed." },
                "cdpEndpoint": { "type": "string", "description": "Use a browser that is already running with remote debugging (for example Moli at http://127.0.0.1:9333) instead of launching one." },
                "mode": { "type": "string", "enum": ["video", "guide"], "description": "video (default): a recording with a verdict, to prove a change. guide: a step-by-step guide like Tango: every navigate, click, fill, press and select becomes a step with a screenshot, and finish returns the notes link. A guide needs no ffmpeg." },
            },
        })),
        ("navigate", "Go to a URL.", json!({ "type": "object", "required": ["url"], "properties": { "url": string } })),
        ("click", "Click an element.", json!({ "type": "object", "required": ["target"], "properties": { "target": target } })),
        ("fill", "Type into an input. The value is not recorded as an event, but it can show in the video (except in password fields) and in request bodies the page sends; request-body fields exactly equal to it are redacted before upload. In a guide the step screenshot is taken before the text is typed, but later screenshots can show the field filled. Do not type real secrets.",
            json!({ "type": "object", "required": ["target", "value"], "properties": { "target": target, "value": string } })),
        ("press", "Press a key, e.g. Enter or Control+A.", json!({ "type": "object", "required": ["key"], "properties": { "key": string } })),
        ("select", "Choose an option (by value or label) in a select.",
            json!({ "type": "object", "required": ["target", "value"], "properties": { "target": target, "value": string } })),
        ("snapshot", "A compact accessibility tree of the page plus its data-testid elements, to pick targets with. Not recorded.", json!({ "type": "object", "properties": {} })),
        ("screenshot", "A PNG screenshot of the page, for when the tree is not enough. Not recorded.", json!({ "type": "object", "properties": {} })),
        ("expect", "Check something and record it as a pass or fail assertion: target visible (true or false), target contains text, or the page url contains a string. Give one of visible, text, url.",
            json!({ "type": "object", "properties": { "target": target, "visible": { "type": "boolean" }, "text": string, "url": string } })),
        ("note", "Say why you are doing the next step. Recorded as a step on the timeline. In a guide session it is the description of the next step (title overrides the automatic one, like Click \"Save\"); a note that no action follows becomes a text-only step.",
            json!({ "type": "object", "required": ["text"], "properties": { "text": string, "title": { "type": "string", "description": "Guide sessions only: the title of the next step." } } })),
        ("finish", "Stop recording, upload to Zapp and return the report link. A proof session needs the verdict and a short summary. A guide session needs only the summary and returns url (the report) and notesUrl (the step-by-step notes).",
            json!({ "type": "object", "required": ["summary"], "properties": { "verdict": { "type": "string", "enum": ["pass", "fail"] }, "summary": string, "saveTest": { "type": "boolean", "description": "Save the session as a test case for Repeat test in Zapp Desktop." } } })),
        ("cancel", "Throw the session away without uploading.", json!({ "type": "object", "properties": {} })),
        ("get_report", "Read a Zapp report from its share link, without opening a browser: title, description, environment and what went wrong (console errors, failed requests, failed step, last action); signed in, also its comments and linked resources. Start here, then use get_console_logs, get_network_requests, get_network_request, get_actions, get_user_steps, get_report_chapters, list_screens and get_screen_at. Public and link-shared reports work without a sign-in (a link with #share=<token> too); a private report needs the login tool first.",
            json!({ "type": "object", "required": ["url"], "properties": { "url": { "type": "string", "description": "The report link, e.g. https://zapp.example/app/s/<id>." } } })),
        ("get_actions", "The steps and user actions of a report, in order, with the time on the recording and which failed.",
            json!({ "type": "object", "required": ["url"], "properties": { "url": string, "limit": { "type": "number", "description": "Default 100." } } })),
        ("get_console_logs", "The console messages of a report with their level and time on the recording.",
            json!({ "type": "object", "required": ["url"], "properties": { "url": string, "level": { "type": "string", "description": "Only this level, e.g. error or warn." }, "search": { "type": "string", "description": "At least 2 characters." }, "limit": { "type": "number", "description": "Default 100." } } })),
        ("get_network_requests", "The network requests of a report: id, time, method, status, url. failedOnly keeps the ones that failed or answered 4xx or 5xx. search looks inside urls and in recorded request and response bodies. Use an id with get_network_request for headers and bodies.",
            json!({ "type": "object", "required": ["url"], "properties": { "url": string, "failedOnly": { "type": "boolean" }, "search": { "type": "string", "description": "At least 2 characters." }, "limit": { "type": "number", "description": "Default 100." } } })),
        ("get_network_request", "One network request of a report with its request and response headers and bodies (bodies are trimmed to 4000 characters).",
            json!({ "type": "object", "required": ["url", "requestId"], "properties": { "url": string, "requestId": { "type": "string", "description": "The id from get_network_requests." } } })),
        ("get_user_steps", "What the user did in a report as readable steps with times, for example Clicked \"Pay now\" button, Went to /checkout. Typed values are never recorded. Needs a sign-in.",
            json!({ "type": "object", "required": ["url"], "properties": { "url": string } })),
        ("get_report_chapters", "A report split into chapters at each navigation and each error, with start and end times in milliseconds. Needs a sign-in.",
            json!({ "type": "object", "required": ["url"], "properties": { "url": string } })),
        ("list_screens", "The screen snapshots taken while a report was recorded (what was on screen, as text): time, why it was taken, page url and title. Read one with get_screen_at. Needs a sign-in.",
            json!({ "type": "object", "required": ["url"], "properties": { "url": string } })),
        ("get_screen_at", "What was on screen at a time of a report (atMs, milliseconds on its timeline): the latest snapshot at or before it, with the page url, viewport, scroll position and a text outline of the page. Needs a sign-in.",
            json!({ "type": "object", "required": ["url", "atMs"], "properties": { "url": string, "atMs": { "type": "number" } } })),
        ("get_frame", "A picture of the recording of a report at a time (atMs, milliseconds on its timeline, as in the other tools): the video frame, or the screenshot for a screenshot report. Needs ffmpeg on this machine for videos. Private reports need a sign-in.",
            json!({ "type": "object", "required": ["url", "atMs"], "properties": { "url": string, "atMs": { "type": "number" } } })),
        ("add_comment", "Comment on a report, optionally pinned to a time (offsetMs, milliseconds on its timeline). Workspace members only, and the sign-in must allow writing; with a read-only sign-in Zapp answers that a token with write access is needed.",
            json!({ "type": "object", "required": ["url", "body"], "properties": { "url": string, "body": string, "offsetMs": { "type": "number" } } })),
    ]
}

/// Argument validation, a port of `validate` in `src/mcp.js`. Returns an error message, or None.
pub fn validate(schema: &Value, value: &Value, path: &str) -> Option<String> {
    let name = if path.is_empty() { "arguments" } else { path };
    let prefix = if path.is_empty() { String::new() } else { format!("{path}.") };
    let kind = schema["type"].as_str().unwrap_or_default();
    if kind == "object" {
        let Some(map) = value.as_object() else { return Some(format!("{name} must be an object")) };
        for key in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !map.contains_key(key) {
                return Some(format!("{prefix}{key} is required"));
            }
        }
        for (key, child) in map {
            let Some(child_schema) = schema["properties"].get(key) else { return Some(format!("{prefix}{key} is not a known argument")) };
            if let Some(problem) = validate(child_schema, child, &format!("{prefix}{key}")) {
                return Some(problem);
            }
        }
        return None;
    }
    let right = match kind {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        _ => true,
    };
    if !right {
        return Some(format!("{name} must be a {kind}"));
    }
    if let Some(allowed) = schema["enum"].as_array() {
        if !allowed.contains(value) {
            let list: Vec<&str> = allowed.iter().filter_map(Value::as_str).collect();
            return Some(format!("{name} must be one of {}", list.join(", ")));
        }
    }
    None
}

/// A tool's result: JSON text, or an image.
enum Out {
    Json(Value),
    Image(String),
}

#[derive(Default)]
pub struct Mcp {
    session: Option<Session>,
    start_url: String,
    destination: (String, String),
    steps: Vec<Value>,
    action_failed: bool,
    upload: upload::Upload,
    published: Option<(String, String)>,
    pending_login: Option<(String, tokio::task::JoinHandle<()>)>,
}

struct RpcError(i64, String);

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

impl Mcp {
    pub async fn close(&mut self) {
        if let Some(session) = self.session.take() {
            session.cancel().await;
        }
    }

    /// One JSON-RPC message in, the response out (None for notifications).
    pub async fn handle(&mut self, message: Value) -> Option<Value> {
        let id = message.get("id").cloned();
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let result: Result<Value, RpcError> = match method {
            "initialize" => Ok(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION), "capabilities": { "tools": {} },
                "serverInfo": { "name": "zapp-playwright", "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools().into_iter().map(|(name, description, schema)| json!({ "name": name, "description": description, "inputSchema": schema })).collect::<Vec<_>>() })),
            "tools/call" => self.call_tool(params).await,
            _ if id.is_none() => return None,
            _ => Err(RpcError(-32601, format!("Method not found: {method}"))),
        };
        let id = id?;
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(RpcError(code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        })
    }

    async fn call_tool(&mut self, params: &Value) -> Result<Value, RpcError> {
        let name = params["name"].as_str().unwrap_or_default();
        let Some((_, _, schema)) = tools().into_iter().find(|(tool, _, _)| *tool == name) else {
            return Err(RpcError(-32602, format!("Unknown tool {}", params["name"].as_str().unwrap_or("undefined"))));
        };
        let args = if params["arguments"].is_null() { json!({}) } else { params["arguments"].clone() };
        let text = |value: String, is_error: bool| {
            let mut result = json!({ "content": [{ "type": "text", "text": value }] });
            if is_error {
                result["isError"] = json!(true);
            }
            result
        };
        if let Some(problem) = validate(&schema, &args, "") {
            return Ok(text(format!("Invalid arguments for {name}: {problem}"), true));
        }
        let result = self.run(name, &args).await;
        if let Some(session) = &self.session
            && session.stopped.is_none()
            && matches!(name, "navigate" | "click" | "fill" | "press" | "select" | "expect")
        {
            if result.is_err() || self.steps.len() >= 100 {
                self.action_failed = true;
            } else {
                let mut args = args;
                if name == "fill" {
                    args = json!({ "target": args["target"], "parameter": format!("input-{}", self.steps.len() + 1) });
                }
                self.steps.push(json!({ "action": name, "args": args }));
            }
        }
        Ok(match result {
            Ok(Out::Json(value)) => text(value.to_string(), false),
            Ok(Out::Image(data)) => json!({ "content": [{ "type": "image", "data": data, "mimeType": "image/png" }] }),
            Err(message) => text(message, true),
        })
    }

    fn session(&mut self) -> Result<&mut Session, String> {
        let session = self.session.as_mut().ok_or("No session. Call start_session first.")?;
        if session.stopped.is_some() {
            return Err("The session is stopped, only finish (to retry the upload) or cancel work.".to_owned());
        }
        Ok(session)
    }

    async fn run(&mut self, name: &str, args: &Value) -> Result<Out, String> {
        let string = |key: &str| args[key].as_str().unwrap_or_default().to_owned();
        match name {
            "login" => self.login(args["workspace"].as_str()).await.map(Out::Json),
            "start_session" => self.start(args).await.map(Out::Json),
            "navigate" => {
                let url = string("url");
                check_url(&url)?;
                let page = self.session()?.page.clone();
                let title = guide::page_title(&url);
                self.guided(title, None, true, Show::Nothing, &format!("goto {url}"), async move {
                    page.goto(url.as_str()).await.map_err(err)?;
                    Ok(url_result(&page).await)
                })
                .await
                .map(Out::Json)
            }
            "click" => {
                let target = args["target"].clone();
                let label = format!("click {}", describe_target(&target)?);
                let page = self.session()?.page.clone();
                let title = guide::step_title("Click", &target, None);
                let at = target.clone();
                self.guided(title, Some(&at), false, Show::Click, &label, async move { session::click(&page, &target).await.map(|()| json!({ "clicked": true })) }).await.map(Out::Json)
            }
            "fill" => {
                let (target, value) = (args["target"].clone(), string("value"));
                let label = format!("fill {} (value not recorded)", describe_target(&target)?);
                let page = self.session()?.page.clone();
                let typed = value.clone();
                let title = guide::step_title("Type in", &target, None);
                let at = target.clone();
                let result = self.guided(title, Some(&at), false, Show::Type(value.clone()), &label, async move { session::fill(&page, &target, &typed).await.map(|()| json!({ "filled": true })) }).await?;
                if !value.is_empty() {
                    self.session()?.filled.insert(value);
                }
                Ok(Out::Json(result))
            }
            "press" => {
                let key = string("key");
                let page = self.session()?.page.clone();
                let pressed = key.clone();
                self.guided(format!("Press {key}"), None, true, Show::Label(key.clone()), &format!("press {key}"), async move { session::press(&page, &pressed).await.map(|()| json!({ "pressed": pressed })) }).await.map(Out::Json)
            }
            "select" => {
                let (target, value) = (args["target"].clone(), string("value"));
                let label = format!("select {} in {}", json!(value), describe_target(&target)?);
                let page = self.session()?.page.clone();
                let title = guide::step_title("Select", &target, Some(&value));
                let at = target.clone();
                self.guided(title, Some(&at), false, Show::Label(value.clone()), &label, async move { session::select(&page, &target, &value).await.map(|()| json!({ "selected": value })) }).await.map(Out::Json)
            }
            "snapshot" => session::snapshot(&self.session()?.page).await.map(Out::Json),
            "screenshot" => {
                let session = self.session()?;
                if let Some(pace) = &session.pace {
                    pace.visible(false).await;
                }
                let image = session::screenshot(&session.page).await;
                if let Some(pace) = &session.pace {
                    pace.visible(true).await;
                }
                image.map(Out::Image)
            }
            "expect" => self.expect(args).await.map(Out::Json),
            "note" => {
                let (text, title) = (string("text"), args["title"].as_str().map(str::to_owned));
                let session = self.session()?;
                if session.guide {
                    if text.trim().is_empty() {
                        return Err("A note needs some text.".to_owned());
                    }
                    session.flush_note();
                    session.pending = Some(guide::Note { title, text: text.clone() });
                }
                if let Some(pace) = &mut session.pace {
                    pace.begin().await;
                }
                session.rec.mark(&format!("Note: {text}"), false);
                if let Some(pace) = &mut session.pace {
                    let hold = pace.caption(&text).await;
                    pace.end(hold);
                }
                Ok(Out::Json(json!({ "noted": true })))
            }
            "finish" => self.finish(&string("verdict"), &string("summary"), args["saveTest"].as_bool() == Some(true)).await.map(Out::Json),
            "cancel" => Ok(Out::Json(match self.session.take() {
                Some(session) => {
                    session.cancel().await;
                    json!({ "cancelled": true })
                }
                None => json!({ "cancelled": false }),
            })),
            "get_frame" => {
                let config = auth::resolve_config(env).await.unwrap_or_default();
                let reader = report::Reader::new(args["url"].as_str().unwrap_or_default(), &config)?;
                reader.frame(args["atMs"].as_i64().unwrap_or(0)).await.map(Out::Image)
            }
            "get_report" | "get_actions" | "get_console_logs" | "get_network_requests" | "get_network_request" | "get_user_steps" | "get_report_chapters" | "list_screens" | "get_screen_at" | "add_comment" => {
                self.read(name, args).await.map(Out::Json)
            }
            _ => Err(format!("Unknown tool {name}")),
        }
    }

    async fn read(&self, name: &str, args: &Value) -> Result<Value, String> {
        let config = auth::resolve_config(env).await.unwrap_or_default();
        let reader = report::Reader::new(args["url"].as_str().unwrap_or_default(), &config)?;
        let limit = args["limit"].as_u64().map_or(100, |limit| limit as usize);
        let search = args["search"].as_str();
        match name {
            "get_report" => reader.report().await,
            "get_actions" => reader.actions(limit).await,
            "get_console_logs" => reader.console_logs(args["level"].as_str(), search, limit).await,
            "get_network_requests" => reader.network(args["failedOnly"] == true, search, limit).await,
            "get_network_request" => reader.request(args["requestId"].as_str().unwrap_or_default()).await,
            "get_user_steps" => reader.steps().await,
            "get_report_chapters" => reader.chapters().await,
            "list_screens" => reader.screens().await,
            "get_screen_at" => reader.screen_at(args["atMs"].as_i64().unwrap_or(0)).await,
            _ => reader.comment(args["body"].as_str().unwrap_or_default(), args["offsetMs"].as_i64()).await,
        }
    }

    async fn login(&mut self, workspace: Option<&str>) -> Result<Value, String> {
        use std::{process::Stdio, time::Duration};
        use tokio::io::{AsyncBufReadExt, BufReader};
        if let Ok((_, _, workspace)) = auth::resolve_config(env).await?.require() {
            return Ok(json!({ "signedIn": true, "workspace": workspace }));
        }
        let waiting = |url: &str| json!({
            "waitingForSignIn": true, "url": url,
            "message": "The browser opened on the Zapp sign-in page. Tell the user to sign in there; once it says signed in, continue. If it did not open, give the user the url.",
        });
        if let Some((url, task)) = &self.pending_login
            && !task.is_finished()
        {
            return Ok(waiting(url));
        }
        let cli = env("ZAPP_CLI").ok_or("Sign in with `npx @usezapp/playwright login` in a terminal: this server was not started by the zapp-playwright CLI.")?;
        let mut command = tokio::process::Command::new(env("ZAPP_NODE").unwrap_or_else(|| "node".to_owned()));
        command.arg(cli).arg("login");
        if let Some(workspace) = workspace {
            command.args(["--workspace", workspace]);
        }
        let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(err)?;
        let mut lines = BufReader::new(child.stderr.take().ok_or("no stderr")?).lines();
        let url = tokio::time::timeout(Duration::from_secs(20), async {
            let mut last = String::new();
            while let Some(line) = lines.next_line().await.map_err(err)? {
                if let Some(url) = line.split_whitespace().find(|word| word.starts_with("http://") || word.starts_with("https://")) {
                    return Ok(url.to_owned());
                }
                last = line;
            }
            Err(format!("The sign-in did not start: {last}"))
        })
        .await
        .map_err(|_| "The sign-in did not start in time.".to_owned())??;
        let task = tokio::spawn(async move {
            while let Ok(Some(_)) = lines.next_line().await {}
            let _ = child.wait().await;
        });
        let answer = waiting(&url);
        self.pending_login = Some((url, task));
        Ok(answer)
    }

    async fn start(&mut self, args: &Value) -> Result<Value, String> {
        let url = args["url"].as_str().unwrap_or_default().to_owned();
        if self.session.is_some() {
            return Err("A session is already running. Call finish or cancel first.".to_owned());
        }
        check_url(&url)?;
        let (server, _, workspace) = auth::resolve_config(env).await?.require()?;
        let size = |key: &str, default: u32| args["viewport"][key].as_f64().map_or(default, |value| value.clamp(100.0, 4000.0) as u32);
        let viewport = (size("width", 1280), size("height", 720));
        let cdp = args["cdpEndpoint"].as_str().map(str::to_owned);
        if let Some(endpoint) = &cdp {
            check_cdp_endpoint(endpoint)?;
        }
        let choice = session::BrowserChoice { download: args["downloadChromium"].as_bool() == Some(true), cdp };
        let dir = session::temp_dir()?;
        let guide = args["mode"].as_str() == Some("guide");
        match Session::start(args["title"].as_str().unwrap_or_default().to_owned(), viewport, dir.clone(), choice, guide).await {
            Ok(session) => self.session = Some(session),
            Err(error) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(error);
            }
        }
        self.destination = (server, workspace);
        self.start_url = url.clone();
        self.steps.clear();
        self.upload = upload::Upload::default();
        self.published = None;
        let page = self.session()?.page.clone();
        let title = guide::page_title(&url);
        let result = self.guided(title, None, true, Show::Nothing, &format!("goto {url}"), async move {
            page.goto(url.as_str()).await.map_err(err)?;
            let mut result = url_result(&page).await;
            result["started"] = json!(true);
            Ok(result)
        })
        .await;
        self.action_failed = result.is_err();
        result
    }

    /// In a guide session an action also becomes a step with a screenshot: taken before a click, fill or select (with
    /// the element's centre as the mark), after a navigation or key press. Elsewhere it is just `step_raw`.
    async fn guided(&mut self, title: String, target: Option<&Value>, after: bool, show: Show, label: &str, work: impl Future<Output = Result<Value, String>>) -> Result<Value, String> {
        let session = self.session()?;
        if let Some(pace) = &mut session.pace {
            pace.begin().await;
            let presented = pace.present(target, show).await;
            let result = match presented {
                Ok(()) => self.step_raw(label, work).await,
                Err(message) => self.step_raw(label, async { Err(message) }).await,
            };
            if let Some(pace) = &mut self.session()?.pace {
                pace.restore().await;
                pace.end(HOLD_ACTION);
            }
            return result;
        }
        if session.shots.len() >= guide::MAX_STEPS {
            return Err(format!("A guide holds at most {} steps. Call finish.", guide::MAX_STEPS));
        }
        let page = session.page.clone();
        let before = if after { None } else { session::guide_capture(&page, target).await.ok() };
        let mut result = self.step_raw(label, work).await?;
        let (png, mark) = match before {
            Some(captured) => captured,
            None => session::guide_capture(&page, None).await?,
        };
        let session = self.session()?;
        session.add_shot(png, title, mark);
        result["step"] = json!(session.shots.len());
        Ok(result)
    }

    /// Runs `work` and puts it on the timeline as an `action.api` step, with the failure if it fails.
    async fn step_raw(&mut self, label: &str, work: impl Future<Output = Result<Value, String>>) -> Result<Value, String> {
        let rec = self.session.as_ref().ok_or("No session. Call start_session first.")?.rec.clone();
        let (at, started) = (rec.offset(), std::time::Instant::now());
        let data = |failed: bool, message: Option<String>| {
            let mut data = json!({ "type": "pw:api", "targetLabel": clean_text(label, 300), "durationMs": started.elapsed().as_millis() as u64, "failed": failed });
            if let Some(message) = message {
                data["message"] = json!(message);
            }
            data
        };
        match work.await {
            Ok(result) => {
                rec.add("action", "action.api", data(false, None), None, at);
                Ok(result)
            }
            Err(error) => {
                let message = first_lines(&error, 3);
                rec.add("action", "action.api", data(true, Some(message.clone())), None, at);
                Err(message)
            }
        }
    }

    async fn expect(&mut self, args: &Value) -> Result<Value, String> {
        let target = args.get("target");
        let (visible, text, url) = (args.get("visible"), args["text"].as_str(), args["url"].as_str());
        if [visible.is_some(), text.is_some(), url.is_some()].into_iter().filter(|given| *given).count() != 1 {
            return Err("expect needs exactly one of visible, text, url".to_owned());
        }
        if url.is_none() {
            check_target(target.ok_or("expect with visible or text needs a target")?)?;
        } else if target.is_some() {
            return Err("expect with url takes no target".to_owned());
        }
        let subject = target.map(describe_target).transpose()?.unwrap_or_default();
        let (label, what) = match (visible.and_then(Value::as_bool), text, url) {
            (_, _, Some(url)) => (format!("expect url contains {}", json!(url)), Expectation::Url(url)),
            (Some(visible), _, _) => (format!("expect {subject} {}", if visible { "visible" } else { "hidden" }), Expectation::Visible(visible)),
            (_, Some(text), _) => (format!("expect {subject} contains {}", json!(text)), Expectation::Text(text)),
            _ => return Err("expect needs exactly one of visible, text, url".to_owned()),
        };
        let session = self.session()?;
        if let Some(pace) = &mut session.pace {
            pace.begin().await;
        }
        let (at, started) = (session.rec.offset(), std::time::Instant::now());
        let outcome = session::expect(&session.page, target, what).await;
        let message = outcome.err().map(|message| first_lines(&message, 3));
        if message.is_some() { session.asserts.1 += 1 } else { session.asserts.0 += 1 }
        let mut data = json!({ "type": "expect", "targetLabel": clean_text(&label, 300), "durationMs": started.elapsed().as_millis() as u64, "failed": message.is_some() });
        if let Some(message) = &message {
            data["message"] = json!(message);
        }
        session.rec.add("action", "action.expect", data, None, at);
        if let Some(pace) = &mut session.pace {
            let hold = pace.check(message.is_none(), &check_text(args, message.is_none()), target).await;
            pace.end(hold);
        }
        Ok(match message {
            Some(message) => json!({ "pass": false, "message": message }),
            None => json!({ "pass": true }),
        })
    }

    async fn finish(&mut self, verdict: &str, summary: &str, save_test: bool) -> Result<Value, String> {
        let session = self.session.as_mut().ok_or("No session. Call start_session first.")?;
        let (url, token, workspace) = auth::resolve_config(env).await?.require()?;
        if self.destination != (url.clone(), workspace.clone()) {
            return Err("Restore the Zapp server and workspace that started this session.".to_owned());
        }
        if session.guide {
            session.flush_note();
            if session.stopped.is_none() {
                session.stop().await?;
            }
            let recording = session.stopped.as_ref().ok_or("The session did not stop")?;
            let mut events = recording.events.clone();
            redact_filled(&mut events, &session.filled);
            events.sort_by_key(|event| event["offsetMs"].as_u64().unwrap_or(0));
            let mut lines = vec![summary.to_owned()];
            lines.extend(recording.warnings.clone());
            let report = upload::GuideReport {
                title: session.title.chars().take(300).collect(),
                description: lines.join("\n").chars().take(11_000).collect(),
                environment: json!({
                    "capturedAt": recording.captured_at, "url": recording.url, "os": os_name(), "osVersion": os_version(), "browser": "chromium",
                    "windowWidth": session.viewport.0, "windowHeight": session.viewport.1, "timezone": recording.timezone,
                }),
                shots: std::mem::take(&mut session.shots),
                events,
                duration_ms: recording.duration_ms as f64,
            };
            let (link, notes, steps) = upload::publish_guide(&url, &token, &workspace, report).await?;
            if let Some(session) = self.session.take() {
                let _ = std::fs::remove_dir_all(&session.dir);
            }
            return Ok(json!({ "url": link, "notesUrl": notes, "steps": steps }));
        }
        if verdict.is_empty() {
            return Err("verdict is required (pass or fail) to finish a proof session.".to_owned());
        }
        if session.stopped.is_none() {
            if let Some(pace) = &mut session.pace {
                pace.begin().await;
            }
            session.rec.mark(&format!("Verdict {}: {summary}", verdict.to_uppercase()), verdict == "fail");
            if let Some(pace) = &mut session.pace {
                pace.card(verdict == "pass", &session.title, summary, session.asserts).await;
                pace.end(0);
            }
            session.stop().await?;
        }
        let recording = session.stopped.as_ref().ok_or("The session did not stop")?;
        let mut events = recording.events.clone();
        redact_filled(&mut events, &session.filled);
        events.sort_by_key(|event| event["offsetMs"].as_u64().unwrap_or(0));
        let (passed, failed) = session.asserts;
        let mut lines = vec![format!("Agent session, verdict {}.", verdict.to_uppercase()), summary.to_owned(), format!("Assertions: {passed} passed, {failed} failed.")];
        if !recording.warnings.is_empty() {
            lines.push(String::new());
            lines.extend(recording.warnings.clone());
        }
        let environment = json!({
            "capturedAt": recording.captured_at, "url": recording.url, "os": os_name(), "osVersion": os_version(), "browser": "chromium",
            "windowWidth": session.viewport.0, "windowHeight": session.viewport.1, "timezone": recording.timezone,
        });
        let summary_line = network_summary(&events);
        if self.published.is_none() {
            let report = Report {
                title: format!("{} · {}", verdict.to_uppercase(), session.title).chars().take(300).collect(),
                description: lines.join("\n").chars().take(11_000).collect(),
                environment,
                video: std::fs::read(&session.video_path).map_err(err)?,
                events,
                duration_ms: recording.duration_ms as f64,
            };
            self.published = Some(upload::publish(&url, &token, &workspace, report, &mut self.upload).await?);
        }
        let (id, link) = self.published.clone().ok_or("The report was not published.")?;
        let mut result = json!({ "url": link, "verdict": verdict, "assertions": { "passed": passed, "failed": failed }, "summary": summary_line });
        if save_test {
            let test = json!({
                "version": 1, "name": session.title, "url": self.start_url,
                "viewport": { "width": session.viewport.0, "height": session.viewport.1 }, "steps": self.steps,
            });
            if self.action_failed || passed + failed == 0 || crate::repeat::contains_input(&test, &session.filled) {
                result["testCase"] = json!({ "status": "not_saved", "message": "Record a clean session with an assertion and keep entered values out of the saved arguments." });
            } else {
                match upload::save_test(&url, &token, &workspace, &id, &test).await {
                    Ok(()) => result["testCase"] = json!({ "status": "saved" }),
                    Err(error) => {
                        result["testCase"] = json!({ "status": "save_failed", "message": error });
                        return Ok(result);
                    }
                }
            }
        }
        if let Some(session) = self.session.take() {
            let _ = std::fs::remove_dir_all(&session.dir);
        }
        Ok(result)
    }
}

async fn url_result(page: &chromiumoxide::Page) -> Value {
    match page.url().await.ok().flatten().and_then(|url| clean_url(&url)) {
        Some(url) => json!({ "url": url }),
        None => json!({}),
    }
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn os_version() -> String {
    std::process::Command::new("uname").arg("-r").output().ok().map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned()).unwrap_or_default()
}

/// One line an agent can trust without opening the report; the same as `networkSummary` in `src/reporter.js`.
pub fn network_summary(events: &[Value]) -> String {
    let network: Vec<&Value> = events.iter().filter(|event| event["category"] == "network" && event["data"]["method"].is_string()).collect();
    let path = |url: &str| url::Url::parse(url).map_or_else(|_| url.to_owned(), |url| url.path().to_owned());
    let writes: Vec<String> = network
        .iter()
        .filter(|event| ["POST", "PUT", "PATCH", "DELETE"].contains(&event["data"]["method"].as_str().unwrap_or_default()))
        .map(|event| {
            let data = &event["data"];
            let outcome = if data["failed"] == true { "failed".to_owned() } else { data["status"].as_i64().map_or("?".to_owned(), |status| status.to_string()) };
            format!("{} {} {outcome}", data["method"].as_str().unwrap_or_default(), path(data["url"].as_str().unwrap_or_default()))
        })
        .collect();
    let failed = network.iter().filter(|event| event["data"]["failed"] == true || event["data"]["status"].as_i64().is_some_and(|status| status >= 400)).count();
    let console_errors = events.iter().filter(|event| event["category"] == "console" && event["data"]["level"] == "error").count();
    let shown = if writes.len() > 8 { [writes[..8].to_vec(), vec![format!("+{} more", writes.len() - 8)]].concat() } else { writes };
    let writes = if shown.is_empty() { "none".to_owned() } else { shown.join(", ") };
    format!("writes: {writes} · failed requests: {failed} · console errors: {console_errors}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, url: &str, status: Option<i64>, failed: bool) -> Value {
        let mut data = json!({ "method": method, "url": url });
        if let Some(status) = status {
            data["status"] = json!(status);
        }
        if failed {
            data["failed"] = json!(true);
        }
        json!({ "category": "network", "data": data })
    }

    #[test]
    fn network_summary_matches_the_reporters_line() {
        let events = vec![
            request("GET", "https://app.test/api/users?page=1", Some(200), false),
            request("POST", "https://app.test/api/users", Some(201), false),
            request("PATCH", "https://app.test/api/users/7", Some(500), false),
            request("DELETE", "https://app.test/api/users/7", None, true),
            json!({ "category": "console", "data": { "level": "error", "message": "boom" } }),
            json!({ "category": "console", "data": { "level": "log", "message": "ok" } }),
        ];
        assert_eq!(network_summary(&events), "writes: POST /api/users 201, PATCH /api/users/7 500, DELETE /api/users/7 failed · failed requests: 2 · console errors: 1");
        assert_eq!(network_summary(&[]), "writes: none · failed requests: 0 · console errors: 0");
    }

    #[test]
    fn validation_reports_the_same_problems_as_the_node_server() {
        let schema = |name: &str| tools().into_iter().find(|tool| tool.0 == name).unwrap().2;
        let check = |name: &str, args: Value| validate(&schema(name), &args, "");
        assert_eq!(check("navigate", json!({})).as_deref(), Some("url is required"));
        assert_eq!(check("navigate", json!({ "url": 5 })).as_deref(), Some("url must be a string"));
        assert_eq!(check("click", json!({ "target": { "testId": "x", "bogus": 1 } })).as_deref(), Some("target.bogus is not a known argument"));
        assert_eq!(check("finish", json!({ "verdict": "maybe", "summary": "s" })).as_deref(), Some("verdict must be one of pass, fail"));
        assert_eq!(check("start_session", json!({ "url": "x", "title": "t", "viewport": { "width": "wide" } })).as_deref(), Some("viewport.width must be a number"));
        assert_eq!(check("note", json!("x")).as_deref(), Some("arguments must be an object"));
        assert_eq!(check("expect", json!({ "visible": true })), None);
    }

    #[tokio::test]
    async fn protocol_basics_and_tool_errors_without_a_browser() {
        let mut mcp = Mcp::default();
        let list = mcp.handle(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert_eq!(names, [
            "login", "start_session", "navigate", "click", "fill", "press", "select", "snapshot", "screenshot", "expect", "note", "finish", "cancel",
            "get_report", "get_actions", "get_console_logs", "get_network_requests", "get_network_request",
            "get_user_steps", "get_report_chapters", "list_screens", "get_screen_at", "get_frame", "add_comment",
        ]);
        let init = mcp.handle(json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } })).await.unwrap();
        assert_eq!((init["result"]["protocolVersion"].as_str(), init["result"]["serverInfo"]["name"].as_str()), (Some("2025-06-18"), Some("zapp-playwright")));
        assert!(mcp.handle(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await.is_none());
        assert_eq!(mcp.handle(json!({ "jsonrpc": "2.0", "id": 2, "method": "nope" })).await.unwrap()["error"]["code"], -32601);
        assert_eq!(mcp.handle(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "nope" } })).await.unwrap()["error"]["code"], -32602);

        let mut call = async |name: &str, arguments: Value| {
            let response = mcp.handle(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": arguments } })).await.unwrap();
            (response["result"]["isError"] == true, response["result"]["content"][0]["text"].as_str().unwrap_or_default().to_owned())
        };
        assert_eq!(call("navigate", json!({})).await, (true, "Invalid arguments for navigate: url is required".to_owned()));
        assert_eq!(call("click", json!({ "target": { "testId": "x" } })).await, (true, "No session. Call start_session first.".to_owned()));
        assert_eq!(call("cancel", json!({})).await, (false, r#"{"cancelled":false}"#.to_owned()));
        let (error, message) = call("start_session", json!({ "url": "file:///etc/passwd", "title": "t" })).await;
        assert!(error && message.starts_with("Only http(s)"), "{message}");
    }

    #[tokio::test]
    async fn start_session_says_to_sign_in_before_opening_a_browser() {
        let _guard = crate::auth::tests::SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        crate::auth::tests::temp_config_dir("signin");
        // SAFETY: tests holding SERIAL are the only code touching the environment.
        unsafe { for name in ["ZAPP_URL", "ZAPP_TOKEN", "ZAPP_WORKSPACE"] { std::env::remove_var(name) } }
        let mut mcp = Mcp::default();
        let response = mcp.handle(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "start_session", "arguments": { "url": "http://x.test", "title": "t" } } })).await.unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert!(response["result"]["content"][0]["text"].as_str().unwrap().contains("Run `npx @usezapp/playwright login` first"));
    }
}
