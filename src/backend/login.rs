//! Interactive exec-plugin logins (e.g. kubelogin's browser flow).
//!
//! kube runs exec plugins synchronously, with stderr inherited, so a GUI
//! app can neither show a "waiting for login" state nor the URL a plugin
//! prints. [`prelogin`] runs the plugin first, on its own: it reports when
//! the plugin is taking a while (and any URL it prints) and finishes once
//! the plugin returns credentials. Plugins cache what they obtained
//! (kubelogin, gke-gcloud-auth-plugin, aws), so kube's own run right after
//! is quick, and kube keeps refreshing the token from then on.
//!
//! The plugin's stdout holds the token: it is checked for credentials and
//! dropped, never logged or kept.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result};
use kube::config::{ExecConfig, ExecInteractiveMode};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::Command;

/// Longest a login may take before it is given up.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// A plugin still running after this is shown as waiting for login.
const GRACE: Duration = Duration::from_millis(1500);

/// stderr lines kept to explain a failure.
const TAIL: usize = 5;

/// Why a login did not produce credentials.
#[derive(Debug)]
pub enum LoginError {
    TimedOut(Duration),
    Failed {
        plugin: String,
        detail: String,
    },
    NoCredentials(String),
    /// The user cancelled the login, or it timed out or was cancelled before
    /// and no retry was asked for since.
    Cancelled,
}

impl std::fmt::Display for LoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut(d) => write!(
                f,
                "login not completed within {} — press Retry to log in again",
                human(*d)
            ),
            Self::Failed { plugin, detail } => write!(f, "auth plugin `{plugin}` failed: {detail}"),
            Self::NoCredentials(plugin) => {
                write!(f, "auth plugin `{plugin}` returned no credentials")
            }
            Self::Cancelled => f.write_str("login cancelled — press Retry to log in again"),
        }
    }
}

impl std::error::Error for LoginError {}

fn human(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 && s.is_multiple_of(60) {
        format!("{} min", s / 60)
    } else {
        format!("{}s", d.as_secs_f32())
    }
}

