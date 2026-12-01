//! Process-wide numbers for the status bar: active Kubernetes watches and
//! the app's resident memory.

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::{Stream, StreamExt as _};

/// Watch streams alive right now.
static ACTIVE_WATCHES: AtomicUsize = AtomicUsize::new(0);

/// Number of Kubernetes watches currently running.
pub fn active_watches() -> usize {
    ACTIVE_WATCHES.load(Ordering::Relaxed)
}

/// Counts one live item in `counter` until dropped.
struct Guard(&'static AtomicUsize);

impl Guard {
    fn new(counter: &'static AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `stream`, counted in `counter` for as long as it exists.
fn counted_in<S: Stream + Send>(
    counter: &'static AtomicUsize,
    stream: S,
) -> impl Stream<Item = S::Item> + Send {
    let guard = Guard::new(counter);
    stream.map(move |item| {
        let _ = &guard;
        item
    })
}

/// `stream`, counted as an active watch for as long as it exists; dropping
/// the stream stops the watch and the count goes down.
pub fn counted_watch<S: Stream + Send>(stream: S) -> impl Stream<Item = S::Item> + Send {
    counted_in(&ACTIVE_WATCHES, stream)
}

/// Bytes per page in `/proc/self/statm`; 4 KiB on the platforms orlens runs on.
#[cfg(any(not(target_os = "macos"), test))]
const PAGE_SIZE: u64 = 4096;

/// Resident memory of this process in bytes; `None` where it can't be read.
pub fn resident_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // No `/proc` on macOS and `unsafe` is forbidden, so ask `ps`.
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        parse_ps_rss(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| parse_statm(&s))
    }
}

/// Resident bytes from `ps -o rss=` output (KiB).
#[cfg(any(target_os = "macos", test))]
fn parse_ps_rss(s: &str) -> Option<u64> {
    s.trim().parse::<u64>().ok()?.checked_mul(1024)
}

/// Resident bytes from the contents of `/proc/self/statm`
/// (`size resident shared text lib data dt`, in pages).
#[cfg(any(not(target_os = "macos"), test))]
fn parse_statm(s: &str) -> Option<u64> {
    let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
    pages.checked_mul(PAGE_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    #[test]
    fn counts_while_stream_lives() {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let a = counted_in(&COUNTER, stream::iter([1, 2]));
        let b = counted_in(&COUNTER, stream::empty::<u8>());
        assert_eq!(COUNTER.load(Ordering::Relaxed), 2);
        let items: Vec<_> = futures::executor::block_on(a.collect());
        assert_eq!(items, [1, 2]);
        assert_eq!(COUNTER.load(Ordering::Relaxed), 1);
        drop(b);
        assert_eq!(COUNTER.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn parses_ps_rss() {
        assert_eq!(parse_ps_rss("  2048\n"), Some(2048 * 1024));
        assert_eq!(parse_ps_rss(""), None);
    }

    #[test]
    fn parses_statm() {
        assert_eq!(parse_statm("12345 678 90 1 0 2 0\n"), Some(678 * 4096));
        assert_eq!(parse_statm(""), None);
        assert_eq!(parse_statm("1 x"), None);
    }
}
