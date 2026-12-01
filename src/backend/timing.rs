//! Load timings printed to stderr with `ORLENS_TIMING=1`, to see where the time
//! to the first rows of a view goes: the probe, the first list page, or the whole list.

use std::fmt::Display;
use std::sync::OnceLock;
use std::time::Instant;

/// Whether `ORLENS_TIMING` is set.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ORLENS_TIMING").is_some_and(|v| v != "0"))
}

/// Print `what` and the time since `since`, if enabled.
pub fn log(what: impl Display, since: Instant) {
    if enabled() {
        eprintln!("[timing] {what}: {:.0?}", since.elapsed());
    }
}
