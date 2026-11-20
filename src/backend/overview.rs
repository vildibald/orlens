//! What the Workloads Overview and Cluster pages compute from their rows,
//! with Freelens's rules: status counts per workload kind, the cluster's
//! warnings, and capacity numbers when Prometheus is not available.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::backend::store::Uid;
use crate::backend::store::rows::overview::{
    OvCronJob, OvDeployment, OvEvent, OvNode, OvPod, Phase, PodStatus,
};

/// A status a workload pie or card counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Running,
    Scheduled,
    Pending,
    Suspended,
    Evicted,
    Succeeded,
    Failed,
    Terminating,
    Finalizing,
    Terminated,
    Unknown,
    Complete,
}

/// The theme color of a status (`statusBackgroundColorMapping`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusColor {
    Ok,
    Warning,
    Error,
    Success,
    Terminated,
    Vague,
}

/// How a status reads on a card: healthy, failing or neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Healthy,
    Neutral,
    Failing,
}

impl Status {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Scheduled => "Scheduled",
            Self::Pending => "Pending",
            Self::Suspended => "Suspended",
            Self::Evicted => "Evicted",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Terminating => "Terminating",
            Self::Finalizing => "Finalizing",
            Self::Terminated => "Terminated",
            Self::Unknown => "Unknown",
            Self::Complete => "Complete",
        }
    }

    pub const fn color(self) -> StatusColor {
        match self {
            Self::Running | Self::Scheduled => StatusColor::Ok,
            Self::Pending | Self::Suspended => StatusColor::Warning,
            Self::Evicted | Self::Failed => StatusColor::Error,
            Self::Succeeded | Self::Complete => StatusColor::Success,
            Self::Terminating | Self::Finalizing | Self::Terminated => StatusColor::Terminated,
            Self::Unknown => StatusColor::Vague,
        }
    }

    pub const fn tone(self) -> Tone {
        match self {
            Self::Running | Self::Scheduled | Self::Succeeded | Self::Complete => Tone::Healthy,
            Self::Failed | Self::Evicted => Tone::Failing,
            _ => Tone::Neutral,
        }
    }

    const fn of_pod(s: PodStatus) -> Self {
        match s {
            PodStatus::Running => Self::Running,
            PodStatus::Pending => Self::Pending,
            PodStatus::Failed => Self::Failed,
            PodStatus::Succeeded => Self::Succeeded,
            PodStatus::Evicted => Self::Evicted,
        }
    }
}

/// The order of a status card's bar and legend: healthy, waiting, broken.
pub const CARD_ORDER: [Status; 12] = [
    Status::Running,
    Status::Scheduled,
    Status::Succeeded,
    Status::Complete,
    Status::Pending,
    Status::Suspended,
    Status::Terminating,
    Status::Finalizing,
    Status::Terminated,
    Status::Unknown,
    Status::Failed,
    Status::Evicted,
];

/// Items per status, in the order the pie shows them; zero counts included.
pub type Counts = Vec<(Status, u32)>;

/// Freelens's `podStore.getStatuses`: a count per status the pods have, in
/// reverse alphabetical order of the status names.
pub fn pod_counts<'a>(pods: impl IntoIterator<Item = &'a OvPod>) -> Counts {
    let mut counts: Counts = Vec::new();
    for p in pods {
        let s = Status::of_pod(p.status);
        match counts.iter_mut().find(|(st, _)| *st == s) {
            Some((_, n)) => *n += 1,
            None => counts.push((s, 1)),
        }
    }
    counts.sort_by(|a, b| b.0.label().cmp(a.0.label()));
    counts
}

/// Which statuses a workload's pods have.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChildStatuses {
    failed: bool,
    pending: bool,
    running: bool,
}

impl ChildStatuses {
    const fn add(&mut self, s: PodStatus) {
        match s {
            PodStatus::Failed => self.failed = true,
            PodStatus::Pending => self.pending = true,
            PodStatus::Running => self.running = true,
            PodStatus::Succeeded | PodStatus::Evicted => {}
        }
    }
}

