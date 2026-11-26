//! Container logs: a follow stream for the dock's Logs tab, and a download
//! that copies the whole log to a file without holding it in memory.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::{AsyncBufReadExt as _, Stream, StreamExt as _, stream};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::jiff::Timestamp;
use kube::Api;
use kube::api::LogParams;
use tokio::io::AsyncWriteExt as _;

use super::ClientPool;

/// Longest line kept; the rest is cut and marked with `…`.
pub const MAX_LINE: usize = 64 * 1024;
/// Most lines sent in one event.
const CHUNK: usize = 256;

/// A pod's container whose logs to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogTarget {
    pub context: String,
    pub namespace: String,
    pub pod: String,
    /// `None` lets the API server pick (only valid for single-container pods).
    pub container: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogOpts {
    /// The previous (terminated) instance of the container; never followed.
    pub previous: bool,
    /// Start this many lines from the end; `None` for the whole log.
    pub tail_lines: Option<i64>,
    /// Only lines from this time on (whole seconds, as the API rounds it).
    pub since_time: Option<Timestamp>,
}

/// One log line, with the timestamp the API server prefixed it with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawLine {
    pub ts: Option<Timestamp>,
    pub text: String,
}

#[derive(Debug)]
pub enum LogEvent {
    Lines(Vec<RawLine>),
    /// The server closed the stream (container exited, or a non-follow
    /// read finished).
    Ended,
    Error {
        msg: String,
        /// Worth reconnecting: not a client error such as a pod or
        /// container that does not exist.
        retry: bool,
    },
}

impl LogEvent {
    fn error(e: &anyhow::Error) -> Self {
        let client_error = e.chain().any(|c| {
            matches!(c.downcast_ref::<kube::Error>(),
                Some(kube::Error::Api(s)) if (400..500).contains(&s.code) && s.code != 429)
        });
        Self::Error {
            msg: format!("{e:#}"),
            retry: !client_error,
        }
    }
}

fn params(target: &LogTarget, opts: LogOpts, follow: bool, timestamps: bool) -> LogParams {
    LogParams {
        container: target.container.clone(),
        follow,
        previous: opts.previous,
        timestamps,
        tail_lines: opts.tail_lines,
        since_time: opts.since_time,
        ..LogParams::default()
    }
}

async fn api(pool: &ClientPool, target: &LogTarget) -> Result<Api<Pod>> {
    let client = pool.client(Some(&target.context)).await?;
    Ok(Api::namespaced(client, &target.namespace))
}

/// Stream `target`'s log, following it unless `opts.previous`. Lines come in
/// chunks of whatever is ready (at most [`CHUNK`]); the stream ends with
/// [`LogEvent::Ended`] or [`LogEvent::Error`]. Must be polled on the tokio
/// runtime.
pub fn stream(
    pool: ClientPool,
    target: LogTarget,
    opts: LogOpts,
) -> impl Stream<Item = LogEvent> + Send {
    let lines = stream::once(async move {
        let api = api(&pool, &target).await?;
        let lp = params(&target, opts, !opts.previous, true);
        api.log_stream(&target.pod, &lp)
            .await
            .with_context(|| format!("reading logs of {}", target.pod))
    })
    .map(|res| match res {
        Ok(reader) => read_lines(reader).left_stream(),
        Err(e) => stream::iter([Err(e)]).right_stream(),
    })
    .flatten();
    chunked(lines)
}

/// Group a line stream into [`LogEvent`]s, ending with `Ended` or `Error`.
fn chunked(
    lines: impl Stream<Item = Result<RawLine>> + Send,
) -> impl Stream<Item = LogEvent> + Send {
    lines
        .ready_chunks(CHUNK)
        .map(|chunk| {
            let mut out = Vec::with_capacity(chunk.len());
            for res in chunk {
                match res {
                    Ok(l) => out.push(l),
                    Err(e) => {
                        let err = LogEvent::error(&e);
                        return stream::iter(vec![LogEvent::Lines(out), err]);
                    }
                }
            }
            stream::iter(vec![LogEvent::Lines(out)])
        })
        .flatten()
        .filter(|ev| futures::future::ready(!matches!(ev, LogEvent::Lines(l) if l.is_empty())))
        .chain(stream::once(async { LogEvent::Ended }))
        .scan(false, |done, ev| {
            // Nothing after an error, so no `Ended` either.
            if *done {
                return futures::future::ready(None);
            }
            *done = matches!(ev, LogEvent::Error { .. } | LogEvent::Ended);
            futures::future::ready(Some(ev))
        })
}