/// File name of the plugin command, for messages.
pub fn plugin_name(cmd: &str) -> String {
    Path::new(cmd)
        .file_name()
        .map_or_else(|| cmd.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Run `exec` until it returns credentials, calling `waiting` once it takes
/// longer than [`GRACE`] (with `None`) and when it prints a URL (with the
/// URL). Gives up after `timeout`. Dropping the future kills the plugin.
///
/// # Errors
/// If the plugin cannot start (the `io::Error` stays in the chain), exits
/// non-zero, returns no credentials, or times out.
pub async fn prelogin(
    exec: &ExecConfig,
    timeout: Duration,
    mut waiting: impl FnMut(Option<&str>) + Send,
) -> Result<()> {
    // kube reports a missing command itself.
    let Some(cmd) = exec.command.as_deref() else {
        return Ok(());
    };
    let plugin = plugin_name(cmd);
    let mut child = command(exec, cmd)
        .spawn()
        .with_context(|| format!("starting auth plugin `{plugin}`"))?;
    // Read stdout concurrently so a chatty plugin cannot fill the pipe and stall.
    let mut stdout = child.stdout.take().context("plugin stdout")?;
    let out = tokio::spawn(async move {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).await.map(|_| buf)
    });
    let mut lines = BufReader::new(child.stderr.take().context("plugin stderr")?).lines();
    let mut tail = VecDeque::with_capacity(TAIL);
    let (mut shown, mut url_seen, mut stderr_open) = (false, false, true);
    let grace = tokio::time::sleep(GRACE);
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(grace, deadline);
    let status = loop {
        tokio::select! {
            line = lines.next_line(), if stderr_open => match line {
                Ok(Some(line)) => {
                    if !url_seen && let Some(url) = find_url(&line) {
                        url_seen = true;
                        shown = true;
                        waiting(Some(url));
                    }
                    push_tail(&mut tail, line);
                }
                _ => stderr_open = false,
            },
            () = &mut grace, if !shown => {
                shown = true;
                waiting(None);
            }
            status = child.wait() => break status.context("waiting for auth plugin")?,
            // Dropping `child` kills the plugin.
            () = &mut deadline => return Err(LoginError::TimedOut(timeout).into()),
        }
    };
    // The plugin exited: whatever it wrote is buffered or arriving now.
    while stderr_open {
        match tokio::time::timeout(Duration::from_millis(200), lines.next_line()).await {
            Ok(Ok(Some(line))) => push_tail(&mut tail, line),
            _ => stderr_open = false,
        }
    }
    let stdout = out.await.context("plugin reader panicked")??;
    if !status.success() {
        let detail = tail
            .iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map_or_else(|| status.to_string(), |l| l.trim().to_owned());
        return Err(LoginError::Failed { plugin, detail }.into());
    }
    if !has_credentials(&stdout) {
        return Err(LoginError::NoCredentials(plugin).into());
    }
    Ok(())
}

/// The plugin command as kube would run it, but with stdin closed and
/// stdout/stderr captured.
fn command(exec: &ExecConfig, cmd: &str) -> Command {
    let interactive = exec.interactive_mode != Some(ExecInteractiveMode::Never);
    let mut c = Command::new(cmd);
    c.args(exec.args.iter().flatten());
    for env in exec.env.iter().flatten() {
        if let (Some(name), Some(value)) = (env.get("name"), env.get("value")) {
            c.env(name, value);
        }
    }
    let mut spec = json!({ "interactive": interactive });
    if exec.provide_cluster_info
        && let Some(cluster) = exec
            .cluster
            .as_ref()
            .and_then(|c| serde_json::to_value(c).ok())
    {
        spec["cluster"] = cluster;
    }
    let info = json!({
        "apiVersion": exec.api_version,
        "kind": "ExecCredential",
        "spec": spec,
    });
    c.env("KUBERNETES_EXEC_INFO", info.to_string());
    for name in exec.drop_env.iter().flatten() {
        c.env_remove(name);
    }
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

fn push_tail(tail: &mut VecDeque<String>, line: String) {
    if tail.len() == TAIL {
        tail.pop_front();
    }
    tail.push_back(line);
}

/// First `http(s)://` URL in `line`.
fn find_url(line: &str) -> Option<&str> {
    let start = line.find("https://").or_else(|| line.find("http://"))?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
        .unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches(['.', ',', ')']))
}

/// Whether `stdout` is an `ExecCredential` carrying a token or client cert.
fn has_credentials(stdout: &[u8]) -> bool {
    serde_json::from_slice::<Value>(stdout).is_ok_and(|v| {
        let status = &v["status"];
        status["token"].is_string() || status["clientCertificateData"].is_string()
    })
}

#[cfg(all(test, unix))]
pub mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    pub fn script(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("orlens-login-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("plugin");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    pub fn exec(cmd: &Path) -> ExecConfig {
        ExecConfig {
            api_version: Some("client.authentication.k8s.io/v1beta1".into()),
            command: Some(cmd.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }

    pub const CRED: &str = r#"echo '{"apiVersion":"client.authentication.k8s.io/v1beta1","kind":"ExecCredential","status":{"token":"secret"}}'"#;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn reports_url_then_succeeds() {
        let p = script(
            "url",
            &format!(
                "echo 'Please visit the following URL in your browser: http://127.0.0.1:8000/auth?x=1' >&2\nsleep 0.2\n{CRED}"
            ),
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        rt().block_on(prelogin(&exec(&p), LOGIN_TIMEOUT, move |u| {
            s.lock().unwrap().push(u.map(str::to_owned));
        }))
        .unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            [Some("http://127.0.0.1:8000/auth?x=1".to_owned())]
        );
    }

    #[test]
    fn fast_plugin_never_reports_waiting() {
        let p = script("fast", CRED);
        let mut calls = 0;
        rt().block_on(prelogin(&exec(&p), LOGIN_TIMEOUT, |_| calls += 1))
            .unwrap();
        assert_eq!(calls, 0);
    }

    #[test]
    fn failure_shows_last_stderr_line_not_stdout() {
        let p = script(
            "fail",
            "echo 'leaked-token' \necho 'first' >&2\necho 'error: refresh token expired' >&2\nexit 1",
        );
        let err = rt()
            .block_on(prelogin(&exec(&p), LOGIN_TIMEOUT, |_| {}))
            .unwrap_err();
        let msg = format!("{err:#}");
        assert_eq!(
            msg,
            "auth plugin `plugin` failed: error: refresh token expired"
        );
    }

    #[test]
    fn empty_output_is_no_credentials() {
        let p = script("empty", "echo '{}'");
        let err = rt()
            .block_on(prelogin(&exec(&p), LOGIN_TIMEOUT, |_| {}))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "auth plugin `plugin` returned no credentials"
        );
    }

    #[test]
    fn times_out_and_kills_plugin() {
        let dir = std::env::temp_dir().join(format!("orlens-login-kill-{}", std::process::id()));
        let marker = dir.join("survived");
        let p = script("slow", &format!("sleep 1\ntouch {}", marker.display()));
        let err = rt()
            .block_on(prelogin(&exec(&p), Duration::from_millis(100), |_| {}))
            .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("login not completed within 0.1s"),
            "{err}"
        );
        std::thread::sleep(Duration::from_millis(1300));
        assert!(!marker.exists(), "plugin kept running after the timeout");
    }

    #[test]
    fn missing_plugin_keeps_io_error() {
        let e = exec(Path::new("/nonexistent/orlens-no-plugin"));
        let err = rt()
            .block_on(prelogin(&e, LOGIN_TIMEOUT, |_| {}))
            .unwrap_err();
        assert!(err.chain().any(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
        }));
    }

    #[test]
    fn url_extraction() {
        assert_eq!(
            find_url("Open https://idp.example/auth?a=b. now"),
            Some("https://idp.example/auth?a=b")
        );
        assert_eq!(
            find_url("(see http://localhost:8000)"),
            Some("http://localhost:8000")
        );
        assert_eq!(find_url("no url"), None);
    }
}
