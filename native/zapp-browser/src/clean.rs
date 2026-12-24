//! Redaction before anything leaves the machine. A port of `src/clean.js`, so both servers redact the same way;
//! the server scrubs again when it normalizes the upload.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value, json};
use url::Url;

static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    // `pass`, `pwd`, `cvv` and `ssn` count only as whole names, so `passed` and `bypass` stay.
    Regex::new(r"(?i)authorization|cookie|password|passwd|passphrase|token|secret|api[-_ ]?key|credential|session[-_ ]?id|(^|[-_.\[\] ])(pass|pwd|cvv|ssn)($|[-_.\[\] ])").unwrap()
});
// Tokens carried in the path: recognisable ones, and long values after a segment that says what they are.
static PATH_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(z[skr]_|eyJ[A-Za-z0-9_-]{2,}\.[A-Za-z0-9_-]{2,}\.[A-Za-z0-9_-]{2,}$)").unwrap());
static PATH_PARENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(token|tokens|reset|reset-password|invite|invitations|verify|magic|magic-link|confirm|activate)$").unwrap());
// `pass` only with `=`: "PASS: 3 tests" is a result, not a password.
static PASS_PAIR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b(pass)\s*=\s*(?:"[^"]*"|'[^']*'|[^\s,;]+)"#).unwrap());

fn clean_path(path: &str) -> String {
    let mut previous = "";
    let segments: Vec<&str> = path
        .split('/')
        .map(|segment| {
            let token = PATH_TOKEN.is_match(segment) || (segment.len() >= 16 && PATH_PARENT.is_match(previous));
            previous = segment;
            if token { "[REDACTED]" } else { segment }
        })
        .collect();
    segments.join("/")
}
static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new("\x1b\\[[0-9;]*m").unwrap());
static BEARER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b(?:Bearer|Basic)\s+[^\s,;"']+"#).unwrap());
static URLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s"']+"#).unwrap());
static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(authorization|cookie|password|passwd|passphrase|pwd|cvv|ssn|token|secret|api[-_ ]?key)\s*[:=]\s*(?:"[^"]*"|'[^']*'|[^\s,;]+)"#).unwrap()
});

fn take(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub fn clean_url(value: &str) -> Option<String> {
    let mut url = Url::parse(value).ok()?;
    if !["http", "https", "ws", "wss"].contains(&url.scheme()) {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    let path = clean_path(url.path());
    url.set_path(&path);
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(name, value)| {
            let value = if PRIVATE.is_match(&name) { "[REDACTED]".to_owned() } else { value.into_owned() };
            (name.into_owned(), value)
        })
        .collect();
    if pairs.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(Some(&url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()));
    }
    Some(take(url.as_str(), 4096))
}

pub fn clean_text(value: &str, max: usize) -> String {
    let text = take(value, max);
    let text = ANSI.replace_all(&text, "");
    let text = BEARER.replace_all(&text, "[REDACTED]");
    let text = URLS.replace_all(&text, |caps: &Captures| clean_url(&caps[0]).unwrap_or_else(|| "[URL omitted]".to_owned()));
    let text = PAIR.replace_all(&text, "$1=[REDACTED]");
    PASS_PAIR.replace_all(&text, "$1=[REDACTED]").into_owned()
}

fn clean_json(value: &Value, depth: usize) -> Value {
    if depth > 10 {
        return json!("[OMITTED]");
    }
    match value {
        Value::Array(items) => Value::Array(items.iter().take(100).map(|item| clean_json(item, depth + 1)).collect()),
        Value::Object(entries) => {
            let mut out = Map::new();
            for (key, child) in entries.iter().take(100) {
                let cleaned = if PRIVATE.is_match(key) { json!("[REDACTED]") } else { clean_json(child, depth + 1) };
                out.insert(take(key, 120), cleaned);
            }
            Value::Object(out)
        }
        Value::String(text) => Value::String(clean_text(text, 1024)),
        other => other.clone(),
    }
}

/// CDP headers are an object of name to value.
pub fn clean_headers(input: &Value) -> Value {
    let Some(headers) = input.as_object() else { return json!([]) };
    Value::Array(
        headers
            .iter()
            .take(100)
            .map(|(name, value)| {
                let value = if PRIVATE.is_match(name) { "[REDACTED]".to_owned() } else { clean_text(value.as_str().unwrap_or_default(), 1024) };
                json!({ "name": take(name, 120), "value": value })
            })
            .collect(),
    )
}

/// A request or response body: JSON is kept (redacted), anything else is only described.
pub fn body(text: Option<&str>, base64: bool) -> Value {
    let Some(text) = text else { return json!({ "state": "unavailable" }) };
    if text.is_empty() {
        return json!({ "state": "empty" });
    }
    if text.chars().count() > 32_768 {
        return json!({ "state": "truncated" });
    }
    if base64 {
        return json!({ "state": "omitted", "reason": "binary" });
    }
    match serde_json::from_str::<Value>(text) {
        Ok(value) if value.is_object() || value.is_array() => json!({ "state": "captured", "value": clean_json(&value, 0) }),
        _ => json!({ "state": "omitted", "reason": "opaque_payload" }),
    }
}

/// The first `count` non-empty lines of a message, for step failures.
pub fn first_lines(text: &str, count: usize) -> String {
    clean_text(text, 4000).split('\n').map(str::trim).filter(|line| !line.is_empty()).take(count).collect::<Vec<_>>().join("\n")
}