/// The statuses of each owner's pods, by owner uid.
pub fn by_owner<'a>(pods: impl IntoIterator<Item = &'a OvPod>) -> HashMap<&'a Uid, ChildStatuses> {
    let mut map: HashMap<&Uid, ChildStatuses> = HashMap::new();
    for p in pods {
        if let Some(owner) = &p.owner {
            map.entry(owner).or_default().add(p.status);
        }
    }
    map
}

fn running_failed_pending(children: impl IntoIterator<Item = ChildStatuses>) -> Counts {
    let (mut running, mut failed, mut pending) = (0, 0, 0);
    for c in children {
        if c.failed {
            failed += 1;
        } else if c.pending {
            pending += 1;
        } else {
            running += 1;
        }
    }
    vec![
        (Status::Running, running),
        (Status::Failed, failed),
        (Status::Pending, pending),
    ]
}

/// Daemon sets, stateful sets and replica sets: failed if a pod failed,
/// else pending if one is pending, else running.
pub fn controller_counts<'a>(
    uids: impl IntoIterator<Item = &'a Uid>,
    owners: &HashMap<&Uid, ChildStatuses>,
) -> Counts {
    running_failed_pending(
        uids.into_iter()
            .map(|u| owners.get(u).copied().unwrap_or_default()),
    )
}

/// Jobs: failed, pending, running by their pods, else succeeded.
pub fn job_counts<'a>(
    uids: impl IntoIterator<Item = &'a Uid>,
    owners: &HashMap<&Uid, ChildStatuses>,
) -> Counts {
    let (mut succeeded, mut running, mut failed, mut pending) = (0, 0, 0, 0);
    for u in uids {
        let c = owners.get(u).copied().unwrap_or_default();
        if c.failed {
            failed += 1;
        } else if c.pending {
            pending += 1;
        } else if c.running {
            running += 1;
        } else {
            succeeded += 1;
        }
    }
    vec![
        (Status::Succeeded, succeeded),
        (Status::Running, running),
        (Status::Failed, failed),
        (Status::Pending, pending),
    ]
}

/// Deployments, by the pods of their namespace that carry every label of
/// their pod template.
pub fn deployment_counts<'a>(
    deployments: impl IntoIterator<Item = &'a OvDeployment>,
    pods: &[&'a OvPod],
) -> Counts {
    // Pods by namespace, and by (namespace, label, value).
    let mut by_ns: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_label: HashMap<(&str, &str, &str), Vec<usize>> = HashMap::new();
    for (i, p) in pods.iter().enumerate() {
        by_ns.entry(&p.namespace).or_default().push(i);
        for (k, v) in &*p.labels {
            by_label.entry((&p.namespace, k, v)).or_default().push(i);
        }
    }
    let has =
        |p: &OvPod, k: &Arc<str>, v: &Arc<str>| p.labels.iter().any(|(pk, pv)| pk == k && pv == v);
    running_failed_pending(deployments.into_iter().map(|d| {
        let candidates = match d.template_labels.first() {
            Some((k, v)) => by_label.get(&(&*d.namespace, &**k, &**v)),
            None => by_ns.get(&*d.namespace),
        };
        let mut c = ChildStatuses::default();
        for &i in candidates.into_iter().flatten() {
            let p = pods[i];
            if d.template_labels.iter().all(|(k, v)| has(p, k, v)) {
                c.add(p.status);
            }
        }
        c
    }))
}

pub fn cronjob_counts<'a>(cronjobs: impl IntoIterator<Item = &'a OvCronJob>) -> Counts {
    let (mut scheduled, mut suspended) = (0, 0);
    for c in cronjobs {
        if c.suspend {
            suspended += 1;
        } else {
            scheduled += 1;
        }
    }
    vec![
        (Status::Scheduled, scheduled),
        (Status::Suspended, suspended),
    ]
}

/// What a warning row opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WarningTarget {
    Node(Box<str>),
    Object {
        kind: Arc<str>,
        api_version: Arc<str>,
        namespace: Arc<str>,
        name: Box<str>,
        uid: Option<Uid>,
    },
}

/// One row of the Cluster page's warnings.
#[derive(Clone, Debug)]
pub struct Warning {
    pub message: Box<str>,
    /// Name of the node or of the event's involved object.
    pub object: Box<str>,
    /// `Node`, or `Event` for a warning event (the kind of the object the
    /// row comes from, as Freelens shows it).
    pub kind: &'static str,
    /// Creation time of the node or the event.
    pub created: i64,
    pub target: WarningTarget,
}

