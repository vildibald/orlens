//! Synthetic pod stream for stress-testing the table without a cluster:
//! `ORLENS_DEMO_PODS=10000 ORLENS_FPS=1 cargo run --release`.
//!
//! After the initial `Reset`, it emits about 1000 events per second: status,
//! readiness and restart churn on random pods, plus a few creates and deletes.

use std::sync::Arc;
use std::time::Duration;

use futures::{Stream, StreamExt as _, stream};

use super::intern::Interner;
use super::rows::{PodRow, Uid};
use super::table::RowEvent;
use crate::backend::metrics::{MetricsEvent, Usage};

/// Burst spacing, and events per burst.
const TICK: Duration = Duration::from_millis(10);
const BURST: usize = 10;
const STATUSES: [&str; 8] = [
    "Running",
    "Running",
    "Running",
    "Running",
    "Pending",
    "ContainerCreating",
    "CrashLoopBackOff",
    "Completed",
];
/// Synthetic namespaces are `ns-0` .. `ns-{NAMESPACES - 1}`.
const NAMESPACES: usize = 50;
/// Fixed "now" the synthetic creation times count back from.
const EPOCH: i64 = 1_790_000_000;
/// Spacing of synthetic metrics samples; shorter than the real poll, so
/// charts fill quickly.
const METRICS_TICK: Duration = Duration::from_secs(2);

