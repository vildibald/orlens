//! Local terminals for the dock: the user's own shell in a PTY, with
//! `KUBECONFIG` pointing at a private copy of the loaded kubeconfig whose
//! current context is the one orlens shows, so `kubectl` there talks to
//! the same cluster.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result};
use futures::{Stream, StreamExt as _, stream};
use tokio::sync::mpsc;

use super::ClientPool;
use super::exec::ExecEvent;
use super::kubeconfig_store::{orlens_dir, write_atomic};

/// Most output bytes sent in one event.
const CHUNK: usize = 64 * 1024;

/// Folder of the terminals' kubeconfigs: the per-login runtime folder
/// (cleared at logout) when there is one, else `~/.orlens/terminals`.
fn kubeconfig_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("orlens"))
        .or_else(|| orlens_dir().map(|d| d.join("terminals")))
}

/// Write the kubeconfig of a new terminal on `context` (and `namespace`):
/// owner-only, removed with [`remove_kubeconfig`]. Returns its path.
///
/// # Errors
/// If the context is unknown or the file cannot be written.
pub async fn write_kubeconfig(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
) -> Result<PathBuf> {
    let kc = pool.kubeconfig_for(&context, namespace).await?;
    write_kubeconfig_file(&kc).await
}

/// Write `kc` as a terminal's kubeconfig, as [`write_kubeconfig`] does.
///
/// # Errors
/// If the file cannot be written.
pub async fn write_kubeconfig_file(kc: &kube::config::Kubeconfig) -> Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let yaml = serde_yaml_ng::to_string(kc).context("serializing the kubeconfig")?;
    let dir = kubeconfig_dir().context("no folder for the terminal's kubeconfig")?;
    let name = format!(
        "terminal-{}-{}.kubeconfig",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    tokio::task::spawn_blocking(move || {
        write_atomic(&dir, &name, yaml.as_bytes())?;
        Ok(dir.join(name))
    })
    .await
    .context("kubeconfig writer panicked")?
}

/// Delete a kubeconfig made by [`write_kubeconfig`].
pub async fn remove_kubeconfig(path: PathBuf) {
    let _ = tokio::fs::remove_file(path).await;
}

/// Run the user's shell in a PTY of `size` (columns, rows) with
/// `KUBECONFIG` set to `kubeconfig`: its output, then how it ended. Input
/// and sizes come from `input` and `resize`; closing `input`, or dropping
/// the stream, hangs the shell up.
#[cfg(unix)]
pub fn session(
    kubeconfig: PathBuf,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    resize: mpsc::UnboundedReceiver<(u16, u16)>,
    size: (u16, u16),
) -> impl Stream<Item = ExecEvent> + Send {
    session_in(None, Vec::new(), Some(kubeconfig), input, resize, size)
}

/// [`session`] running `argv` (a program and its arguments) instead of the
/// user's shell, with `env` added to its environment.
#[cfg(unix)]
pub fn command_session(
    argv: Vec<String>,
    env: Vec<(String, String)>,
    kubeconfig: PathBuf,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    resize: mpsc::UnboundedReceiver<(u16, u16)>,
    size: (u16, u16),
) -> impl Stream<Item = ExecEvent> + Send {
    session_in(Some(argv), env, Some(kubeconfig), input, resize, size)
}

/// [`command_session`] without a kubeconfig and of a fixed size, for a tool
/// that only needs a terminal (e.g. to ask for a password).
#[cfg(unix)]
pub fn tool_session(
    argv: Vec<String>,
    env: Vec<(String, String)>,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
) -> impl Stream<Item = ExecEvent> + Send {
    // Never resized: a closed channel only disables that branch.
    let (_, resize) = mpsc::unbounded_channel();
    session_in(Some(argv), env, None, input, resize, (200, 50))
}

/// [`session`] running `argv` instead of `$SHELL`, if given, with `env`
/// added; `KUBECONFIG` is set if given.
#[cfg(unix)]
fn session_in(
    argv: Option<Vec<String>>,
    env: Vec<(String, String)>,
    kubeconfig: Option<PathBuf>,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    resize: mpsc::UnboundedReceiver<(u16, u16)>,
    size: (u16, u16),
) -> impl Stream<Item = ExecEvent> + Send {
    stream::once(async move {
        match spawn(argv, env, kubeconfig.as_deref(), size) {
            Ok((pty, fd)) => {
                let s = Session {
                    pty: Some(pty),
                    fd,
                    input,
                    resize,
                    pending: Vec::new(),
                };
                stream::once(async { ExecEvent::Connected })
                    .chain(s.run())
                    .left_stream()
            }
            Err(e) => stream::iter([ExecEvent::Error(format!("{e:#}"))]).right_stream(),
        }
    })
    .flatten()
}

