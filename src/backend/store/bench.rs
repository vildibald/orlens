//! RSS measurement for the row store. Run alone, so other tests don't skew it:
//! `ORLENS_BENCH_PODS=10000 cargo test --release -- --ignored --nocapture rss`
//! One size per process: freed memory is reused by later allocations.

use std::hint::black_box;

use super::intern::Interner;
use super::rows::test_support::fat_pod;
use super::rows::{PodRow, Row};
use super::table::{RowEvent, RowStore};

const NAMESPACES: usize = 50;
const NODES: usize = 200;

/// Resident set size of this process in KiB (Linux only).
fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        })
        .unwrap_or(0)
}

fn mib(kib: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let m = kib as f64 / 1024.0;
    format!("{m:.1} MiB")
}

#[test]
#[ignore = "measurement; run explicitly"]
fn rss() {
    let n = std::env::var("ORLENS_BENCH_PODS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    {
        // Compact rows: each pod is converted and dropped immediately, as the watcher does.
        let before = rss_kib();
        let mut strings = Interner::default();
        let mut store = RowStore::<PodRow>::default();
        let rows: Vec<PodRow> = (0..n)
            .filter_map(|i| PodRow::from_object(fat_pod(i, NAMESPACES, NODES), &mut strings))
            .collect();
        store.apply([RowEvent::Reset(rows)]);
        let rows_kib = rss_kib().saturating_sub(before);
        assert_eq!(store.rows().len(), n);

        // Baseline: keeping full objects, as a full-object cache would.
        let before = rss_kib();
        let pods: Vec<_> = (0..n).map(|i| fat_pod(i, NAMESPACES, NODES)).collect();
        let full_kib = rss_kib().saturating_sub(before);
        black_box(&pods);
        drop(pods);
        black_box(&store);
        drop(store);

        println!(
            "{n:>6} pods: rows {:>9} | full objects {:>9} | size_of::<PodRow>() = {} B",
            mib(rows_kib),
            mib(full_kib),
            size_of::<PodRow>()
        );
    }
}
