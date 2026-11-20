//! Rows of the overview pages: only what their status counts, warnings and
//! usage need, never the displayed columns of a list view.

use std::marker::PhantomData;
use std::sync::Arc;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::CronJob;
use k8s_openapi::api::core::v1::{Container, ContainerStatus, Event, Node, Pod};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

use super::{Object, Row, Uid, created, name, namespace, sat_u32, secs};
use crate::backend::metrics::{cpu_millis, mem_kib};
use crate::backend::store::intern::Interner;

/// Interned label pairs.
pub type Labels = Box<[(Arc<str>, Arc<str>)]>;

/// What Freelens's `Pod.getStatus()` reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PodStatus {
    Running,
    Pending,
    Failed,
    Succeeded,
    Evicted,
}

/// `status.phase` of a pod.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Pending,
    Running,
    Succeeded,
    Failed,
    Unknown,
    /// No phase reported.
    None,
}

impl Phase {
    fn parse(s: Option<&str>) -> Self {
        match s {
            Some("Pending") => Self::Pending,
            Some("Running") => Self::Running,
            Some("Succeeded") => Self::Succeeded,
            Some("Failed") => Self::Failed,
            Some(_) => Self::Unknown,
            None => Self::None,
        }
    }
}

/// CPU (millicores) and memory (KiB) of one pod, summed over its containers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    pub cpu_m: u32,
    pub mem_kib: u32,
}

impl Resources {
    const fn add(self, o: Self) -> Self {
        Self {
            cpu_m: self.cpu_m.saturating_add(o.cpu_m),
            mem_kib: self.mem_kib.saturating_add(o.mem_kib),
        }
    }
}

#[derive(Clone, Debug)]
pub struct OvPod {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub node: Option<Arc<str>>,
    pub status: PodStatus,
    pub phase: Phase,
    /// Freelens's `Pod.hasIssues()`.
    pub has_issues: bool,
    pub priority: i32,
    /// Uid of the controlling owner (the first owner if none controls).
    pub owner: Option<Uid>,
    pub labels: Labels,
    /// Summed requests and limits of the containers (not init containers);
    /// a container without a value adds nothing.
    pub requests: Resources,
    pub limits: Resources,
}

row_ids!(OvPod);

impl Row for OvPod {
    type Object = Pod;

    fn from_object(pod: Pod, strings: &mut Interner) -> Option<Self> {
        let meta = &pod.metadata;
        let uid = Uid::from_meta(meta)?;
        let spec = pod.spec.as_ref();
        let containers = spec.map(|s| s.containers.as_slice()).unwrap_or_default();
        let sum =
            |pick: fn(&Container) -> Option<&std::collections::BTreeMap<String, Quantity>>| {
                containers
                    .iter()
                    .map(|c| resources(pick(c)))
                    .fold(Resources::default(), Resources::add)
            };
        Some(Self {
            uid,
            name: name(meta),
            namespace: namespace(meta, strings),
            node: spec
                .and_then(|s| s.node_name.as_deref())
                .map(|n| strings.intern(n)),
            status: pod_status(&pod),
            phase: Phase::parse(pod.status.as_ref().and_then(|s| s.phase.as_deref())),
            has_issues: has_issues(&pod),
            priority: spec.and_then(|s| s.priority).unwrap_or(0),
            owner: owner(meta),
            labels: labels(meta.labels.as_ref(), strings),
            requests: sum(|c| c.resources.as_ref()?.requests.as_ref()),
            limits: sum(|c| c.resources.as_ref()?.limits.as_ref()),
        })
    }
}

fn resources(map: Option<&std::collections::BTreeMap<String, Quantity>>) -> Resources {
    let q = |k: &str| map.and_then(|m| m.get(k)).map(|q| q.0.as_str());
    Resources {
        cpu_m: q("cpu").and_then(cpu_millis).unwrap_or(0),
        mem_kib: q("memory").and_then(mem_kib).unwrap_or(0),
    }
}

