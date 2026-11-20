//! Cluster rows: Nodes and Namespaces (cluster-scoped), and Events.

use std::sync::Arc;

use k8s_openapi::api::core::v1::{Event, Namespace, Node};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;

use super::{Row, Uid, created, name, namespace, sat_u32, secs};
use crate::backend::metrics::{Usage, cpu_millis, mem_kib};
use crate::backend::store::intern::Interner;

/// Label prefix kubeadm and most distributions use for node roles.
const ROLE_PREFIX: &str = "node-role.kubernetes.io/";

#[derive(Clone, Debug)]
pub struct NodeRow {
    pub uid: Uid,
    pub name: Box<str>,
    /// `Ready` or `NotReady`, plus `,SchedulingDisabled` if cordoned.
    pub status: Arc<str>,
    /// Comma-joined roles, empty if none.
    pub roles: Arc<str>,
    pub version: Arc<str>,
    pub internal_ip: Option<Box<str>>,
    pub created: i64,
    /// Allocatable CPU and memory, for usage percentages; 0 if unknown.
    pub allocatable: Usage,
}

impl Row for NodeRow {
    type Object = Node;

    fn from_object(n: Node, strings: &mut Interner) -> Option<Self> {
        let meta = &n.metadata;
        let st = n.status.as_ref();
        let ready = st
            .and_then(|s| s.conditions.as_deref())
            .unwrap_or_default()
            .iter()
            .any(|c| c.type_ == "Ready" && c.status == "True");
        let mut status = String::from(if ready { "Ready" } else { "NotReady" });
        if n.spec.as_ref().and_then(|s| s.unschedulable) == Some(true) {
            status.push_str(",SchedulingDisabled");
        }
        let labels = meta.labels.as_ref();
        let mut roles: Vec<&str> = labels
            .into_iter()
            .flatten()
            .filter_map(|(k, _)| k.strip_prefix(ROLE_PREFIX))
            .filter(|r| !r.is_empty())
            .collect();
        if let Some(r) = labels.and_then(|l| l.get("kubernetes.io/role")) {
            roles.push(r);
        }
        roles.sort_unstable();
        roles.dedup();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            status: strings.intern(&status),
            roles: strings.intern(&roles.join(",")),
            version: strings.intern(
                st.and_then(|s| s.node_info.as_ref())
                    .map_or("", |i| i.kubelet_version.as_str()),
            ),
            internal_ip: st
                .and_then(|s| s.addresses.as_deref())
                .unwrap_or_default()
                .iter()
                .find(|a| a.type_ == "InternalIP")
                .map(|a| a.address.as_str().into()),
            created: created(meta),
            allocatable: st
                .and_then(|s| s.allocatable.as_ref())
                .map(|a| Usage {
                    cpu_m: a.get("cpu").and_then(|q| cpu_millis(&q.0)).unwrap_or(0),
                    mem_kib: a.get("memory").and_then(|q| mem_kib(&q.0)).unwrap_or(0),
                })
                .unwrap_or_default(),
        })
    }
}

row_ids!(NodeRow, cluster);

#[derive(Clone, Debug)]
pub struct NamespaceRow {
    pub uid: Uid,
    pub name: Box<str>,
    /// `Active` or `Terminating`.
    pub status: Arc<str>,
    pub created: i64,
}

impl Row for NamespaceRow {
    type Object = Namespace;

    fn from_object(n: Namespace, strings: &mut Interner) -> Option<Self> {
        let meta = &n.metadata;
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            status: strings.intern(
                n.status
                    .as_ref()
                    .and_then(|s| s.phase.as_deref())
                    .unwrap_or("Active"),
            ),
            created: created(meta),
        })
    }
}

row_ids!(NamespaceRow, cluster);

#[derive(Clone, Debug)]
pub struct CrdRow {
    pub uid: Uid,
    /// `<plural>.<group>`.
    pub name: Box<str>,
    pub group: Arc<str>,
    pub kind: Box<str>,
    /// Served versions, comma-joined; the storage version first.
    pub versions: Box<str>,
    /// `Namespaced` or `Cluster`.
    pub scope: Arc<str>,
    pub created: i64,
}

impl Row for CrdRow {
    type Object = CustomResourceDefinition;

    fn from_object(c: CustomResourceDefinition, strings: &mut Interner) -> Option<Self> {
        let meta = &c.metadata;
        let mut versions: Vec<&_> = c.spec.versions.iter().filter(|v| v.served).collect();
        versions.sort_by_key(|v| !v.storage);
        let versions: Vec<&str> = versions.iter().map(|v| v.name.as_str()).collect();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            group: strings.intern(&c.spec.group),
            kind: c.spec.names.kind.as_str().into(),
            versions: versions.join(",").into(),
            scope: strings.intern(&c.spec.scope),
            created: created(meta),
        })
    }
}

row_ids!(CrdRow, cluster);