/// Request-body fields that exactly equal a value typed with `fill` are replaced before upload.
pub fn redact_filled(events: &mut [Value], values: &std::collections::HashSet<String>) {
    fn scrub(value: &mut Value, values: &std::collections::HashSet<String>) {
        match value {
            Value::String(text) if values.contains(text.as_str()) => *text = "[REDACTED]".to_owned(),
            Value::Array(items) => items.iter_mut().for_each(|item| scrub(item, values)),
            Value::Object(entries) => entries.values_mut().for_each(|child| scrub(child, values)),
            _ => {}
        }
    }
    if values.is_empty() {
        return;
    }
    for event in events {
        if let Some(body) = event.pointer_mut("/details/request/body") {
            if body["state"] == "captured" {
                if let Some(value) = body.get_mut("value") {
                    scrub(value, values);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn short_private_names_match_whole_and_path_tokens_are_hidden() {
        let cleaned = body(Some(r#"{"pass":"a","user_pwd":"b","cvv":"c","ssn.last":"d","passphrase":"e","passed":3,"bypass":"x","className":"y"}"#), false);
        assert_eq!(cleaned["value"], json!({ "pass": "[REDACTED]", "user_pwd": "[REDACTED]", "cvv": "[REDACTED]", "ssn.last": "[REDACTED]", "passphrase": "[REDACTED]", "passed": 3, "bypass": "x", "className": "y" }));
        assert_eq!(clean_text("pwd: abc pass=def passed=3 PASS: ok", 100), "pwd=[REDACTED] pass=[REDACTED] passed=3 PASS: ok");
        assert_eq!(clean_url("https://a.test/reset-password/0123456789abcdef?x=1").as_deref(), Some("https://a.test/reset-password/[REDACTED]?x=1"));
        assert_eq!(clean_url("https://a.test/x/zk_abc/eyJhbGciOi.eyJzdWIiOi.c2lnbmF0dXJl").as_deref(), Some("https://a.test/x/[REDACTED]/[REDACTED]"));
        assert_eq!(clean_url("https://a.test/invite/short/token/list").as_deref(), Some("https://a.test/invite/short/token/list"));
    }

    #[test]
    fn urls_lose_credentials_fragment_and_private_query_values() {
        assert_eq!(
            clean_url("https://user:pw@app.test/a?page=1&access_token=abc&x=y#frag").as_deref(),
            Some("https://app.test/a?page=1&access_token=%5BREDACTED%5D&x=y")
        );
        assert_eq!(clean_url("http://app.test/x?").as_deref(), Some("http://app.test/x"));
        assert_eq!(clean_url("http://app.test").as_deref(), Some("http://app.test/"));
        assert_eq!(clean_url("data:text/html,hi"), None);
        assert_eq!(clean_url("not a url"), None);
    }

    #[test]
    fn text_is_scrubbed() {
        assert_eq!(clean_text("\x1b[31mfailed\x1b[39m with Bearer abc.def, ok", 1024), "failed with [REDACTED], ok");
        assert_eq!(clean_text("password=hunter2 and token: 'x y' done", 1024), "password=[REDACTED] and token=[REDACTED] done");
        assert_eq!(clean_text("see https://u:p@a.test/p?secret=1#h now", 1024), "see https://a.test/p?secret=[REDACTED] now");
        assert_eq!(clean_text("abcdef", 3), "abc");
    }

    #[test]
    fn headers_hide_credentials() {
        let cleaned = clean_headers(&json!({ "Authorization": "Bearer x", "Content-Type": "application/json", "Cookie": "a=b" }));
        assert_eq!(
            cleaned,
            json!([{ "name": "Authorization", "value": "[REDACTED]" }, { "name": "Content-Type", "value": "application/json" }, { "name": "Cookie", "value": "[REDACTED]" }])
        );
    }

    #[test]
    fn bodies_keep_redacted_json_and_describe_the_rest() {
        assert_eq!(body(None, false), json!({ "state": "unavailable" }));
        assert_eq!(body(Some(""), false), json!({ "state": "empty" }));
        assert_eq!(body(Some("abc"), true), json!({ "state": "omitted", "reason": "binary" }));
        assert_eq!(body(Some("plain"), false), json!({ "state": "omitted", "reason": "opaque_payload" }));
        assert_eq!(body(Some("7"), false), json!({ "state": "omitted", "reason": "opaque_payload" }));
        assert_eq!(body(Some(&"x".repeat(32_769)), false), json!({ "state": "truncated" }));
        assert_eq!(
            body(Some(r#"{"user":"a","password":"p","nested":[{"api_key":"k","ok":"Bearer zzz"}]}"#), false),
            json!({ "state": "captured", "value": { "user": "a", "password": "[REDACTED]", "nested": [{ "api_key": "[REDACTED]", "ok": "[REDACTED]" }] } })
        );
    }

    #[test]
    fn first_lines_trims_and_limits() {
        assert_eq!(first_lines("\x1b[31mTimed out\x1b[39m\n\n  waiting \nmore\nmore", 3), "Timed out\nwaiting\nmore");
    }

    #[test]
    fn filled_values_are_removed_from_request_bodies_only_on_exact_match() {
        let mut events = vec![json!({ "details": { "request": { "body": { "state": "captured", "value": { "a": "hunter2", "b": ["hunter2", "hunter2x"], "c": 1 } } } } })];
        redact_filled(&mut events, &HashSet::from(["hunter2".to_owned()]));
        assert_eq!(events[0]["details"]["request"]["body"]["value"], json!({ "a": "[REDACTED]", "b": ["[REDACTED]", "hunter2x"], "c": 1 }));
    }
}