fn owner(meta: &ObjectMeta) -> Option<Uid> {
    let owners = meta.owner_references.as_deref().unwrap_or_default();
    owners
        .iter()
        .find(|o| o.controller == Some(true))
        .or_else(|| owners.first())
        .map(|o| Uid::parse(&o.uid))
}

fn labels(
    map: Option<&std::collections::BTreeMap<String, String>>,
    strings: &mut Interner,
) -> Labels {
    map.into_iter()
        .flatten()
        .map(|(k, v)| (strings.intern(k), strings.intern(v)))
        .collect()
}

fn condition_true(pod: &Pod, ty: &str) -> bool {
    pod.status
        .as_ref()
        .and_then(|s| s.conditions.as_deref())
        .unwrap_or_default()
        .iter()
        .any(|c| c.type_ == ty && c.status == "True")
}

/// Freelens's `Pod.getStatus()`.
pub fn pod_status(pod: &Pod) -> PodStatus {
    let status = pod.status.as_ref();
    let phase = status.and_then(|s| s.phase.as_deref());
    if status.and_then(|s| s.reason.as_deref()) == Some("Evicted") {
        return PodStatus::Evicted;
    }
    match phase {
        Some("Failed") => PodStatus::Failed,
        Some("Succeeded") => PodStatus::Succeeded,
        Some("Running") if condition_true(pod, "Ready") => PodStatus::Running,
        _ => PodStatus::Pending,
    }
}

/// Freelens's `Pod.hasIssues()`.
pub fn has_issues(pod: &Pod) -> bool {
    let status = pod.status.as_ref();
    match status.and_then(|s| s.phase.as_deref()) {
        None | Some("Failed" | "Pending" | "Unknown") => return true,
        Some("Succeeded") => return false,
        Some(_) => {}
    }
    let statuses = status
        .and_then(|s| s.container_statuses.as_deref())
        .unwrap_or_default();
    let crash_looping = statuses.iter().any(|c| {
        c.state
            .as_ref()
            .and_then(|s| s.waiting.as_ref())
            .and_then(|w| w.reason.as_deref())
            == Some("CrashLoopBackOff")
    });
    if crash_looping {
        return true;
    }
    if condition_true(pod, "Ready") {
        return false;
    }
    unready_containers(pod) || gate_readiness_issues(pod)
}

fn unready_containers(pod: &Pod) -> bool {
    let status = pod.status.as_ref();
    let by_name = |name: &str| {
        find(status.and_then(|s| s.container_statuses.as_ref()), name).or_else(|| {
            find(
                status.and_then(|s| s.init_container_statuses.as_ref()),
                name,
            )
        })
    };
    let unready = |s: Option<&ContainerStatus>| match s {
        None => true,
        Some(s) if s.ready => false,
        Some(s) => {
            s.state
                .as_ref()
                .and_then(|st| st.terminated.as_ref())
                .map(|t| t.exit_code)
                != Some(0)
        }
    };
    let spec = pod.spec.as_ref();
    let sidecars = spec
        .and_then(|s| s.init_containers.as_deref())
        .unwrap_or_default()
        .iter()
        .filter(|c| c.restart_policy.as_deref() == Some("Always"));
    let containers = spec.map(|s| s.containers.as_slice()).unwrap_or_default();
    sidecars
        .chain(containers)
        .any(|c| unready(by_name(&c.name)))
}

fn find<'a>(list: Option<&'a Vec<ContainerStatus>>, name: &str) -> Option<&'a ContainerStatus> {
    list.into_iter().flatten().find(|s| s.name == name)
}

fn gate_readiness_issues(pod: &Pod) -> bool {
    pod.spec
        .as_ref()
        .and_then(|s| s.readiness_gates.as_deref())
        .unwrap_or_default()
        .iter()
        .any(|g| !condition_true(pod, &g.condition_type))
}

#[derive(Clone, Debug)]
pub struct OvDeployment {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// Labels of the pod template: its pods carry all of them.
    pub template_labels: Labels,
}

row_ids!(OvDeployment);

impl Row for OvDeployment {
    type Object = Deployment;

