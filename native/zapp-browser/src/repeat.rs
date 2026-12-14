//! Desktop runner: one request on stdin, newline-delimited progress and result on stdout.
use std::{
    collections::HashSet,
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chromiumoxide::{
    Browser, BrowserConfig, Page,
    cdp::browser_protocol::{
        fetch::{
            ContinueRequestParams, EnableParams, EventRequestPaused, FailRequestParams,
            RequestPattern,
        },
        network::{ErrorReason, ResourceType},
        page::{AddScriptToEvaluateOnNewDocumentParams, GetFrameTreeParams},
    },
    detection::{DetectionOptions, default_executable},
    handler::viewport::Viewport,
};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use url::{Origin, Url};

use crate::{
    locator::check_target,
    session::{self, Expectation},
};

pub fn contains_input(value: &Value, inputs: &HashSet<String>) -> bool {
    match value {
        Value::String(text) => inputs.iter().any(|input| {
            !input.is_empty() && (text == input || input.len() >= 4 && text.contains(input))
        }),
        Value::Array(items) => items.iter().any(|item| contains_input(item, inputs)),
        Value::Object(items) => items.values().any(|item| contains_input(item, inputs)),
        _ => false,
    }
}

fn emit(value: Value) {
    let _ = writeln!(std::io::stdout().lock(), "{value}");
}

fn result(status: &str, message: &str, step: Option<usize>, assertions: usize) -> Value {
    json!({ "status": status, "message": message, "step": step, "assertionsPassed": assertions })
}

fn url(value: &Value) -> Result<Url, &'static str> {
    let parsed = Url::parse(value.as_str().unwrap_or_default()).map_err(|_| "Invalid test URL.")?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("The target must be an HTTP(S) URL without credentials.");
    }
    Ok(parsed)
}

pub async fn main() {
    let started = Instant::now();
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    let request = match stdin.read_line(&mut line).await {
        Ok(size) if size > 0 && size <= 512 * 1024 => serde_json::from_str(&line).ok(),
        _ => None,
    };
    let mut outcome = match request {
        Some(request) => run(request, stdin).await,
        None => result("unavailable", "Invalid repeat request.", None, 0),
    };
    outcome["durationMs"] = json!(started.elapsed().as_millis() as u64);
    emit(outcome);
    // The stdin reader may still be waiting on its blocking thread when a run finishes normally.
    std::process::exit(0);
}