/// Number of synthetic pods requested via `ORLENS_DEMO_PODS`, if any.
pub fn demo_pods() -> Option<usize> {
    std::env::var("ORLENS_DEMO_PODS")
        .ok()?
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

/// Names of the synthetic namespaces.
pub fn demo_namespaces() -> Vec<String> {
    (0..NAMESPACES).map(|i| format!("ns-{i}")).collect()
}

/// xorshift64: deterministic and good enough to pick pods.
const fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Random index below `n` (`n > 0`).
fn pick(state: &mut u64, n: usize) -> usize {
    usize::try_from(next(state) % u64::try_from(n).unwrap_or(u64::MAX)).unwrap_or(0)
}

fn pod_name(i: usize) -> String {
    format!("app-{}-{i:06}-7d9f8c6b5", i % 97)
}

fn pod_namespace(i: usize) -> String {
    format!("ns-{}", i % NAMESPACES)
}

fn pod(i: usize, rev: u64, strings: &mut Interner) -> PodRow {
    let status = STATUSES[(i + usize::try_from(rev % 8).unwrap_or(0)) % STATUSES.len()];
    let containers = 1 + u16::try_from(i % 3).unwrap_or(0);
    let ready = if status == "Running" { containers } else { 0 };
    let age = i64::try_from((i * 7919) % (60 * 86_400)).unwrap_or(0);
    PodRow {
        uid: Uid::Uuid(u128::try_from(i).unwrap_or(0)),
        name: pod_name(i).into(),
        namespace: strings.intern(&pod_namespace(i)),
        node: Some(strings.intern(&format!("node-{}", i % 200))),
        status: strings.intern(status),
        ready,
        containers,
        restarts: u32::try_from(rev).unwrap_or(u32::MAX),
        created: EPOCH - age,
        ip: None,
        owner_kind: Some(Arc::from("ReplicaSet")),
    }
}

/// `n` pods, then a steady stream of changes, limited to `namespace` if given
/// (as a namespaced watch would be). Must be polled on the tokio runtime.
pub fn demo_rows(
    n: usize,
    namespace: Option<String>,
) -> impl Stream<Item = RowEvent<PodRow>> + Send {
    all_rows(n).filter_map(move |ev| {
        let keep = |r: &PodRow| namespace.as_deref().is_none_or(|ns| *r.namespace == *ns);
        let out = match ev {
            RowEvent::Reset(mut rows) => {
                rows.retain(keep);
                Some(RowEvent::Reset(rows))
            }
            RowEvent::Upsert(r) => keep(&r).then_some(RowEvent::Upsert(r)),
            // A uid outside the namespace is simply not in the store.
            other => Some(other),
        };
        futures::future::ready(out)
    })
}

/// Usage of synthetic pod `i` at sample `tick`: a per-pod baseline plus a
/// slow wave and some noise.
fn demo_usage(i: usize, tick: u64, rng: &mut u64) -> Usage {
    let base = u32::try_from(i % 500).unwrap_or(0);
    let phase = (tick + u64::try_from(i).unwrap_or(0)) % 40;
    let wave = u32::try_from(if phase < 20 { phase } else { 40 - phase }).unwrap_or(0);
    let noise = u32::try_from(next(rng) % 20).unwrap_or(0);
    Usage {
        cpu_m: 5 + base / 2 + wave * 10 + noise,
        mem_kib: (32 + base + wave * 4) * 1024 + noise * 256,
    }
}

/// Synthetic metrics samples for the initial `n` demo pods (limited to
/// `namespace` if given), one every [`METRICS_TICK`]. Must be polled on the
/// tokio runtime.
pub fn demo_metrics(
    n: usize,
    namespace: Option<String>,
) -> impl Stream<Item = MetricsEvent> + Send {
    let state = (Interner::default(), 0x2545_f491_4f6c_dd1d_u64, 0_u64);
    stream::unfold(state, move |(mut strings, mut rng, tick)| {
        let namespace = namespace.clone();
        async move {
            if tick > 0 {
                tokio::time::sleep(METRICS_TICK).await;
            }
            let usage = (0..n)
                .filter(|i| {
                    namespace
                        .as_deref()
                        .is_none_or(|ns| pod_namespace(*i) == ns)
                })
                .map(|i| {
                    let ns = strings.intern(&pod_namespace(i));
                    (ns, pod_name(i).into(), demo_usage(i, tick, &mut rng))
                })
                .collect();
            let at = EPOCH + i64::try_from(tick).unwrap_or(0) * 2;
            Some((MetricsEvent::Sample { at, usage }, (strings, rng, tick + 1)))
        }
    })
}

fn all_rows(n: usize) -> impl Stream<Item = RowEvent<PodRow>> + Send {
    let mut strings = Interner::default();
    let initial: Vec<PodRow> = (0..n).map(|i| pod(i, 0, &mut strings)).collect();
    let state = (strings, 0x9e37_79b9_7f4a_7c15_u64, n);
    let changes = stream::unfold(state, |(mut strings, mut rng, mut total)| async move {
        tokio::time::sleep(TICK).await;
        let burst: Vec<RowEvent<PodRow>> = (0..BURST)
            .map(|_| match next(&mut rng) % 100 {
                // Occasional create and delete; a deleted pod may come back later.
                0 => {
                    total += 1;
                    RowEvent::Upsert(pod(total - 1, 0, &mut strings))
                }
                1 => RowEvent::Remove(Uid::Uuid(
                    u128::try_from(pick(&mut rng, total)).unwrap_or(0),
                )),
                _ => {
                    let i = pick(&mut rng, total);
                    RowEvent::Upsert(pod(i, next(&mut rng) % 20, &mut strings))
                }
            })
            .collect();
        Some((stream::iter(burst), (strings, rng, total)))
    })
    .flatten();
    stream::once(async move { RowEvent::Reset(initial) }).chain(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;

    #[test]
    fn namespace_filter_applies_to_initial_list() {
        let first = |ns| block_on(Box::pin(demo_rows(500, ns)).next()).unwrap();
        let RowEvent::Reset(all) = first(None) else {
            panic!("expected Reset")
        };
        assert_eq!(all.len(), 500);
        let RowEvent::Reset(rows) = first(Some("ns-3".to_owned())) else {
            panic!("expected Reset")
        };
        assert_eq!(rows.len(), 10);
        assert!(rows.iter().all(|r| &*r.namespace == "ns-3"));
        assert_eq!(demo_namespaces().len(), NAMESPACES);
    }

    #[test]
    fn demo_metrics_match_demo_pods() {
        let first = block_on(Box::pin(demo_metrics(500, Some("ns-3".to_owned()))).next());
        let Some(MetricsEvent::Sample { usage, .. }) = first else {
            panic!("expected Sample")
        };
        assert_eq!(usage.len(), 10);
        let mut strings = Interner::default();
        let pod = pod(3, 0, &mut strings);
        assert_eq!((&*usage[0].0, &*usage[0].1), (&*pod.namespace, &*pod.name));
        assert!(usage[0].2.cpu_m > 0 && usage[0].2.mem_kib > 0);
    }
}