    fn from_object(d: Deployment, strings: &mut Interner) -> Option<Self> {
        let meta = &d.metadata;
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            template_labels: labels(
                d.spec
                    .template
                    .metadata
                    .as_ref()
                    .and_then(|m| m.labels.as_ref()),
                strings,
            ),
        })
    }
}

/// A workload whose pods are found by owner uid: daemon sets, stateful
/// sets, replica sets and jobs.
pub struct OvOwned<K> {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    _kind: PhantomData<fn() -> K>,
}

impl<K: 'static> super::RowKey for OvOwned<K> {
    fn uid(&self) -> &Uid {
        &self.uid
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn namespace(&self) -> &str {
        &self.namespace
    }
}

impl<K: Object> Row for OvOwned<K> {
    type Object = K;

    fn from_object(obj: K, strings: &mut Interner) -> Option<Self> {
        let meta = obj.meta();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            _kind: PhantomData,
        })
    }
}

#[derive(Clone, Debug)]
pub struct OvCronJob {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub suspend: bool,
}

row_ids!(OvCronJob);

impl Row for OvCronJob {
    type Object = CronJob;

    fn from_object(c: CronJob, strings: &mut Interner) -> Option<Self> {
        let meta = &c.metadata;
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            suspend: c.spec.suspend.unwrap_or(false),
        })
    }
}

/// CPU (millicores), memory (KiB) and pods of a node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeResources {
    pub cpu_m: u32,
    pub mem_kib: u32,
    pub pods: u32,
}

impl NodeResources {
    fn from_map(map: Option<&std::collections::BTreeMap<String, Quantity>>) -> Self {
        let q = |k: &str| map.and_then(|m| m.get(k)).map(|q| q.0.as_str());
        Self {
            cpu_m: q("cpu").and_then(cpu_millis).unwrap_or(0),
            mem_kib: q("memory").and_then(mem_kib).unwrap_or(0),
            pods: q("pods").and_then(|p| p.trim().parse().ok()).unwrap_or(0),
        }
    }
}

#[derive(Clone, Debug)]
pub struct OvNode {
    pub uid: Uid,
    pub name: Box<str>,
    /// A control plane node, by its role labels.
    pub master: bool,
    /// Messages of the conditions Freelens counts as warnings.
    pub warnings: Box<[Box<str>]>,
    pub created: i64,
    pub capacity: NodeResources,
    pub allocatable: NodeResources,
}

row_ids!(OvNode, cluster);

/// Conditions that are a problem when `True`; `Ready` is one unless `True`.
const PROBLEM_WHEN_TRUE: [&str; 4] = [
    "MemoryPressure",
    "DiskPressure",
    "PIDPressure",
    "NetworkUnavailable",
];

impl Row for OvNode {
    type Object = Node;

    fn from_object(n: Node, _: &mut Interner) -> Option<Self> {
        let meta = &n.metadata;
        let status = n.status.as_ref();
        let warnings = status
            .and_then(|s| s.conditions.as_deref())
            .unwrap_or_default()
            .iter()
            .filter(|c| {
                if c.type_ == "Ready" {
                    c.status != "True"
                } else {
                    PROBLEM_WHEN_TRUE.contains(&c.type_.as_str()) && c.status == "True"
                }
            })
            .map(|c| c.message.as_deref().unwrap_or("<unknown>").into())
            .collect();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            master: role_labels(meta)
                .iter()
                .any(|r| *r == "master" || *r == "control-plane"),
            warnings,
            created: created(meta),
            capacity: NodeResources::from_map(status.and_then(|s| s.capacity.as_ref())),
            allocatable: NodeResources::from_map(status.and_then(|s| s.allocatable.as_ref())),
        })
    }
}