/// Local terminals need a Unix PTY.
#[cfg(not(unix))]
pub fn command_session(
    _argv: Vec<String>,
    _env: Vec<(String, String)>,
    kubeconfig: PathBuf,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    resize: mpsc::UnboundedReceiver<(u16, u16)>,
    size: (u16, u16),
) -> impl Stream<Item = ExecEvent> + Send {
    session(kubeconfig, input, resize, size)
}

/// Local terminals need a Unix PTY.
#[cfg(not(unix))]
pub fn session(
    _kubeconfig: PathBuf,
    _input: mpsc::UnboundedReceiver<Vec<u8>>,
    _resize: mpsc::UnboundedReceiver<(u16, u16)>,
    _size: (u16, u16),
) -> impl Stream<Item = ExecEvent> + Send {
    stream::iter([ExecEvent::Error(
        "Local terminals are not supported on this platform".to_owned(),
    )])
}

#[cfg(unix)]
use self::pty::{Session, spawn};

/// The PTY side of [`session`].
#[cfg(unix)]
mod pty {
    use std::collections::HashMap;
    use std::fs::File;
    use std::io::{ErrorKind, Read as _, Write as _};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use alacritty_terminal::event::{OnResize as _, WindowSize};
    use alacritty_terminal::tty::{self, ChildEvent, EventedPty, Options, Pty, Shell};
    use anyhow::{Context as _, Result};
    use futures::{Stream, stream};
    use tokio::io::unix::AsyncFd;
    use tokio::sync::mpsc;

    use super::{CHUNK, ExecEvent};
    use crate::backend::kubeconfig::bundled_tool_dirs;

    const fn window_size((cols, rows): (u16, u16)) -> WindowSize {
        WindowSize {
            num_cols: cols,
            num_lines: rows,
            cell_width: 0,
            cell_height: 0,
        }
    }

    /// Start `argv` (a program and its arguments), or else `$SHELL`, in a
    /// new PTY, with `extra` added to its environment (and `KUBECONFIG`
    /// if given); also returns the PTY's (non-blocking) master, registered
    /// with tokio.
    pub fn spawn(
        argv: Option<Vec<String>>,
        extra: Vec<(String, String)>,
        kubeconfig: Option<&Path>,
        size: (u16, u16),
    ) -> Result<(Pty, AsyncFd<File>)> {
        let mut env = HashMap::from([
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
            ("TERM_PROGRAM".to_owned(), "orlens".to_owned()),
        ]);
        if let Some(kc) = kubeconfig {
            env.insert("KUBECONFIG".to_owned(), kc.display().to_string());
        }
        // Bundled kubectl/kubelogin come last: the user's own tools win. A
        // `PATH` in `extra` is taken as it is.
        let bundled = bundled_tool_dirs();
        if !bundled.is_empty() && !extra.iter().any(|(k, _)| k == "PATH") {
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::env::split_paths(&inherited).chain(bundled);
            if let Ok(path) = std::env::join_paths(dirs) {
                env.insert("PATH".to_owned(), path.to_string_lossy().into_owned());
            }
        }
        env.extend(extra);
        let options = Options {
            shell: argv.and_then(|mut argv| {
                (!argv.is_empty()).then(|| {
                    let program = argv.remove(0);
                    Shell::new(program, argv)
                })
            }),
            working_directory: std::env::var_os("HOME").map(PathBuf::from),
            drain_on_exit: false,
            env,
        };
        let pty = tty::new(&options, window_size(size), 0).context("starting the shell")?;
        let master = pty.file().try_clone().context("opening the terminal")?;
        // Deprecated for fds that may be closed under it; a `File` owns
        // its fd for as long as the `AsyncFd` holds it, which is sound.
        #[allow(deprecated)]
        let fd = AsyncFd::new(master).context("watching the terminal")?;
        Ok((pty, fd))
    }

    /// A running shell and the channels feeding it.
    pub struct Session {
        /// `Some` until dropped; see [`Drop`].
        pub pty: Option<Pty>,
        pub fd: AsyncFd<File>,
        pub input: mpsc::UnboundedReceiver<Vec<u8>>,
        pub resize: mpsc::UnboundedReceiver<(u16, u16)>,
        /// Input the PTY has not taken yet.
        pub pending: Vec<u8>,
    }

    impl Drop for Session {
        /// Dropping a [`Pty`] hangs the shell up and waits for it, which may
        /// block: done off the async workers.
        fn drop(&mut self) {
            if let Some(pty) = self.pty.take() {
                std::thread::spawn(move || drop(pty));
            }
        }
    }

    impl Session {
        pub fn run(self) -> impl Stream<Item = ExecEvent> + Send {
            stream::unfold(Some(self), |s| async move {
                let mut s = s?;
                let ev = s.next().await;
                let done = matches!(ev, ExecEvent::Exited(_) | ExecEvent::Error(_));
                Some((ev, (!done).then_some(s)))
            })
        }

