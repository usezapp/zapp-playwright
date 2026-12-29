//! The stored sign-in (`zapp-playwright login`) and the upload config. Reads and writes the same file as
//! `src/auth.js` with the same lock-file protocol, so the Node CLI and this binary can run at once.
//! Login itself stays in the Node CLI.

use std::{
    fs::{self, OpenOptions},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use url::Url;

pub const LOGIN_HINT: &str = "Run `npx @usezapp/playwright login` first";
const REFRESH_MARGIN_MS: i64 = 60_000;
const STALE_LOCK: Duration = Duration::from_secs(30);
const LOCK_WAIT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Config {
    pub url: Option<String>,
    pub token: Option<String>,
    pub workspace: Option<String>,
}

impl Config {
    /// The complete config, or the "not signed in" error.
    pub fn require(self) -> Result<(String, String, String), String> {
        match (self.url, self.token, self.workspace) {
            (Some(url), Some(token), Some(workspace)) => Ok((url, token, workspace)),
            _ => Err(format!("Not signed in to Zapp. {LOGIN_HINT} (or set ZAPP_URL, ZAPP_TOKEN and ZAPP_WORKSPACE).")),
        }
    }
}

pub fn credentials_path() -> PathBuf {
    let dir = match std::env::var_os("ZAPP_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default()).join(".config").join("zapp"),
    };
    dir.join("credentials.json")
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as i64)
}