#[derive(Clone, Debug)]
pub struct EventRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// `Normal` or `Warning`.
    pub kind: Arc<str>,
    pub reason: Arc<str>,
    /// `Kind/name` of the involved object.
    pub object: Box<str>,
    pub message: Box<str>,
    pub count: u32,
    /// Unix seconds of the last occurrence, 0 if unknown.
    pub last_seen: i64,
    pub created: i64,
}

impl Row for EventRow {
    type Object = Event;

    fn from_object(e: Event, strings: &mut Interner) -> Option<Self> {
        let meta = &e.metadata;
        let obj = &e.involved_object;
        let last_seen = [
            secs(e.last_timestamp.as_ref()),
            e.event_time.as_ref().map_or(0, |t| t.0.as_second()),
            secs(e.first_timestamp.as_ref()),
            created(meta),
        ]
        .into_iter()
        .find(|&s| s != 0)
        .unwrap_or(0);
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            kind: strings.intern(e.type_.as_deref().unwrap_or("Normal")),
            reason: strings.intern(e.reason.as_deref().unwrap_or_default()),
            object: format!(
                "{}/{}",
                obj.kind.as_deref().unwrap_or_default(),
                obj.name.as_deref().unwrap_or_default()
            )
            .into(),
            message: e.message.as_deref().unwrap_or_default().trim().into(),
            count: e.count.map_or(1, sat_u32),
            last_seen,
            created: created(meta),
        })
    }
}

row_ids!(EventRow);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::RowKey;
    use k8s_openapi::api::core::v1::{
        NodeAddress, NodeCondition, NodeSpec, NodeStatus, NodeSystemInfo, ObjectReference,
    };
    use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, ObjectMeta};
    use k8s_openapi::jiff::Timestamp;
    use std::collections::BTreeMap;

    fn meta(name: &str) -> ObjectMeta {
        ObjectMeta {
            name: Some(name.to_owned()),
            uid: Some("u".to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn node_status_roles_and_ip() {
        let node = Node {
            metadata: ObjectMeta {
                labels: Some(BTreeMap::from([
                    (format!("{ROLE_PREFIX}control-plane"), String::new()),
                    (format!("{ROLE_PREFIX}worker"), String::new()),
                    ("kubernetes.io/os".to_owned(), "linux".to_owned()),
                ])),
                ..meta("n1")
            },
            spec: Some(NodeSpec {
                unschedulable: Some(true),
                ..Default::default()
            }),
            status: Some(NodeStatus {
                conditions: Some(vec![NodeCondition {
                    type_: "Ready".to_owned(),
                    status: "True".to_owned(),
                    ..Default::default()
                }]),
                addresses: Some(vec![
                    NodeAddress {
                        type_: "Hostname".to_owned(),
                        address: "n1".to_owned(),
                    },
                    NodeAddress {
                        type_: "InternalIP".to_owned(),
                        address: "10.0.0.7".to_owned(),
                    },
                ]),
                node_info: Some(NodeSystemInfo {
                    kubelet_version: "v1.31.2".to_owned(),
                    ..Default::default()
                }),
                allocatable: Some(BTreeMap::from([
                    ("cpu".to_owned(), Quantity("3800m".to_owned())),
                    ("memory".to_owned(), Quantity("8Gi".to_owned())),
                ])),
                ..Default::default()
            }),
        };
        let row = NodeRow::from_object(node, &mut Interner::default()).unwrap();
        assert_eq!(&*row.status, "Ready,SchedulingDisabled");
        assert_eq!(&*row.roles, "control-plane,worker");
        assert_eq!(&*row.version, "v1.31.2");
        assert_eq!(row.internal_ip.as_deref(), Some("10.0.0.7"));
        assert_eq!(row.namespace(), "");
        assert_eq!(
            row.allocatable,
            Usage {
                cpu_m: 3800,
                mem_kib: 8 * 1024 * 1024
            }
        );
    }

    #[test]
    fn node_without_status_is_not_ready() {
        let row = NodeRow::from_object(
            Node {
                metadata: meta("n"),
                ..Default::default()
            },
            &mut Interner::default(),
        )
        .unwrap();
        assert_eq!(&*row.status, "NotReady");
        assert_eq!(&*row.roles, "");
    }

    #[test]
    fn event_object_and_last_seen_fallback() {
        let e = Event {
            metadata: meta("pod-a.17f"),
            involved_object: ObjectReference {
                kind: Some("Pod".to_owned()),
                name: Some("pod-a".to_owned()),
                ..Default::default()
            },
            type_: Some("Warning".to_owned()),
            reason: Some("BackOff".to_owned()),
            message: Some("Back-off restarting\n".to_owned()),
            event_time: Some(MicroTime(Timestamp::from_second(500).unwrap())),
            ..Default::default()
        };
        let row = EventRow::from_object(e, &mut Interner::default()).unwrap();
        assert_eq!(&*row.object, "Pod/pod-a");
        assert_eq!(&*row.message, "Back-off restarting");
        assert_eq!((row.count, row.last_seen), (1, 500));
        assert_eq!(&*row.kind, "Warning");
    }
}
