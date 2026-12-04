//! Running a command line of the user's (a context tab's list or fetch
//! command) with a terminal of its own, so that a program asking for a
//! password on its terminal (ssh, sudo, git) asks orlens instead of failing
//! for want of one. Its standard output is kept apart from the terminal,
//! so prompts never mix with what it prints.

use std::ffi::OsString;
use std::time::Duration;

use anyhow::{Result, bail};

/// A prompt for a secret: the unfinished last line of the terminal.
#[cfg(unix)]
const PROMPT: &str =
    r"(?i)(password|passphrase|passcode|\bpin\b|\botp\b|token|secret)[^\n]*[:?]\s*$";

/// Said before a prompt repeats when the secret typed was not accepted.
#[cfg(unix)]
const REJECTED: &str = r"(?i)denied|try again|incorrect|sorry|authentication failed|invalid|wrong";

/// Most prompts answered in one run (a tool may log in several times).
#[cfg(unix)]
const MAX_ANSWERS: usize = 20;

/// The command asked for a secret: none was given, or the one given was
/// not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompted {
    /// What it asked, e.g. `user@host's password:`.
    pub prompt: String,
    pub rejected: bool,
}

impl std::fmt::Display for Prompted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.rejected {
            write!(f, "the password was not accepted ({})", self.prompt)
        } else {
            write!(f, "it asks for a password ({})", self.prompt)
        }
    }
}

impl std::error::Error for Prompted {}

/// Run `line` with `/bin/sh -c` and `PATH` set to `path`: its standard
/// output. Prompts for a secret on its terminal are answered with `secret`.
///
/// # Errors
/// [`Prompted`] if it asks for a secret and there is none, or the one
/// given is rejected; else if it cannot start, exits unsuccessfully (with
/// its last line of output on the terminal), or runs longer than
/// `timeout`.
#[cfg(unix)]
pub async fn run(
    line: &str,
    path: OsString,
    secret: Option<&str>,
    timeout: Duration,
) -> Result<String> {
    use anyhow::Context as _;
    use futures::StreamExt as _;
    use tokio::sync::mpsc;

    use super::exec::ExecEvent;
    use super::local_shell::tool_session;

    static PROMPT_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(PROMPT).expect("valid prompt pattern"));
    static REJECTED_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(REJECTED).expect("valid pattern"));

    let out = OutFile::new()?;
    let argv = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        format!("{{ {line}\n}} >\"$ORLENS_CMD_OUT\""),
    ];
    let env = vec![
        ("PATH".to_owned(), path.to_string_lossy().into_owned()),
        ("ORLENS_CMD_OUT".to_owned(), out.0.display().to_string()),
    ];
    let (input, rx) = mpsc::unbounded_channel();
    let events = tool_session(argv, env, rx);
    // What the terminal showed, and from where a new prompt is looked for.
    let mut tty = String::new();
    let (mut from, mut answers) = (0, 0);
    // The last prompt answered.
    let mut asked = String::new();
    let work = async {
        let mut events = std::pin::pin!(events);
        while let Some(ev) = events.next().await {
            match ev {
                ExecEvent::Connected => {}
                ExecEvent::Output(bytes) => {
                    tty.push_str(&String::from_utf8_lossy(&bytes).replace('\r', ""));
                    let since = &tty[from..];
                    let last = since.rsplit('\n').next().unwrap_or_default();
                    if last.trim().is_empty() || !PROMPT_RE.is_match(last) {
                        continue;
                    }
                    let prompt = last.trim().to_owned();
                    let Some(secret) = secret else {
                        return Err(Prompted {
                            prompt,
                            rejected: false,
                        }
                        .into());
                    };
                    if (answers > 0 && REJECTED_RE.is_match(since)) || answers >= MAX_ANSWERS {
                        return Err(Prompted {
                            prompt,
                            rejected: true,
                        }
                        .into());
                    }
                    let _ = input.send(format!("{secret}\n").into_bytes());
                    answers += 1;
                    from = tty.len();
                    asked = prompt;
                }
                ExecEvent::Exited(None) => return Ok(()),
                // It gave up on the password instead of asking again.
                ExecEvent::Exited(Some(_)) if answers > 0 && REJECTED_RE.is_match(&tty[from..]) => {
                    return Err(Prompted {
                        prompt: asked,
                        rejected: true,
                    }
                    .into());
                }
                ExecEvent::Exited(Some(why)) => {
                    let mut text = tty.clone();
                    if let Some(s) = secret.filter(|s| !s.is_empty()) {
                        text = text.replace(s, "***");
                    }
                    match text.lines().map(str::trim).rfind(|l| !l.is_empty()) {
                        Some(last) => bail!("{why}: {last}"),
                        None => bail!("{why}"),
                    }
                }
                ExecEvent::Error(e) => bail!("{e}"),
            }
        }
        Ok(())
    };
    let Ok(res) = tokio::time::timeout(timeout, work).await else {
        bail!("timed out after {}s", timeout.as_secs());
    };
    res?;
    let bytes = tokio::fs::read(&out.0)
        .await
        .context("reading the command's output")?;
    String::from_utf8(bytes).context("the command printed invalid UTF-8")
}