pub fn load() -> Value {
    fs::read_to_string(credentials_path()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_else(|| json!({}))
}

pub fn save(data: &Value) -> Result<(), String> {
    let path = credentials_path();
    let dir = path.parent().ok_or("credentials path has no folder")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    set_mode(dir, 0o700);
    let temp = path.with_file_name(format!("credentials.json.{}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(&temp)?, serde_json::to_string_pretty(data).unwrap_or_default().as_bytes())?;
        set_mode(&temp, 0o600);
        fs::rename(&temp, &path)
    };
    write().map_err(|e| format!("could not save {}: {e}", path.display()))
}

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    let _ = fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_path: &std::path::Path, _mode: u32) {}

/// An exclusive-create lock file next to the credentials, taken over once it is older than 30 s.
struct Lock(PathBuf);

impl Lock {
    async fn take() -> Result<Lock, String> {
        let path = credentials_path().with_file_name("credentials.json.lock");
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let deadline = std::time::Instant::now() + LOCK_WAIT;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Lock(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let age = fs::metadata(&path).and_then(|meta| meta.modified()).ok().and_then(|time| time.elapsed().ok());
                    if age.is_some_and(|age| age > STALE_LOCK) {
                        let _ = fs::remove_file(&path);
                    } else if std::time::Instant::now() > deadline {
                        return Err(format!("could not lock {}; remove it if no other zapp-playwright is running", path.display()));
                    } else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn valid(credentials: &Value) -> bool {
    credentials["access_token"].as_str().is_some_and(|token| !token.is_empty())
        && credentials["expires_at"].as_f64().is_some_and(|at| at as i64 - REFRESH_MARGIN_MS > now_ms())
}

async fn refresh_request(credentials: &Value) -> Result<Value, String> {
    let endpoint = credentials["token_endpoint"].as_str().unwrap_or_default();
    let origin = credentials["origin"].as_str().unwrap_or_default();
    let (Some(refresh), Some(client)) = (credentials["refresh_token"].as_str(), credentials["clients"][origin].as_str()) else {
        return Err("no refresh token".to_owned());
    };
    let response = reqwest::Client::new()
        .post(endpoint)
        .header("Accept", "application/json")
        .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", client)])
        .send()
        .await
        .map_err(|e| format!("token request: {e}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let message = data["error_description"].as_str().or(data["error"].as_str()).or(data["message"].as_str()).map_or(format!("HTTP {}", status.as_u16()), str::to_owned);
        return Err(format!("token request: {message}"));
    }
    Ok(data)
}

/// The stored credentials with a valid access token, refreshed (and saved) when it is about to expire.
/// `Ok(None)` when nobody has signed in.
pub async fn fresh() -> Result<Option<Value>, String> {
    let credentials = load();
    if credentials["access_token"].as_str().is_none_or(str::is_empty) {
        return Ok(None);
    }
    if valid(&credentials) {
        return Ok(Some(credentials));
    }
    let _lock = Lock::take().await?;
    // Another process may have refreshed while we waited for the lock.
    let current = load();
    if current["access_token"].as_str().is_none_or(str::is_empty) {
        return Ok(None);
    }
    if valid(&current) {
        return Ok(Some(current));
    }
    let expired = |why: &str| format!("Your Zapp session expired{why}. {LOGIN_HINT} again.");
    if current["refresh_token"].as_str().is_none() || current["token_endpoint"].as_str().is_none() || current["clients"][current["origin"].as_str().unwrap_or_default()].as_str().is_none() {
        return Err(expired(""));
    }
    match refresh_request(&current).await {
        Ok(tokens) => {
            let mut renewed = current.clone();
            renewed["access_token"] = tokens["access_token"].clone();
            if let Some(refresh) = tokens["refresh_token"].as_str() {
                renewed["refresh_token"] = json!(refresh);
            }
            let seconds = tokens["expires_in"].as_f64().filter(|seconds| *seconds > 0.0).unwrap_or(3600.0);
            renewed["expires_at"] = json!(now_ms() + (seconds * 1000.0) as i64);
            save(&renewed)?;
            Ok(Some(renewed))
        }
        Err(error) => {
            // A rotated refresh token is rejected when someone else used it first; look once more.
            let again = load();
            if valid(&again) { Ok(Some(again)) } else { Err(expired(&format!(" ({error})"))) }
        }
    }
}

fn origin_of(url: &str) -> Option<String> {
    Url::parse(url).ok().map(|url| url.origin().ascii_serialization())
}

/// What uploads use. `ZAPP_URL`, `ZAPP_TOKEN` and `ZAPP_WORKSPACE` override the stored sign-in; with a token from
/// them the stored sign-in is not used at all. The stored token is never used for a different origin.
pub async fn resolve_config(env: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
    let (url, workspace, token) = (env("ZAPP_URL"), env("ZAPP_WORKSPACE"), env("ZAPP_TOKEN"));
    if token.is_some() {
        return Ok(Config { url, token, workspace });
    }
    let Some(credentials) = fresh().await? else { return Ok(Config { url, workspace, token: None }) };
    let origin = credentials["origin"].as_str().unwrap_or_default().to_owned();
    if url.as_deref().is_some_and(|url| origin_of(url) != origin_of(&origin)) {
        return Ok(Config { url, workspace, token: None });
    }
    Ok(Config {
        url: Some(origin),
        token: credentials["access_token"].as_str().map(str::to_owned),
        workspace: workspace.or_else(|| credentials["workspace"]["id"].as_str().map(str::to_owned)),
    })
}

#[cfg(test)]
pub mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Tests share the process environment and the config folder, so they run one at a time.
    pub static SERIAL: Mutex<()> = Mutex::new(());

    pub fn temp_config_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zapp-browser-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // SAFETY: tests holding SERIAL are the only code touching the environment.
        unsafe { std::env::set_var("ZAPP_CONFIG_DIR", &dir) };
        dir
    }

    fn stored(origin: &str, expires_at: i64) -> Value {
        json!({ "origin": origin, "access_token": "zk_stored", "refresh_token": "refresh-1", "expires_at": expires_at,
                "token_endpoint": format!("{origin}/oauth/token"), "workspace": { "id": "w1", "name": "A" }, "clients": { origin: "client-1" } })
    }

    #[tokio::test]
    async fn credentials_are_private_and_environment_overrides_them() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_config_dir("env");
        save(&stored("https://z.test", now_ms() + 3_600_000)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(credentials_path()).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let none = |_: &str| None;
        let config = resolve_config(none).await.unwrap();
        assert_eq!(config, Config { url: Some("https://z.test".into()), token: Some("zk_stored".into()), workspace: Some("w1".into()) });
        let with = |key: &str| match key { "ZAPP_WORKSPACE" => Some("w9".to_owned()), _ => None };
        assert_eq!(resolve_config(with).await.unwrap().workspace.as_deref(), Some("w9"));
        let from_env = |key: &str| match key { "ZAPP_URL" => Some("https://other.test".to_owned()), "ZAPP_TOKEN" => Some("zk_env".to_owned()), "ZAPP_WORKSPACE" => Some("w2".to_owned()), _ => None };
        assert_eq!(resolve_config(from_env).await.unwrap(), Config { url: Some("https://other.test".into()), token: Some("zk_env".into()), workspace: Some("w2".into()) });
        let other_origin = |key: &str| (key == "ZAPP_URL").then(|| "https://other.test".to_owned());
        assert_eq!(resolve_config(other_origin).await.unwrap().token, None, "the stored token never goes to another server");
        save(&stored("https://z.test/app", now_ms() + 3_600_000)).unwrap();
        let same_server = |key: &str| (key == "ZAPP_URL").then(|| "https://z.test/app".to_owned());
        let config = resolve_config(same_server).await.unwrap();
        assert_eq!((config.url.as_deref(), config.token.as_deref()), (Some("https://z.test/app"), Some("zk_stored")));
        assert!(Config::default().require().unwrap_err().contains("Run `npx @usezapp/playwright login` first"));
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_expired_token_is_refreshed_once_under_the_lock_and_saved() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_config_dir("refresh");
        // A fake token endpoint that counts requests.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let request = crate::fake::read_request(&stream);
                assert!(request.body.contains("grant_type=refresh_token") && request.body.contains("client_id=client-1"), "{}", request.body);
                assert!(!request.body.contains("&&") && !request.body.contains("=&"), "no empty params: {}", request.body);
                crate::fake::respond(stream, 200, r#"{"access_token":"zk_new","refresh_token":"refresh-2","expires_in":3600}"#);
            }
        });
        save(&stored(&origin, now_ms() - 1000)).unwrap();
        let (a, b) = tokio::join!(fresh(), fresh());
        assert_eq!(a.unwrap().unwrap()["access_token"], "zk_new");
        assert_eq!(b.unwrap().unwrap()["access_token"], "zk_new");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "two refreshes at once make one request");
        let saved = load();
        assert_eq!((saved["refresh_token"].as_str(), saved["clients"][&origin].as_str()), (Some("refresh-2"), Some("client-1")));
        assert!(!credentials_path().with_file_name("credentials.json.lock").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_stale_lock_is_taken_over_and_a_missing_sign_in_is_none() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_config_dir("lock");
        assert_eq!(fresh().await.unwrap(), None);
        fs::create_dir_all(&dir).unwrap();
        let lock = dir.join("credentials.json.lock");
        fs::write(&lock, "").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        fs::File::options().write(true).open(&lock).unwrap().set_modified(old).unwrap();
        drop(Lock::take().await.unwrap());
        assert!(!lock.exists(), "the lock is released on drop");
        let _ = fs::remove_dir_all(dir);
    }
}
