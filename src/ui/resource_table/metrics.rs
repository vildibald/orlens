//! Usage history of the rows of a Pods or Nodes table, fed by the metrics
//! poller. No gpui state, so it can be unit-tested.
//!
//! Kept beside the [`RowStore`](crate::backend::store::RowStore), keyed by
//! [`Uid`], so watch updates never wipe it. Each sample keeps at most
//! [`HISTORY`] points per row; rows missing from a sample lose their
//! history.

use std::collections::{HashMap, VecDeque};

use indexmap::IndexMap;

use crate::backend::metrics::{MetricsEvent, MetricsTarget, Usage};
use crate::backend::store::table::RowEvent;
use crate::backend::store::{NodeRow, PodLimitsRow, RowKey, RowStore, Uid};

/// Samples kept per row: about 10 minutes at the 15 s poll.
pub const HISTORY: usize = 40;

/// Which columns of a table show usage, and what to poll for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageSpec {
    pub target: MetricsTarget,
    pub cpu_col: usize,
    pub mem_col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageCol {
    Cpu,
    Mem,
}

impl UsageSpec {
    /// The usage column at `col`, if any.
    pub const fn col(&self, col: usize) -> Option<UsageCol> {
        if col == self.cpu_col {
            Some(UsageCol::Cpu)
        } else if col == self.mem_col {
            Some(UsageCol::Mem)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MetricsStatus {
    /// No answer yet.
    #[default]
    Pending,
    Live,
    /// metrics-server missing, or metrics forbidden.
    Unavailable(String),
}

#[derive(Default)]
pub struct MetricsState {
    pub status: MetricsStatus,
    /// Last failed poll; cleared by the next sample.
    pub error: Option<String>,
    /// Unix seconds of the kept samples, oldest first.
    times: VecDeque<i64>,
    /// Usage per row, oldest first, ending at the latest sample.
    history: HashMap<Uid, VecDeque<Usage>>,
    /// Bumped on every change, so views can cache derived data.
    generation: u64,
}

impl MetricsState {
    /// Apply `ev`, matching sampled objects to `rows` by namespace and name.
    pub fn apply<R: RowKey>(&mut self, ev: MetricsEvent, rows: &IndexMap<Uid, R>) {
        match ev {
            MetricsEvent::Sample { at, usage } => {
                let by_name: HashMap<(&str, &str), &Uid> = rows
                    .values()
                    .map(|r| ((r.namespace(), r.name()), r.uid()))
                    .collect();
                let mut history = HashMap::with_capacity(usage.len());
                for (ns, name, u) in usage {
                    let Some(&uid) = by_name.get(&(&*ns, &*name)) else {
                        continue;
                    };
                    let mut series = self
                        .history
                        .remove(uid)
                        .unwrap_or_else(|| VecDeque::with_capacity(HISTORY));
                    if series.len() == HISTORY {
                        series.pop_front();
                    }
                    series.push_back(u);
                    history.insert(uid.clone(), series);
                }
                self.history = history;
                if self.times.len() == HISTORY {
                    self.times.pop_front();
                }
                self.times.push_back(at);
                self.status = MetricsStatus::Live;
                self.error = None;
            }
            MetricsEvent::Unavailable(msg) => {
                self.status = MetricsStatus::Unavailable(msg);
                self.history.clear();
                self.times.clear();
            }
            MetricsEvent::Error(e) => self.error = Some(e),
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// The row's usage in the latest sample.
    pub fn latest(&self, uid: &Uid) -> Option<Usage> {
        self.history.get(uid).and_then(|s| s.back().copied())
    }

    /// The row's kept samples with their times, oldest first.
    pub fn series(&self, uid: &Uid) -> Vec<(i64, Usage)> {
        let Some(s) = self.history.get(uid) else {
            return Vec::new();
        };
        let skip = self.times.len().saturating_sub(s.len());
        self.times
            .iter()
            .skip(skip)
            .copied()
            .zip(s.iter().copied())
            .collect()
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

/// CPU like `kubectl top`: `250m` below one core, else cores (`1.25`).
pub fn fmt_cpu(milli: u32) -> String {
    if milli < 1000 {
        format!("{milli}m")
    } else {
        format!("{:.2}", f64::from(milli) / 1000.)
    }
}

/// Memory in binary units: `512Ki`, `128Mi`, `1.5Gi`.
pub fn fmt_mem(kib: u32) -> String {
    match kib {
        0..1024 => format!("{kib}Ki"),
        1024..1_048_576 => format!("{}Mi", kib / 1024),
        _ => format!("{:.1}Gi", f64::from(kib) / 1_048_576.),
    }
}

/// What pod usage is measured against: the pods' summed container limits,
/// or, where a container has none, the allocatable of the pod's node.
#[derive(Default)]
pub struct Capacity {
    limits: RowStore<PodLimitsRow>,
    nodes: RowStore<NodeRow>,
    /// Allocatable of `nodes` by node name.
    by_node: HashMap<Box<str>, Usage>,
}

impl Capacity {
    pub fn apply_limits(&mut self, events: Vec<RowEvent<PodLimitsRow>>) {
        self.limits.apply(events);
    }

    pub fn apply_nodes(&mut self, events: Vec<RowEvent<NodeRow>>) {
        self.nodes.apply(events);
        self.by_node = self
            .nodes
            .rows()
            .values()
            .map(|n| (n.name.clone(), n.allocatable))
            .collect();
    }

    /// The maximum for pod `uid` on `node`; `None` until its limits are
    /// known. A resource with no limit gets the node's allocatable, or 0
    /// (no percentage) if that is unknown too.
    pub fn pod_max(&self, uid: &Uid, node: Option<&str>) -> Option<Usage> {
        let l = self.limits.get(uid)?;
        let alloc = node.and_then(|n| self.by_node.get(n)).copied();
        Some(Usage {
            cpu_m: l.cpu_m.or_else(|| alloc.map(|a| a.cpu_m)).unwrap_or(0),
            mem_kib: l.mem_kib.or_else(|| alloc.map(|a| a.mem_kib)).unwrap_or(0),
        })
    }
}

/// `used` as a whole percentage of `total`; `None` if `total` is 0.
pub fn percent(used: u32, total: u32) -> Option<u32> {
    (total > 0).then(|| {
        let p = u64::from(used) * 100 / u64::from(total);
        u32::try_from(p).unwrap_or(u32::MAX)
    })
}

/// One usage column's value: `-` without a sample; with `allocatable`
/// known, its percentage too (`1.25 (31%)`).
pub fn cell(u: Option<Usage>, col: UsageCol, allocatable: Option<Usage>) -> String {
    let Some(u) = u else {
        return "-".to_owned();
    };
    let (text, used, total) = match col {
        UsageCol::Cpu => (fmt_cpu(u.cpu_m), u.cpu_m, allocatable.map(|a| a.cpu_m)),
        UsageCol::Mem => (
            fmt_mem(u.mem_kib),
            u.mem_kib,
            allocatable.map(|a| a.mem_kib),
        ),
    };
    match total.and_then(|t| percent(used, t)) {
        Some(p) => format!("{text} ({p}%)"),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::PodRow;
    use crate::backend::store::rows::test_support::pod_row;
    use std::sync::Arc;

    fn rows(pods: &[PodRow]) -> IndexMap<Uid, PodRow> {
        pods.iter().map(|p| (p.uid.clone(), p.clone())).collect()
    }

    fn u(cpu_m: u32) -> Usage {
        Usage {
            cpu_m,
            mem_kib: cpu_m * 1024,
        }
    }

    fn sample(at: i64, entries: &[(&str, u32)]) -> MetricsEvent {
        MetricsEvent::Sample {
            at,
            usage: entries
                .iter()
                .map(|(name, cpu)| (Arc::from("default"), (*name).into(), u(*cpu)))
                .collect(),
        }
    }

    #[test]
    fn samples_match_rows_by_name_and_keep_history() {
        let rows = rows(&[pod_row(1, "a"), pod_row(2, "b")]);
        let mut m = MetricsState::default();
        assert_eq!(m.status, MetricsStatus::Pending);
        m.apply(sample(10, &[("a", 100), ("ghost", 5)]), &rows);
        m.apply(sample(25, &[("a", 200), ("b", 50)]), &rows);
        assert_eq!(m.status, MetricsStatus::Live);
        assert_eq!(m.latest(&Uid::Uuid(1)), Some(u(200)));
        assert_eq!(m.series(&Uid::Uuid(1)), [(10, u(100)), (25, u(200))]);
        // `b` joined late: its series lines up with the latest times.
        assert_eq!(m.series(&Uid::Uuid(2)), [(25, u(50))]);
    }

    #[test]
    fn rows_missing_from_a_sample_lose_history() {
        let rows = rows(&[pod_row(1, "a"), pod_row(2, "b")]);
        let mut m = MetricsState::default();
        m.apply(sample(1, &[("a", 1), ("b", 2)]), &rows);
        m.apply(sample(2, &[("a", 3)]), &rows);
        assert_eq!(m.latest(&Uid::Uuid(2)), None);
        assert_eq!(m.series(&Uid::Uuid(2)), []);
    }

    #[test]
    fn history_is_capped() {
        let rows = rows(&[pod_row(1, "a")]);
        let mut m = MetricsState::default();
        for i in 0..100 {
            m.apply(sample(i, &[("a", u32::try_from(i).unwrap())]), &rows);
        }
        let s = m.series(&Uid::Uuid(1));
        assert_eq!(s.len(), HISTORY);
        assert_eq!(s[0], (60, u(60)));
        assert_eq!(m.latest(&Uid::Uuid(1)), Some(u(99)));
    }

    #[test]
    fn unavailable_clears_and_errors_keep_values() {
        let rows = rows(&[pod_row(1, "a")]);
        let mut m = MetricsState::default();
        m.apply(sample(1, &[("a", 1)]), &rows);
        let g = m.generation();
        m.apply(MetricsEvent::Error("timeout".into()), &rows);
        assert_ne!(m.generation(), g);
        assert_eq!(m.error.as_deref(), Some("timeout"));
        assert_eq!(m.latest(&Uid::Uuid(1)), Some(u(1)));
        m.apply(MetricsEvent::Unavailable("gone".into()), &rows);
        assert_eq!(m.status, MetricsStatus::Unavailable("gone".into()));
        assert_eq!(m.latest(&Uid::Uuid(1)), None);
        m.apply(sample(2, &[("a", 2)]), &rows);
        assert_eq!(m.status, MetricsStatus::Live);
        assert_eq!(m.error, None);
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_cpu(0), "0m");
        assert_eq!(fmt_cpu(250), "250m");
        assert_eq!(fmt_cpu(1250), "1.25");
        assert_eq!(fmt_mem(512), "512Ki");
        assert_eq!(fmt_mem(128 * 1024), "128Mi");
        assert_eq!(fmt_mem(1536 * 1024), "1.5Gi");
        assert_eq!(percent(1, 0), None);
        assert_eq!(percent(950, 3800), Some(25));
        let alloc = Usage {
            cpu_m: 4000,
            mem_kib: 0,
        };
        assert_eq!(cell(None, UsageCol::Cpu, Some(alloc)), "-");
        assert_eq!(
            cell(Some(u(1000)), UsageCol::Cpu, Some(alloc)),
            "1.00 (25%)"
        );
        assert_eq!(cell(Some(u(1000)), UsageCol::Mem, Some(alloc)), "1000Mi");
        assert_eq!(cell(Some(u(300)), UsageCol::Cpu, None), "300m");
    }

    fn limits_row(n: u128, cpu_m: Option<u32>, mem_kib: Option<u32>) -> PodLimitsRow {
        PodLimitsRow {
            uid: Uid::Uuid(n),
            name: "p".into(),
            namespace: "default".into(),
            cpu_m,
            mem_kib,
        }
    }

    #[test]
    fn pod_max_is_its_limits_or_else_the_nodes_allocatable() {
        let mut caps = Capacity::default();
        assert_eq!(caps.pod_max(&Uid::Uuid(1), Some("n1")), None);
        caps.apply_limits(vec![RowEvent::Upsert(limits_row(1, Some(500), None))]);
        // No node known: the unlimited memory gets no maximum.
        let m = caps.pod_max(&Uid::Uuid(1), Some("n1")).unwrap();
        assert_eq!((m.cpu_m, m.mem_kib), (500, 0));
        let node = NodeRow {
            uid: Uid::Uuid(9),
            name: "n1".into(),
            status: "Ready".into(),
            roles: "".into(),
            version: "".into(),
            internal_ip: None,
            created: 0,
            allocatable: Usage {
                cpu_m: 4000,
                mem_kib: 8192,
            },
        };
        caps.apply_nodes(vec![RowEvent::Upsert(node)]);
        let m = caps.pod_max(&Uid::Uuid(1), Some("n1")).unwrap();
        assert_eq!((m.cpu_m, m.mem_kib), (500, 8192));
    }
}