async fn run(request: Value, mut stdin: BufReader<tokio::io::Stdin>) -> Value {
    let test = &request["test"];
    let Some(steps) = test["steps"]
        .as_array()
        .filter(|steps| steps.len() <= 100 && steps.iter().any(|step| step["action"] == "expect"))
    else {
        return result("unavailable", "Invalid test steps.", None, 0);
    };
    if test["version"].as_u64() != Some(1) {
        return result(
            "unavailable",
            "Update Zapp Desktop to run this test format.",
            None,
            0,
        );
    }
    let start = match url(&test["url"]) {
        Ok(url) => url,
        Err(error) => return result("unavailable", error, None, 0),
    };
    let size = |key: &str| {
        test["viewport"][key]
            .as_u64()
            .filter(|size| (100..=4000).contains(size))
            .map(|size| size as u32)
    };
    let (Some(width), Some(height)) = (size("width"), size("height")) else {
        return result("unavailable", "Invalid test viewport.", None, 0);
    };
    if steps.iter().enumerate().any(|(index, step)| {
        step["action"] == "fill" && {
            let parameter = format!("input-{}", index + 1);
            step["args"]["parameter"].as_str() != Some(parameter.as_str())
                || request["inputs"][parameter.as_str()]
                    .as_str()
                    .is_none_or(|value| value.len() > 4096)
        }
    }) {
        return result("unavailable", "Enter the required test inputs.", None, 0);
    }
    let Ok(executable) = default_executable(DetectionOptions {
        msedge: true,
        unstable: false,
    }) else {
        return result(
            "unavailable",
            "Install Chrome, Chromium, or Edge to run this test.",
            None,
            0,
        );
    };
    let Ok(dir) = session::temp_dir() else {
        return result(
            "unavailable",
            "Could not create a temporary browser profile.",
            None,
            0,
        );
    };
    let config = BrowserConfig::builder()
        .chrome_executable(executable)
        .user_data_dir(dir.join("profile"))
        .disable_default_args()
        .respect_https_errors()
        .args([
            "disable-background-networking",
            "no-first-run",
            "disable-extensions",
        ])
        .window_size(width, height)
        .viewport(Viewport {
            width,
            height,
            device_scale_factor: Some(1.0),
            emulating_mobile: false,
            is_landscape: width >= height,
            has_touch: false,
        })
        .build();
    let mut stop = [0u8];
    let outcome = match config {
        Ok(config) => match tokio::select! {
            biased;
            _ = stdin.read(&mut stop) => None,
            launched = tokio::time::timeout(Duration::from_secs(30), Browser::launch(config)) => Some(launched),
        } {
            Some(Ok(Ok((mut browser, mut handler)))) => {
                let task = tokio::spawn(async move { while handler.next().await.is_some() {} });
                let outcome = tokio::select! {
                    biased;
                    _ = stdin.read(&mut stop) => result("stopped", "Run stopped.", None, 0),
                    outcome = drive(&browser, start, steps, &request["inputs"]) => outcome,
                };
                session::close_browser(&mut browser).await;
                task.abort();
                outcome
            }
            None => result("stopped", "Run stopped.", None, 0),
            _ => result(
                "unavailable",
                "Could not launch the local browser.",
                None,
                0,
            ),
        },
        Err(_) => result(
            "unavailable",
            "Could not configure the local browser.",
            None,
            0,
        ),
    };
    let _ = std::fs::remove_dir_all(dir);
    outcome
}

async fn drive(browser: &Browser, start: Url, steps: &[Value], inputs: &Value) -> Value {
    let Ok(page) = browser.new_page("about:blank").await else {
        return result("unavailable", "Could not open a browser tab.", None, 0);
    };
    let origin = start.origin();
    let blocked = Arc::new(AtomicBool::new(false));
    let Ok(interception) = restrict_navigation(&page, origin.clone(), blocked.clone()).await else {
        return result(
            "unavailable",
            "Could not restrict browser navigation to the test target.",
            None,
            0,
        );
    };
    let outcome = execute(&page, start, origin, &blocked, steps, inputs).await;
    interception.abort();
    outcome
}

async fn restrict_navigation(
    page: &Page,
    origin: Origin,
    blocked: Arc<AtomicBool>,
) -> Result<tokio::task::JoinHandle<()>, String> {
    // Keep opened links in this tab, where document requests and redirects can be checked.
    page.execute(AddScriptToEvaluateOnNewDocumentParams::new(
        "window.open = (url) => { if (url) window.location.assign(url); return null }; \
         addEventListener('click', event => { const link = event.target?.closest?.('a[target]'); if (link) link.target = '_self' }, true); \
         addEventListener('submit', event => { if (event.target instanceof HTMLFormElement) event.target.target = '_self' }, true);",
    )).await.map_err(session::err)?;
    let frame = page
        .execute(GetFrameTreeParams::default())
        .await
        .map_err(session::err)?
        .result
        .frame_tree
        .frame
        .id;
    let mut requests = page
        .event_listener::<EventRequestPaused>()
        .await
        .map_err(session::err)?;
    page.execute(
        EnableParams::builder()
            .pattern(
                RequestPattern::builder()
                    .resource_type(ResourceType::Document)
                    .build(),
            )
            .build(),
    )
    .await
    .map_err(session::err)?;
    let page = page.clone();
    Ok(tokio::spawn(async move {
        while let Some(event) = requests.next().await {
            if event.frame_id != frame
                || Url::parse(&event.request.url).is_ok_and(|url| url.origin() == origin)
            {
                let _ = page
                    .execute(ContinueRequestParams::new(event.request_id.clone()))
                    .await;
            } else {
                blocked.store(true, Ordering::Relaxed);
                let _ = page
                    .execute(FailRequestParams::new(
                        event.request_id.clone(),
                        ErrorReason::BlockedByClient,
                    ))
                    .await;
            }
        }
    }))
}