/// Lines of `reader`, decoded lossily, split from their timestamps.
fn read_lines(
    reader: impl futures::AsyncBufRead + Send + Unpin,
) -> impl Stream<Item = Result<RawLine>> + Send {
    stream::unfold(Some(reader), |reader| async move {
        let mut reader = reader?;
        let mut buf = Vec::new();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => None,
            Ok(_) => Some((Ok(parse_line(&buf)), Some(reader))),
            Err(e) => Some((Err(anyhow::Error::new(e).context("reading logs")), None)),
        }
    })
}

/// Split `raw` (one line, maybe ending in `\n` or `\r\n`) into the
/// API server's RFC 3339 timestamp and the text; cut over-long text.
pub fn parse_line(raw: &[u8]) -> RawLine {
    let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let s = String::from_utf8_lossy(raw);
    let (ts, text) = match s.split_once(' ') {
        Some((head, rest)) => head
            .parse::<Timestamp>()
            .map_or((None, &*s), |ts| (Some(ts), rest)),
        // A timestamped empty line.
        None => s
            .parse::<Timestamp>()
            .map_or((None, &*s), |ts| (Some(ts), "")),
    };
    RawLine {
        ts,
        text: truncate(text),
    }
}

fn truncate(text: &str) -> String {
    if text.len() <= MAX_LINE {
        return text.to_owned();
    }
    let mut end = MAX_LINE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Copy `target`'s whole log (the previous instance if `previous`) to
/// `path`, with timestamps if `timestamps`. Returns the bytes written.
///
/// # Errors
/// If the log cannot be read or the file cannot be written.
pub async fn download(
    pool: ClientPool,
    target: LogTarget,
    previous: bool,
    timestamps: bool,
    path: PathBuf,
) -> Result<u64> {
    let api = api(&pool, &target).await?;
    let opts = LogOpts {
        previous,
        ..LogOpts::default()
    };
    let lp = params(&target, opts, false, timestamps);
    let mut reader = std::pin::pin!(
        api.log_stream(&target.pod, &lp)
            .await
            .with_context(|| format!("reading logs of {}", target.pod))?
    );
    let file = tokio::fs::File::create(&path)
        .await
        .with_context(|| format!("creating {}", path.display()))?;
    let mut out = tokio::io::BufWriter::new(file);
    let mut total = 0u64;
    loop {
        let chunk = futures::AsyncBufReadExt::fill_buf(&mut reader)
            .await
            .context("reading logs")?;
        if chunk.is_empty() {
            break;
        }
        let n = chunk.len();
        out.write_all(chunk)
            .await
            .with_context(|| format!("writing {}", path.display()))?;
        futures::AsyncBufReadExt::consume_unpin(&mut reader, n);
        total += n as u64;
    }
    out.flush()
        .await
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(total)
}

/// Synthetic log of `pod` for demo mode: `rate` lines per second, forever.
/// Must be polled on the tokio runtime.
pub fn demo_stream(pod: String, rate: u32) -> impl Stream<Item = LogEvent> + Send {
    const TICK: Duration = Duration::from_millis(50);
    const LEVELS: [&str; 6] = ["INFO ", "INFO ", "INFO ", "DEBUG", "WARN ", "ERROR"];
    let per_tick = (rate / 20).max(1) as usize;
    stream::unfold(
        (0u64, 0x2545_f491_4f6c_dd1d_u64),
        move |(mut n, mut rng)| {
            let pod = pod.clone();
            async move {
                if n > 0 {
                    tokio::time::sleep(TICK).await;
                }
                let count = if n == 0 { 1000 } else { per_tick };
                let lines = (0..count)
                    .map(|_| {
                        rng ^= rng << 13;
                        rng ^= rng >> 7;
                        rng ^= rng << 17;
                        n += 1;
                        let level = LEVELS[usize::try_from(rng % 6).unwrap_or(0)];
                        let ms = rng % 900;
                        RawLine {
                            ts: Some(Timestamp::now()),
                            text: format!(
                                "{level} [{pod}] request #{n} handled in {ms}ms \
                             path=/api/v1/items/{} status={}",
                                rng % 10_000,
                                if ms > 800 { 500 } else { 200 }
                            ),
                        }
                    })
                    .collect();
                Some((LogEvent::Lines(lines), (n, rng)))
            }
        },
    )
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::future_not_send,
        clippy::too_many_lines,
        clippy::items_after_statements,
        clippy::semicolon_if_nothing_returned,
        clippy::redundant_closure_for_method_calls,
        clippy::default_trait_access,
        clippy::large_futures,
        clippy::needless_pass_by_ref_mut,
        clippy::doc_markdown
    )]
    use super::*;
    use futures::executor::block_on;

    #[test]
    fn splits_timestamp() {
        let l = parse_line(b"2026-11-16T19:40:01.123456789Z hello world\n");
        assert_eq!(l.text, "hello world");
        assert_eq!(l.ts.unwrap().to_string(), "2026-11-16T19:40:01.123456789Z");
    }

    #[test]
    fn keeps_untimestamped_text_and_crlf() {
        let l = parse_line(b"plain line\r\n");
        assert_eq!(l.ts, None);
        assert_eq!(l.text, "plain line");
        let l = parse_line(b"2026-11-16T19:40:01Z\n");
        assert!(l.ts.is_some());
        assert_eq!(l.text, "");
    }

    #[test]
    fn lossy_and_truncated() {
        let l = parse_line(b"bad \xff byte");
        assert_eq!(l.text, "bad \u{fffd} byte");
        let long = "é".repeat(MAX_LINE);
        let l = parse_line(long.as_bytes());
        assert!(l.text.ends_with('…'));
        assert!(l.text.len() <= MAX_LINE + '…'.len_utf8());
    }

    #[test]
    fn chunks_end_with_ended_or_error() {
        let ok = |s: &str| Ok(parse_line(s.as_bytes()));
        let evs: Vec<_> = block_on(chunked(stream::iter(vec![ok("a"), ok("b")])).collect());
        assert!(matches!(&evs[..], [LogEvent::Lines(l), LogEvent::Ended] if l.len() == 2));

        let lines = vec![ok("a"), Err(anyhow::anyhow!("boom")), ok("c")];
        let evs: Vec<_> = block_on(chunked(stream::iter(lines)).collect());
        assert!(
            matches!(&evs[..], [LogEvent::Lines(l), LogEvent::Error { msg, retry: true }]
                if l.len() == 1 && msg == "boom"),
            "{evs:?}"
        );

        let evs: Vec<_> = block_on(chunked(stream::iter(Vec::new())).collect());
        assert!(matches!(&evs[..], [LogEvent::Ended]));
    }

    use crate::backend::testutil;

    fn target(pod: &str) -> LogTarget {
        LogTarget {
            context: testutil::CONTEXT.into(),
            namespace: "default".into(),
            pod: pod.into(),
            container: None,
        }
    }

    #[tokio::test]
    async fn streams_and_downloads_logs_of_a_real_pod() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        testutil::run_pod(&client, "log-pod", 9, "echo first; echo second; sleep 3600").await;

        let mut events = Box::pin(stream(pool.clone(), target("log-pod"), LogOpts::default()));
        let mut seen = Vec::new();
        while seen.len() < 2 {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(30), events.next())
                .await
                .unwrap()
                .unwrap();
            match ev {
                LogEvent::Lines(l) => seen.extend(l.into_iter().map(|l| l.text)),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(seen, ["first", "second"]);

        let tail = LogOpts {
            tail_lines: Some(1),
            ..LogOpts::default()
        };
        let mut events = Box::pin(stream(pool.clone(), target("log-pod"), tail));
        let LogEvent::Lines(l) = events.next().await.unwrap() else {
            panic!()
        };
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].text, "second");

        let path = std::env::temp_dir().join(format!("orlens-log-{}.txt", std::process::id()));
        let n = download(pool.clone(), target("log-pod"), false, false, path.clone())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        assert_eq!(n, 13);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn a_missing_pod_is_a_final_error() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let mut events = Box::pin(stream(
            pool.clone(),
            target("no-such-pod"),
            LogOpts::default(),
        ));
        match events.next().await.unwrap() {
            LogEvent::Error { retry, .. } => assert!(!retry),
            other => panic!("unexpected {other:?}"),
        }
        let err = download(
            pool,
            target("no-such-pod"),
            false,
            false,
            "/nonexistent/x".into(),
        )
        .await;
        assert!(err.is_err());
    }
}