/// An owner-only temporary file for a command's standard output, removed
/// when dropped.
#[cfg(unix)]
struct OutFile(std::path::PathBuf);

#[cfg(unix)]
impl OutFile {
    fn new() -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt as _;
        use std::sync::atomic::{AtomicU64, Ordering};

        use anyhow::Context as _;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "orlens-cmd-{}-{}.out",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        Ok(Self(path))
    }
}

#[cfg(unix)]
impl Drop for OutFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Without a Unix terminal, the command runs with pipes: a prompt for a
/// secret then fails like any error.
///
/// # Errors
/// If it cannot start, exits unsuccessfully (with its last line of
/// standard error), or runs longer than `timeout`.
#[cfg(not(unix))]
pub async fn run(
    line: &str,
    path: OsString,
    _secret: Option<&str>,
    timeout: Duration,
) -> Result<String> {
    use std::process::Stdio;

    use anyhow::Context as _;
    use tokio::io::AsyncReadExt as _;

    let mut child = tokio::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(line)
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting /bin/sh")?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let work = async {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let read_out = async {
            if let Some(s) = out.as_mut() {
                let _ = s.read_to_end(&mut o).await;
            }
        };
        let read_err = async {
            if let Some(s) = err.as_mut() {
                let _ = s.read_to_end(&mut e).await;
            }
        };
        tokio::join!(read_out, read_err);
        let status = child.wait().await;
        (status, o, e)
    };
    let Ok((status, out, err)) = tokio::time::timeout(timeout, work).await else {
        bail!("timed out after {}s", timeout.as_secs());
    };
    let status = status.context("waiting for the command")?;
    if !status.success() {
        let err = String::from_utf8_lossy(&err);
        let why = err.lines().map(str::trim).rfind(|l| !l.is_empty());
        match why {
            Some(why) => bail!("{status}: {why}"),
            None => bail!("{status}"),
        }
    }
    String::from_utf8(out).context("the command printed invalid UTF-8")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn path() -> OsString {
        std::env::var_os("PATH").unwrap_or_default()
    }

    /// Asks for a password on its terminal (without echo, as ssh does)
    /// until it gets `s3cret`, then prints `ok`.
    const ASKS: &str = "while :; do printf 'user@host password: ' >/dev/tty; stty -echo </dev/tty; \
        read p </dev/tty; stty echo </dev/tty; echo >/dev/tty; \
        [ \"$p\" = s3cret ] && break; echo 'Permission denied, please try again.' >/dev/tty; done; \
        echo ok";

    async fn run_(line: &str, secret: Option<&str>) -> Result<String> {
        run(line, path(), secret, Duration::from_secs(20)).await
    }

    fn prompted(e: &anyhow::Error) -> Option<Prompted> {
        e.downcast_ref::<Prompted>().cloned()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn output_is_apart_from_the_terminal() {
        let out = run_("echo out; echo noise >/dev/tty; echo err >&2", None)
            .await
            .unwrap();
        assert_eq!(out, "out\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failures_say_why_without_the_secret() {
        let e = run_("echo 'bad s3cret' >&2; exit 3", Some("s3cret"))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains('3') && e.contains("bad ***"), "{e}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn password_prompts_are_asked_answered_and_rejected() {
        let e = run_(ASKS, None).await.unwrap_err();
        assert_eq!(
            prompted(&e),
            Some(Prompted {
                prompt: "user@host password:".into(),
                rejected: false
            })
        );
        assert_eq!(run_(ASKS, Some("s3cret")).await.unwrap(), "ok\n");
        let e = run_(ASKS, Some("wrong")).await.unwrap_err();
        assert!(prompted(&e).is_some_and(|p| p.rejected), "{e:#}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn it_times_out() {
        let e = run("sleep 5", path(), None, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("timed out"), "{e}");
    }
}