/// Freelens's cluster issues: each warning condition of each node, then
/// the newest warning event about each object. An event about a pod
/// counts only if the pod exists and has issues or a priority of at least
/// 500000 (system-critical pods).
pub fn cluster_warnings<'a>(
    nodes: impl IntoIterator<Item = &'a OvNode>,
    events: impl IntoIterator<Item = &'a OvEvent>,
    pods: &HashMap<&Uid, &OvPod>,
) -> Vec<Warning> {
    let mut out: Vec<Warning> = Vec::new();
    for n in nodes {
        for m in &*n.warnings {
            out.push(Warning {
                message: m.clone(),
                object: n.name.clone(),
                kind: "Node",
                created: n.created,
                target: WarningTarget::Node(n.name.clone()),
            });
        }
    }
    // Newest warning event per involved object.
    let mut newest: HashMap<Option<&Uid>, &OvEvent> = HashMap::new();
    for e in events.into_iter().filter(|e| e.warning) {
        let slot = newest.entry(e.involved.uid.as_ref()).or_insert(e);
        if e.created > slot.created {
            *slot = e;
        }
    }
    let mut events: Vec<&OvEvent> = newest
        .into_values()
        .filter(|e| {
            if &*e.involved.kind != "Pod" {
                return true;
            }
            e.involved
                .uid
                .as_ref()
                .and_then(|u| pods.get(u))
                .is_some_and(|p| p.has_issues || p.priority >= 500_000)
        })
        .collect();
    events.sort_by_key(|e| std::cmp::Reverse(e.created));
    out.extend(events.into_iter().map(|e| Warning {
        message: if e.message.is_empty() {
            "<unknown>".into()
        } else {
            e.message.clone()
        },
        object: e.involved.name.clone(),
        kind: "Event",
        created: e.created,
        target: WarningTarget::Object {
            kind: e.involved.kind.clone(),
            api_version: e.involved.api_version.clone(),
            namespace: e.involved.namespace.clone(),
            name: e.involved.name.clone(),
            uid: e.involved.uid.clone(),
        },
    }));
    out
}

/// A cluster metric, in Freelens's names and units (cores, bytes, pods).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Metric {
    MemoryUsage,
    MemoryRequests,
    MemoryLimits,
    MemoryCapacity,
    MemoryAllocatableCapacity,
    CpuUsage,
    CpuRequests,
    CpuLimits,
    CpuCapacity,
    CpuAllocatableCapacity,
    PodUsage,
    PodCapacity,
    PodAllocatableCapacity,
}

impl Metric {
    pub const ALL: [Self; 13] = [
        Self::MemoryUsage,
        Self::MemoryRequests,
        Self::MemoryLimits,
        Self::MemoryCapacity,
        Self::MemoryAllocatableCapacity,
        Self::CpuUsage,
        Self::CpuRequests,
        Self::CpuLimits,
        Self::CpuCapacity,
        Self::CpuAllocatableCapacity,
        Self::PodUsage,
        Self::PodCapacity,
        Self::PodAllocatableCapacity,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }
}

/// One series per [`Metric`]: (Unix seconds, value), oldest first.
pub type ClusterSeries = [Vec<(i64, f64)>; 13];

/// The latest value of each metric, `None` where there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LastPoints(pub [Option<f64>; 13]);

impl LastPoints {
    /// Freelens's `getMetricLastPoints`: the last value of each series.
    pub fn of(series: &ClusterSeries) -> Self {
        let mut out = [None; 13];
        for (o, s) in out.iter_mut().zip(series) {
            *o = s.last().map(|&(_, v)| v);
        }
        Self(out)
    }

    pub const fn get(&self, m: Metric) -> Option<f64> {
        self.0[m.index()]
    }

    pub const fn set(&mut self, m: Metric, v: Option<f64>) {
        self.0[m.index()] = v;
    }