        /// Forward input and sizes until there is output or the shell ends.
        async fn next(&mut self) -> ExecEvent {
            loop {
                tokio::select! {
                    ready = self.fd.readable() => {
                        let mut guard = match ready {
                            Ok(g) => g,
                            Err(e) => return ExecEvent::Error(format!("reading the shell: {e}")),
                        };
                        let mut buf = vec![0; CHUNK];
                        match guard.try_io(|f| f.get_ref().read(&mut buf)) {
                            Ok(Ok(0)) => return self.exited().await,
                            Ok(Ok(n)) => {
                                buf.truncate(n);
                                return ExecEvent::Output(buf);
                            }
                            Ok(Err(e)) if e.kind() == ErrorKind::Interrupted => {}
                            // EIO: every process holding the terminal is gone.
                            Ok(Err(_)) => return self.exited().await,
                            Err(_would_block) => {}
                        }
                    }
                    ready = self.fd.writable(), if !self.pending.is_empty() => {
                        let mut guard = match ready {
                            Ok(g) => g,
                            Err(e) => return ExecEvent::Error(format!("writing to the shell: {e}")),
                        };
                        match guard.try_io(|f| f.get_ref().write(&self.pending)) {
                            Ok(Ok(n)) => {
                                self.pending.drain(..n);
                            }
                            Ok(Err(e)) if e.kind() == ErrorKind::Interrupted => {}
                            Ok(Err(e)) => return ExecEvent::Error(format!("writing to the shell: {e}")),
                            Err(_would_block) => {}
                        }
                    }
                    bytes = self.input.recv() => match bytes {
                        Some(bytes) => self.pending.extend_from_slice(&bytes),
                        // The tab was closed.
                        None => return ExecEvent::Exited(None),
                    },
                    Some(size) = self.resize.recv() => {
                        if let Some(pty) = &mut self.pty {
                            pty.on_resize(window_size(size));
                        }
                    }
                }
            }
        }

        /// The shell closed the terminal: how it ended, if it says so soon.
        async fn exited(&mut self) -> ExecEvent {
            for _ in 0..20 {
                if let Some(ChildEvent::Exited(status)) =
                    self.pty.as_mut().and_then(EventedPty::next_child_event)
                {
                    let why = status.filter(|s| !s.success()).map(|s| s.to_string());
                    return ExecEvent::Exited(why);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            ExecEvent::Exited(None)
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn shell_sees_kubeconfig() {
        let path = PathBuf::from("/orlens-test/terminal.kubeconfig");
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (_size_tx, size_rx) = mpsc::unbounded_channel();
        // A plain sh: a user's zsh hooks may rewrite the exit status.
        let events = session_in(
            Some(vec!["/bin/sh".into()]),
            Vec::new(),
            Some(path),
            in_rx,
            size_rx,
            (80, 24),
        );
        in_tx
            .send(b"echo \"kc=$KUBECONFIG\"; exit 3\n".to_vec())
            .unwrap();
        let events: Vec<ExecEvent> =
            tokio::time::timeout(std::time::Duration::from_secs(10), events.collect())
                .await
                .expect("the shell did not exit");
        let out: Vec<u8> = events
            .iter()
            .filter_map(|e| match e {
                ExecEvent::Output(b) => Some(b.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        let out = String::from_utf8_lossy(&out);
        assert!(matches!(events.first(), Some(ExecEvent::Connected)));
        assert!(out.contains("kc=/orlens-test/terminal.kubeconfig"), "{out}");
        assert!(
            matches!(events.last(), Some(ExecEvent::Exited(Some(why))) if why.contains('3')),
            "{:?}",
            events.last()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn command_runs_with_args_and_env() {
        let path = PathBuf::from("/orlens-test/command.kubeconfig");
        let (_in_tx, in_rx) = mpsc::unbounded_channel();
        let (_size_tx, size_rx) = mpsc::unbounded_channel();
        let argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo \"n=$ORLENS_NODE kc=$KUBECONFIG\"".into(),
        ];
        let env = vec![("ORLENS_NODE".into(), "node-1".into())];
        let events = command_session(argv, env, path, in_rx, size_rx, (80, 24));
        let events: Vec<ExecEvent> =
            tokio::time::timeout(std::time::Duration::from_secs(10), events.collect())
                .await
                .expect("the command did not exit");
        let out: Vec<u8> = events
            .iter()
            .filter_map(|e| match e {
                ExecEvent::Output(b) => Some(b.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        let out = String::from_utf8_lossy(&out);
        assert!(
            out.contains("n=node-1 kc=/orlens-test/command.kubeconfig"),
            "{out}"
        );
    }
}