/// Freelens's `Node.getRoleLabelItems()`.
fn role_labels(meta: &ObjectMeta) -> Vec<&str> {
    let Some(labels) = meta.labels.as_ref() else {
        return Vec::new();
    };
    let mut roles: Vec<&str> = labels
        .keys()
        .filter_map(|k| {
            let at = k.find("node-role.kubernetes.io/")?;
            let role = k[at + "node-role.kubernetes.io/".len()..].trim_start_matches('/');
            (!role.is_empty()).then_some(role)
        })
        .collect();
    roles.extend(labels.get("kubernetes.io/role").map(String::as_str));
    roles.extend(labels.get("node.kubernetes.io/role").map(String::as_str));
    roles
}

/// The object an event is about.
#[derive(Clone, Debug)]
pub struct Involved {
    pub uid: Option<Uid>,
    pub kind: Arc<str>,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub api_version: Arc<str>,
}

#[derive(Clone, Debug)]
pub struct OvEvent {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub warning: bool,
    pub message: Box<str>,
    pub involved: Involved,
    /// `component host`, as Freelens shows it.
    pub source: Box<str>,
    pub count: u32,
    pub created: i64,
    /// Unix seconds of `lastTimestamp`, 0 if unset.
    pub last_seen: i64,
}

row_ids!(OvEvent);

impl Row for OvEvent {
    type Object = Event;