    /// Freelens's `withPodCapacityOfNodes`: pod capacities missing from the
    /// metrics come from the nodes.
    pub fn with_pod_capacity_of<'a>(
        mut self,
        nodes: impl IntoIterator<Item = &'a OvNode> + Clone,
    ) -> Self {
        if self.get(Metric::PodCapacity).is_none() {
            let n: u32 = nodes.clone().into_iter().map(|n| n.capacity.pods).sum();
            self.set(Metric::PodCapacity, Some(f64::from(n)));
        }
        if self.get(Metric::PodAllocatableCapacity).is_none() {
            let n: u32 = nodes.into_iter().map(|n| n.allocatable.pods).sum();
            self.set(Metric::PodAllocatableCapacity, Some(f64::from(n)));
        }
        self
    }
}

/// CPU (millicores) and memory (KiB) in use on a set of nodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeUsage {
    pub cpu_m: u64,
    pub mem_kib: u64,
}

const KIB: f64 = 1024.;

#[allow(clippy::cast_precision_loss)]
const fn cores(milli: u64) -> f64 {
    milli as f64 / 1000.
}

#[allow(clippy::cast_precision_loss)]
const fn bytes(kib: u64) -> f64 {
    kib as f64 * KIB
}

/// The Cluster page's numbers without Prometheus: capacity of `nodes`,
/// requests and limits of their pending and running pods (of every pod
/// when `all_pods`, as Prometheus does when there is no node filter),
/// running pods, and `usage` from metrics-server.
pub fn fallback_points<'a>(
    nodes: &[&OvNode],
    all_pods: bool,
    pods: impl IntoIterator<Item = &'a OvPod>,
    usage: Option<NodeUsage>,
) -> LastPoints {
    let names: HashSet<&str> = nodes.iter().map(|n| &*n.name).collect();
    let on_nodes = |p: &OvPod| all_pods || p.node.as_deref().is_some_and(|n| names.contains(n));
    let (mut req_cpu, mut req_mem, mut lim_cpu, mut lim_mem, mut running) =
        (0u64, 0u64, 0u64, 0u64, 0u32);
    let mut any_limits = (false, false);
    for p in pods.into_iter().filter(|p| on_nodes(p)) {
        if p.phase == Phase::Running {
            running += 1;
        }
        if matches!(p.phase, Phase::Pending | Phase::Running) {
            req_cpu += u64::from(p.requests.cpu_m);
            req_mem += u64::from(p.requests.mem_kib);
            lim_cpu += u64::from(p.limits.cpu_m);
            lim_mem += u64::from(p.limits.mem_kib);
            any_limits.0 |= p.limits.cpu_m > 0;
            any_limits.1 |= p.limits.mem_kib > 0;
        }
    }
    let sum = |f: fn(&OvNode) -> u32| nodes.iter().map(|n| u64::from(f(n))).sum::<u64>();
    let mut p = LastPoints::default();
    p.set(Metric::CpuUsage, usage.map(|u| cores(u.cpu_m)));
    p.set(Metric::MemoryUsage, usage.map(|u| bytes(u.mem_kib)));
    p.set(Metric::CpuRequests, Some(cores(req_cpu)));
    p.set(Metric::MemoryRequests, Some(bytes(req_mem)));
    p.set(Metric::CpuLimits, any_limits.0.then(|| cores(lim_cpu)));
    p.set(Metric::MemoryLimits, any_limits.1.then(|| bytes(lim_mem)));
    p.set(Metric::CpuCapacity, Some(cores(sum(|n| n.capacity.cpu_m))));
    p.set(
        Metric::CpuAllocatableCapacity,
        Some(cores(sum(|n| n.allocatable.cpu_m))),
    );
    p.set(
        Metric::MemoryCapacity,
        Some(bytes(sum(|n| n.capacity.mem_kib))),
    );
    p.set(
        Metric::MemoryAllocatableCapacity,
        Some(bytes(sum(|n| n.allocatable.mem_kib))),
    );
    p.set(Metric::PodUsage, Some(f64::from(running)));
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::rows::overview::{Involved, NodeResources, Resources};

    fn pod(
        i: u128,
        ns: &str,
        status: PodStatus,
        owner: Option<u128>,
        labels: &[(&str, &str)],
    ) -> OvPod {
        OvPod {
            uid: Uid::Uuid(i),
            name: format!("p{i}").into(),
            namespace: ns.into(),
            node: Some("n1".into()),
            status,
            phase: match status {
                PodStatus::Running => Phase::Running,
                PodStatus::Pending => Phase::Pending,
                PodStatus::Succeeded => Phase::Succeeded,
                _ => Phase::Failed,
            },
            has_issues: status != PodStatus::Running,
            priority: 0,
            owner: owner.map(Uid::Uuid),
            labels: labels
                .iter()
                .map(|(k, v)| (Arc::from(*k), Arc::from(*v)))
                .collect(),
            requests: Resources {
                cpu_m: 100,
                mem_kib: 1024,
            },
            limits: Resources::default(),
        }
    }

    #[test]
    fn pod_counts_are_reverse_alphabetical() {
        let pods = [
            pod(1, "a", PodStatus::Running, None, &[]),
            pod(2, "a", PodStatus::Failed, None, &[]),
            pod(3, "a", PodStatus::Running, None, &[]),
            pod(4, "a", PodStatus::Succeeded, None, &[]),
        ];
        assert_eq!(
            pod_counts(&pods),
            vec![
                (Status::Succeeded, 1),
                (Status::Running, 2),
                (Status::Failed, 1)
            ]
        );
    }

    #[test]
    fn controllers_and_jobs_by_their_pods() {
        let pods = [
            pod(1, "a", PodStatus::Running, Some(10), &[]),
            pod(2, "a", PodStatus::Failed, Some(10), &[]),
            pod(3, "a", PodStatus::Pending, Some(11), &[]),
            pod(4, "a", PodStatus::Succeeded, Some(13), &[]),
        ];
        let owners = by_owner(&pods);
        let uids = [Uid::Uuid(10), Uid::Uuid(11), Uid::Uuid(12)];
        assert_eq!(
            controller_counts(&uids, &owners),
            vec![
                (Status::Running, 1),
                (Status::Failed, 1),
                (Status::Pending, 1)
            ]
        );
        let jobs = [Uid::Uuid(10), Uid::Uuid(13), Uid::Uuid(14)];
        let p5 = pod(5, "a", PodStatus::Running, Some(14), &[]);
        let all: Vec<&OvPod> = pods.iter().chain([&p5]).collect();
        let owners = by_owner(all.iter().copied());
        assert_eq!(
            job_counts(&jobs, &owners),
            vec![
                (Status::Succeeded, 1),
                (Status::Running, 1),
                (Status::Failed, 1),
                (Status::Pending, 0)
            ]
        );
    }

    #[test]
    fn deployments_match_template_labels_in_their_namespace() {
        let pods = [
            pod(
                1,
                "a",
                PodStatus::Running,
                None,
                &[("app", "web"), ("x", "1")],
            ),
            pod(2, "a", PodStatus::Pending, None, &[("app", "web")]),
            pod(
                3,
                "b",
                PodStatus::Failed,
                None,
                &[("app", "web"), ("x", "1")],
            ),
        ];
        let refs: Vec<&OvPod> = pods.iter().collect();
        let dep = |i: u128, ns: &str, labels: &[(&str, &str)]| OvDeployment {
            uid: Uid::Uuid(i),
            name: "d".into(),
            namespace: ns.into(),
            template_labels: labels
                .iter()
                .map(|(k, v)| (Arc::from(*k), Arc::from(*v)))
                .collect(),
        };
        let deps = [
            dep(10, "a", &[("app", "web"), ("x", "1")]), // only pod 1: running
            dep(11, "a", &[("app", "web")]),             // pods 1, 2: pending
            dep(12, "b", &[("app", "web")]),             // pod 3: failed
            dep(13, "c", &[("app", "web")]),             // none: running
        ];
        assert_eq!(
            deployment_counts(&deps, &refs),
            vec![
                (Status::Running, 2),
                (Status::Failed, 1),
                (Status::Pending, 1)
            ]
        );
    }

    fn event(i: u128, about: u128, kind: &str, created: i64, warning: bool) -> OvEvent {
        OvEvent {
            uid: Uid::Uuid(i),
            name: format!("e{i}").into(),
            namespace: "a".into(),
            warning,
            message: format!("m{i}").into(),
            involved: Involved {
                uid: Some(Uid::Uuid(about)),
                kind: kind.into(),
                name: format!("o{about}").into(),
                namespace: "a".into(),
                api_version: "v1".into(),
            },
            source: "".into(),
            count: 1,
            created,
            last_seen: 0,
        }
    }

    fn node(name: &str, master: bool, warnings: &[&str]) -> OvNode {
        let res = NodeResources {
            cpu_m: 4000,
            mem_kib: 8 * 1024 * 1024,
            pods: 110,
        };
        OvNode {
            uid: Uid::Other(name.into()),
            name: name.into(),
            master,
            warnings: warnings.iter().map(|w| Box::from(*w)).collect(),
            created: 5,
            capacity: res,
            allocatable: NodeResources { cpu_m: 3800, ..res },
        }
    }

    #[test]
    fn warnings_follow_freelens() {
        let healthy = pod(1, "a", PodStatus::Running, None, &[]);
        let broken = pod(2, "a", PodStatus::Pending, None, &[]);
        let mut critical = pod(3, "a", PodStatus::Running, None, &[]);
        critical.priority = 2_000_000_000;
        let pods: HashMap<&Uid, &OvPod> = [&healthy, &broken, &critical]
            .into_iter()
            .map(|p| (&p.uid, p))
            .collect();
        let events = [
            event(10, 1, "Pod", 1, true),         // healthy pod: dropped
            event(11, 2, "Pod", 1, true),         // broken pod, older
            event(12, 2, "Pod", 9, true),         // broken pod, newest: kept
            event(13, 3, "Pod", 2, true),         // critical pod: kept
            event(14, 4, "Pod", 2, true),         // missing pod: dropped
            event(15, 5, "Deployment", 3, true),  // not a pod: kept
            event(16, 5, "Deployment", 4, false), // normal: ignored
        ];
        let nodes = [node("n1", false, &["disk full"]), node("n2", false, &[])];
        let w = cluster_warnings(&nodes, &events, &pods);
        let got: Vec<(&str, &str, &str)> = w
            .iter()
            .map(|w| (w.kind, &*w.object, &*w.message))
            .collect();
        assert_eq!(
            got,
            [
                ("Node", "n1", "disk full"),
                ("Event", "o2", "m12"),
                ("Event", "o5", "m15"),
                ("Event", "o3", "m13"),
            ]
        );
    }

    #[test]
    fn fallback_sums_nodes_and_pods() {
        let n1 = node("n1", false, &[]);
        let mut other = pod(2, "a", PodStatus::Running, None, &[]);
        other.node = Some("n9".into());
        let mut done = pod(3, "a", PodStatus::Succeeded, None, &[]);
        done.limits = Resources {
            cpu_m: 500,
            mem_kib: 0,
        };
        let mut limited = pod(1, "a", PodStatus::Running, None, &[]);
        limited.limits = Resources {
            cpu_m: 200,
            mem_kib: 0,
        };
        let pods = [limited, other, done];
        let usage = Some(NodeUsage {
            cpu_m: 1500,
            mem_kib: 1024,
        });
        let p = fallback_points(&[&n1], false, &pods, usage);
        assert_eq!(p.get(Metric::CpuUsage), Some(1.5));
        assert_eq!(p.get(Metric::MemoryUsage), Some(1024. * 1024.));
        assert_eq!(p.get(Metric::CpuRequests), Some(0.1));
        assert_eq!(p.get(Metric::CpuLimits), Some(0.2));
        assert_eq!(p.get(Metric::MemoryLimits), None);
        assert_eq!(p.get(Metric::CpuAllocatableCapacity), Some(3.8));
        assert_eq!(p.get(Metric::PodUsage), Some(1.));
        assert_eq!(p.get(Metric::PodCapacity), None);
        let p = p.with_pod_capacity_of([&n1]);
        assert_eq!(p.get(Metric::PodCapacity), Some(110.));
        // Without the node filter every pod counts.
        let p = fallback_points(&[&n1], true, &pods, None);
        assert_eq!(p.get(Metric::PodUsage), Some(2.));
        assert_eq!(p.get(Metric::CpuUsage), None);
    }

    #[test]
    fn last_points_take_the_last_value() {
        let mut s: ClusterSeries = Default::default();
        s[Metric::CpuUsage.index()] = vec![(1, 0.5), (2, 0.7)];
        let p = LastPoints::of(&s);
        assert_eq!(p.get(Metric::CpuUsage), Some(0.7));
        assert_eq!(p.get(Metric::MemoryUsage), None);
    }
}