async fn execute(
    page: &Page,
    start: Url,
    origin: Origin,
    blocked: &AtomicBool,
    steps: &[Value],
    inputs: &Value,
) -> Value {
    emit(json!({ "step": 0, "action": "open target" }));
    let opened = tokio::time::timeout(Duration::from_secs(20), page.goto(start.as_str())).await;
    if blocked.load(Ordering::Relaxed) {
        return result(
            "unavailable",
            "The target navigated outside the saved origin.",
            None,
            0,
        );
    }
    if !matches!(opened, Ok(Ok(_))) {
        return result(
            "unavailable",
            "Could not reach the saved target. Check that the application is running.",
            None,
            0,
        );
    }
    let mut passed = 0;
    for (index, step) in steps.iter().enumerate() {
        let action = step["action"].as_str().unwrap_or_default();
        emit(json!({ "step": index + 1, "action": action, "assertionsPassed": passed }));
        let done = tokio::time::timeout(
            Duration::from_secs(15),
            perform(page, action, &step["args"], &origin, inputs),
        )
        .await;
        if blocked.load(Ordering::Relaxed) {
            return result(
                "failed",
                "The page tried to navigate outside the saved origin.",
                Some(index + 1),
                passed,
            );
        }
        match done {
            Ok(Ok(())) if action == "expect" => passed += 1,
            Ok(Ok(())) => {}
            Ok(Err(error)) => return result("failed", &error, Some(index + 1), passed),
            Err(_) => return result("failed", "The step timed out.", Some(index + 1), passed),
        }
    }
    result("passed", "All steps and assertions passed.", None, passed)
}

async fn perform(
    page: &Page,
    action: &str,
    args: &Value,
    origin: &Origin,
    inputs: &Value,
) -> Result<(), String> {
    let target = &args["target"];
    let argument = |key: &str| {
        args[key]
            .as_str()
            .ok_or_else(|| "Invalid saved step.".to_owned())
    };
    if matches!(action, "click" | "fill" | "select")
        || action == "expect" && args.get("url").is_none()
    {
        check_target(target).map_err(|_| "Invalid saved locator.")?;
    }
    let action_result = match action {
        "navigate" => {
            let next = url(&args["url"])?;
            if &next.origin() != origin {
                return Err("Navigation leaves the saved origin.".into());
            }
            page.goto(next.as_str())
                .await
                .map(|_| ())
                .map_err(session::err)
        }
        "click" => session::click(page, target).await,
        "fill" => {
            let value = inputs[argument("parameter")?]
                .as_str()
                .ok_or("Missing test input.")?;
            session::fill(page, target, value).await
        }
        "press" => session::press(page, argument("key")?).await,
        "select" => session::select(page, target, argument("value")?).await,
        "expect" => {
            let (what, label) = if let Some(visible) = args["visible"].as_bool() {
                (
                    Expectation::Visible(visible),
                    if visible {
                        "visible element"
                    } else {
                        "hidden or absent element"
                    },
                )
            } else if let Some(text) = args["text"].as_str() {
                (Expectation::Text(text), "expected text")
            } else {
                (Expectation::Url(argument("url")?), "expected URL")
            };
            return session::expect(page, args.get("target"), what)
                .await
                .map_err(|_| format!("Assertion did not find the {label}."));
        }
        _ => return Err("Unsupported saved action.".into()),
    };
    // Browser errors can contain typed values or private page state.
    action_result.map_err(|_| format!("Could not complete the {action} step."))
}