    fn from_object(e: Event, strings: &mut Interner) -> Option<Self> {
        let meta = &e.metadata;
        let o = &e.involved_object;
        let source = e.source.as_ref();
        let source = format!(
            "{} {}",
            source
                .and_then(|s| s.component.as_deref())
                .unwrap_or_default(),
            source.and_then(|s| s.host.as_deref()).unwrap_or_default()
        );
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            warning: e.type_.as_deref() == Some("Warning"),
            message: e.message.as_deref().unwrap_or_default().into(),
            involved: Involved {
                uid: o.uid.as_deref().map(Uid::parse),
                kind: strings.intern(o.kind.as_deref().unwrap_or_default()),
                name: o.name.as_deref().unwrap_or_default().into(),
                namespace: strings.intern(o.namespace.as_deref().unwrap_or_default()),
                api_version: strings.intern(o.api_version.as_deref().unwrap_or_default()),
            },
            source: source.trim().into(),
            count: e.count.map_or(0, sat_u32),
            created: created(meta),
            last_seen: secs(e.last_timestamp.as_ref()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{
        ContainerState, ContainerStateTerminated, ContainerStateWaiting, NodeCondition, NodeStatus,
        PodCondition, PodSpec, PodStatus as K8sPodStatus,
    };
    use std::collections::BTreeMap;

    fn pod(phase: Option<&str>, ready: bool) -> Pod {
        Pod {
            metadata: ObjectMeta {
                uid: Some("00000000-0000-0000-0000-000000000001".into()),
                name: Some("p".into()),
                namespace: Some("ns".into()),
                ..Default::default()
            },
            spec: Some(PodSpec {
                containers: vec![Container {
                    name: "app".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            status: Some(K8sPodStatus {
                phase: phase.map(str::to_owned),
                conditions: Some(vec![PodCondition {
                    type_: "Ready".into(),
                    status: if ready { "True" } else { "False" }.into(),
                    ..Default::default()
                }]),
                container_statuses: Some(vec![ContainerStatus {
                    name: "app".into(),
                    ready,
                    ..Default::default()
                }]),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn pod_statuses_follow_freelens() {
        assert_eq!(pod_status(&pod(Some("Running"), true)), PodStatus::Running);
        assert_eq!(pod_status(&pod(Some("Running"), false)), PodStatus::Pending);
        assert_eq!(pod_status(&pod(Some("Pending"), false)), PodStatus::Pending);
        assert_eq!(pod_status(&pod(Some("Failed"), false)), PodStatus::Failed);
        assert_eq!(
            pod_status(&pod(Some("Succeeded"), false)),
            PodStatus::Succeeded
        );
        let mut evicted = pod(Some("Failed"), false);
        evicted.status.as_mut().unwrap().reason = Some("Evicted".into());
        assert_eq!(pod_status(&evicted), PodStatus::Evicted);
    }

    #[test]
    fn pod_issues_follow_freelens() {
        assert!(!has_issues(&pod(Some("Running"), true)));
        assert!(!has_issues(&pod(Some("Succeeded"), false)));
        assert!(has_issues(&pod(None, true)));
        assert!(has_issues(&pod(Some("Pending"), true)));
        // Not ready, container not ready and not exited cleanly.
        assert!(has_issues(&pod(Some("Running"), false)));
        // Not ready, but the container finished with exit code 0.
        let mut done = pod(Some("Running"), false);
        done.status
            .as_mut()
            .unwrap()
            .container_statuses
            .as_mut()
            .unwrap()[0]
            .state = Some(ContainerState {
            terminated: Some(ContainerStateTerminated {
                exit_code: 0,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(!has_issues(&done));
        let mut crash = pod(Some("Running"), true);
        crash
            .status
            .as_mut()
            .unwrap()
            .container_statuses
            .as_mut()
            .unwrap()[0]
            .state = Some(ContainerState {
            waiting: Some(ContainerStateWaiting {
                reason: Some("CrashLoopBackOff".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(has_issues(&crash));
    }

    #[test]
    fn pod_row_sums_resources_and_owner() {
        let mut p = pod(Some("Running"), true);
        let mut req = BTreeMap::new();
        req.insert("cpu".to_owned(), Quantity("250m".into()));
        req.insert("memory".to_owned(), Quantity("64Mi".into()));
        let spec = p.spec.as_mut().unwrap();
        spec.containers[0].resources = Some(k8s_openapi::api::core::v1::ResourceRequirements {
            requests: Some(req.clone()),
            ..Default::default()
        });
        spec.containers.push(Container {
            name: "b".into(),
            resources: Some(k8s_openapi::api::core::v1::ResourceRequirements {
                requests: Some(req.clone()),
                limits: Some(req),
                ..Default::default()
            }),
            ..Default::default()
        });
        p.metadata.owner_references = Some(vec![
            k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
                uid: "00000000-0000-0000-0000-000000000009".into(),
                controller: Some(true),
                ..Default::default()
            },
        ]);
        let row = OvPod::from_object(p, &mut Interner::default()).unwrap();
        assert_eq!(
            row.requests,
            Resources {
                cpu_m: 500,
                mem_kib: 131_072
            }
        );
        assert_eq!(
            row.limits,
            Resources {
                cpu_m: 250,
                mem_kib: 65_536
            }
        );
        assert_eq!(row.owner, Some(Uid::Uuid(9)));
        assert_eq!(row.phase, Phase::Running);
    }

    fn node(labels: &[(&str, &str)], conditions: &[(&str, &str)]) -> Node {
        Node {
            metadata: ObjectMeta {
                uid: Some("n1".into()),
                name: Some("n1".into()),
                labels: Some(
                    labels
                        .iter()
                        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                        .collect(),
                ),
                ..Default::default()
            },
            status: Some(NodeStatus {
                conditions: Some(
                    conditions
                        .iter()
                        .map(|(t, s)| NodeCondition {
                            type_: (*t).into(),
                            status: (*s).into(),
                            message: Some(format!("{t} is {s}")),
                            ..Default::default()
                        })
                        .collect(),
                ),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn node_roles_and_warnings() {
        let mut s = Interner::default();
        let n = OvNode::from_object(
            node(
                &[("node-role.kubernetes.io/control-plane", "")],
                &[
                    ("Ready", "True"),
                    ("DiskPressure", "True"),
                    ("EtcdIsVoter", "True"),
                ],
            ),
            &mut s,
        )
        .unwrap();
        assert!(n.master);
        assert_eq!(&*n.warnings, [Box::from("DiskPressure is True")]);
        let n = OvNode::from_object(
            node(&[("kubernetes.io/role", "worker")], &[("Ready", "Unknown")]),
            &mut s,
        )
        .unwrap();
        assert!(!n.master);
        assert_eq!(&*n.warnings, [Box::from("Ready is Unknown")]);
        let n = OvNode::from_object(node(&[("node-role.kubernetes.io/master", "")], &[]), &mut s)
            .unwrap();
        assert!(n.master);
    }
}
