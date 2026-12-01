//! Compact row types holding only the columns the UI displays.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::serde::Serialize;
use k8s_openapi::serde::de::DeserializeOwned;
use k8s_openapi::serde_json::Value;
use k8s_openapi::{ClusterResourceScope, NamespaceResourceScope};
use kube::{Api, Client, Resource};

use super::intern::Interner;
use super::table_watch::TableConv;

/// [`RowKey`] for a row type whose fields are named `uid`, `name` and
/// `namespace`. `cluster` rows have no namespace field.
macro_rules! row_ids {
    ($ty:ty) => {
        impl $crate::backend::store::rows::RowKey for $ty {
            fn uid(&self) -> &$crate::backend::store::Uid {
                &self.uid
            }
            fn name(&self) -> &str {
                &self.name
            }
            fn namespace(&self) -> &str {
                &self.namespace
            }
        }
    };
    ($ty:ty, cluster) => {
        impl $crate::backend::store::rows::RowKey for $ty {
            fn uid(&self) -> &$crate::backend::store::Uid {
                &self.uid
            }
            fn name(&self) -> &str {
                &self.name
            }
            fn namespace(&self) -> &str {
                ""
            }
        }
    };
}

mod cluster;
mod config;
mod dynamic;
mod network;
pub mod overview;
mod pod_limits;
mod storage;
mod workloads;

pub use cluster::{CrdRow, EventRow, NamespaceRow, NodeRow};
pub use config::{ConfigMapRow, HpaRow, ResourceQuotaRow, SecretRow};
pub use dynamic::{
    Cell, ColType, DynamicRow, PrinterColumn, printer_columns, table_columns, table_row_ids,
};
pub use network::{EndpointSliceRow, IngressRow, NetworkPolicyRow, ServiceRow};
pub use pod_limits::PodLimitsRow;
pub use storage::{PvRow, PvcRow, StorageClassRow};
pub use workloads::{
    CronJobRow, DaemonSetRow, DeploymentRow, JobRow, ReplicaSetRow, StatefulSetRow,
};

/// Object uid. Kubernetes uids are UUIDs, stored as 16 bytes; anything else
/// falls back to the string.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Uid {
    Uuid(u128),
    Other(Box<str>),
}

impl Uid {
    pub fn parse(s: &str) -> Self {
        let hex: String = s.chars().filter(|c| *c != '-').collect();
        match u128::from_str_radix(&hex, 16) {
            Ok(n) if hex.len() == 32 => Self::Uuid(n),
            _ => Self::Other(s.into()),
        }
    }

    pub(super) fn from_meta(meta: &ObjectMeta) -> Option<Self> {
        meta.uid.as_deref().map(Self::parse)
    }
}

impl fmt::Debug for Uid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uuid(n) => write!(f, "{n:032x}"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

/// How to build an [`Api`] for a resource scope. Implemented on the scope
/// types themselves, so cluster and namespaced kinds share one code path.
pub trait ScopeApi {
    const NAMESPACED: bool;

    /// An `Api` for `ns`; `None` (or a cluster-scoped kind) means all.
    fn api<K>(client: Client, ns: Option<&str>) -> Api<K>
    where
        K: Resource<DynamicType = (), Scope = Self>;
}

impl ScopeApi for NamespaceResourceScope {
    const NAMESPACED: bool = true;

    fn api<K>(client: Client, ns: Option<&str>) -> Api<K>
    where
        K: Resource<DynamicType = (), Scope = Self>,
    {
        match ns.filter(|ns| !ns.is_empty()) {
            Some(ns) => Api::namespaced(client, ns),
            None => Api::all(client),
        }
    }
}

impl ScopeApi for ClusterResourceScope {
    const NAMESPACED: bool = false;

    fn api<K>(client: Client, _: Option<&str>) -> Api<K>
    where
        K: Resource<DynamicType = (), Scope = Self>,
    {
        Api::all(client)
    }
}

/// The object type behind a row, of either scope.
pub trait Object:
    Resource<DynamicType = (), Scope: ScopeApi>
    + Clone
    + DeserializeOwned
    + Serialize
    + fmt::Debug
    + Send
    + Sync
    + 'static
{
}

impl<K> Object for K where
    K: Resource<DynamicType = (), Scope: ScopeApi>
        + Clone
        + DeserializeOwned
        + Serialize
        + fmt::Debug
        + Send
        + Sync
        + 'static
{
}

/// An `Api` for `K` in `ns` (ignored for cluster-scoped kinds).
pub fn api<K: Object>(client: Client, ns: Option<&str>) -> Api<K> {
    <K::Scope as ScopeApi>::api(client, ns)
}

/// Whether `K` is namespaced.
pub const fn namespaced<K: Object>() -> bool {
    <K::Scope as ScopeApi>::NAMESPACED
}

/// `namespace/name`, or just `name` for a cluster-scoped object.
pub fn qualified(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_owned()
    } else {
        format!("{namespace}/{name}")
    }
}

/// Identity of a stored row: all the store and the table need of any row.
pub trait RowKey: Send + Sized + 'static {
    fn uid(&self) -> &Uid;
    fn name(&self) -> &str;
    /// Empty for cluster-scoped kinds.
    fn namespace(&self) -> &str;
}

/// Builds the converter of a [`Row`] from server-side Tables.
pub type TableConvFactory<R> = fn() -> Box<dyn TableConv<R>>;

/// A compact projection of a typed Kubernetes object.
pub trait Row: RowKey {
    type Object: Object;

    /// Consume `obj`, keeping only displayed fields. `None` if it has no uid.
    fn from_object(obj: Self::Object, strings: &mut Interner) -> Option<Self>;

    /// Builds a converter from server-side Tables, for kinds whose displayed fields they
    /// carry. The API server then sends a few cells and the metadata of each object, not
    /// the whole object, which is much smaller for pods.
    const TABLE: Option<TableConvFactory<Self>> = None;
}

/// Unix seconds of the object's creation, 0 if unknown.
pub(super) fn created(meta: &ObjectMeta) -> i64 {
    meta.creation_timestamp
        .as_ref()
        .map_or(0, |t| t.0.as_second())
}

/// The object's name.
pub(super) fn name(meta: &ObjectMeta) -> Box<str> {
    meta.name.as_deref().unwrap_or_default().into()
}

/// The object's namespace, interned.
pub(super) fn namespace(meta: &ObjectMeta, strings: &mut Interner) -> Arc<str> {
    strings.intern(meta.namespace.as_deref().unwrap_or_default())
}

/// Unix seconds of an optional timestamp, 0 if absent.
pub(super) fn secs(t: Option<&k8s_openapi::apimachinery::pkg::apis::meta::v1::Time>) -> i64 {
    t.map_or(0, |t| t.0.as_second())
}

/// Kind of the controlling owner (`ReplicaSet`, `CronJob`, …), interned.
pub(super) fn owner_kind(meta: &ObjectMeta, strings: &mut Interner) -> Option<Arc<str>> {
    meta.owner_references
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|o| o.controller == Some(true))
        .map(|o| strings.intern(&o.kind))
}

pub(super) fn sat_u32(n: i32) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

pub(super) fn sat_u16(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

#[derive(Clone, Debug)]
pub struct PodRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub node: Option<Arc<str>>,
    /// kubectl-style status: Terminating, a container waiting reason
    /// (`CrashLoopBackOff`, …), the pod reason, or the phase.
    pub status: Arc<str>,
    pub ready: u16,
    pub containers: u16,
    pub restarts: u32,
    pub created: i64,
    pub ip: Option<IpAddr>,
    /// Kind of the controlling owner (`ReplicaSet`, `StatefulSet`, …).
    pub owner_kind: Option<Arc<str>>,
}

impl Row for PodRow {
    type Object = Pod;

    const TABLE: Option<TableConvFactory<Self>> = Some(|| Box::<PodTable>::default());

    fn from_object(pod: Pod, strings: &mut Interner) -> Option<Self> {
        let meta = &pod.metadata;
        let uid = Uid::from_meta(meta)?;
        let status = pod.status.as_ref();
        let statuses = status
            .and_then(|s| s.container_statuses.as_deref())
            .unwrap_or_default();
        let waiting = statuses
            .iter()
            .find_map(|c| c.state.as_ref()?.waiting.as_ref()?.reason.as_deref());
        let status_text = if meta.deletion_timestamp.is_some() {
            "Terminating"
        } else {
            waiting
                .or_else(|| status.and_then(|s| s.reason.as_deref()))
                .or_else(|| status.and_then(|s| s.phase.as_deref()))
                .unwrap_or("Unknown")
        };
        let containers = pod
            .spec
            .as_ref()
            .map_or(statuses.len(), |s| s.containers.len());
        Some(Self {
            uid,
            name: name(meta),
            namespace: namespace(meta, strings),
            node: pod
                .spec
                .as_ref()
                .and_then(|s| s.node_name.as_deref())
                .map(|n| strings.intern(n)),
            status: strings.intern(status_text),
            ready: sat_u16(statuses.iter().filter(|c| c.ready).count()),
            containers: sat_u16(containers),
            restarts: statuses.iter().map(|c| sat_u32(c.restart_count)).sum(),
            created: created(meta),
            ip: status
                .and_then(|s| s.pod_ip.as_deref())
                .and_then(|ip| ip.parse().ok()),
            owner_kind: owner_kind(meta, strings),
        })
    }
}

row_ids!(PodRow);

/// Positions of the cells of a pod Table that [`PodRow`] shows.
#[derive(Clone, Copy)]
struct PodCols {
    ready: usize,
    status: usize,
    restarts: usize,
    ip: usize,
    node: usize,
}

impl PodCols {
    /// kubectl's order, for a Table whose column definitions were not seen.
    const STANDARD: Self = Self {
        ready: 1,
        status: 2,
        restarts: 3,
        ip: 5,
        node: 6,
    };

    fn parse(defs: &[Value]) -> Self {
        let find = |name: &str, default: usize| {
            defs.iter()
                .position(|d| d.get("name").and_then(Value::as_str) == Some(name))
                .unwrap_or(default)
        };
        let d = Self::STANDARD;
        Self {
            ready: find("Ready", d.ready),
            status: find("Status", d.status),
            restarts: find("Restarts", d.restarts),
            ip: find("IP", d.ip),
            node: find("Node", d.node),
        }
    }
}

/// [`PodRow`]s from the rows of a pod Table: its cells and the metadata of the pod.
pub struct PodTable(PodCols);

impl Default for PodTable {
    fn default() -> Self {
        Self(PodCols::STANDARD)
    }
}

impl TableConv<PodRow> for PodTable {
    fn table(&mut self, table: &Value) {
        if let Some(defs) = table.get("columnDefinitions").and_then(Value::as_array) {
            self.0 = PodCols::parse(defs);
        }
    }

    fn row(&mut self, row: &Value, strings: &mut Interner) -> Option<PodRow> {
        use k8s_openapi::serde::Deserialize as _;
        let meta = ObjectMeta::deserialize(row.get("object")?.get("metadata")?).ok()?;
        let cells = row.get("cells").and_then(Value::as_array)?;
        let text = |i: usize| cells.get(i).and_then(Value::as_str);
        let (ready, containers) = text(self.0.ready)
            .and_then(|r| r.split_once('/'))
            .map_or((0, 0), |(r, c)| {
                (r.parse().unwrap_or(0), c.parse().unwrap_or(0))
            });
        // `3` or, with the time of the last one, `3 (5m ago)`.
        let restarts = cells.get(self.0.restarts).map_or(0, |v| {
            v.as_u64()
                .or_else(|| {
                    v.as_str()
                        .and_then(|s| s.split(' ').next())
                        .and_then(|n| n.parse().ok())
                })
                .unwrap_or(0)
        });
        Some(PodRow {
            uid: Uid::from_meta(&meta)?,
            name: name(&meta),
            namespace: namespace(&meta, strings),
            node: text(self.0.node)
                .filter(|n| *n != "<none>")
                .map(|n| strings.intern(n)),
            status: strings.intern(text(self.0.status).unwrap_or("Unknown")),
            ready,
            containers,
            restarts: u32::try_from(restarts).unwrap_or(u32::MAX),
            created: created(&meta),
            ip: text(self.0.ip).and_then(|ip| ip.parse().ok()),
            owner_kind: owner_kind(&meta, strings),
        })
    }
}

#[cfg(test)]
pub mod test_support {
    use super::*;
    use k8s_openapi::api::core::v1::{
        Container, ContainerState, ContainerStateWaiting, ContainerStatus, PodSpec, PodStatus,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ManagedFieldsEntry, OwnerReference};
    use std::collections::BTreeMap;

    pub fn pod_row(n: u128, name: &str) -> PodRow {
        PodRow {
            uid: Uid::Uuid(n),
            name: name.into(),
            namespace: "default".into(),
            node: None,
            status: "Running".into(),
            ready: 1,
            containers: 1,
            restarts: 0,
            created: 0,
            ip: None,
            owner_kind: None,
        }
    }

    /// A pod shaped like a real one: managed fields, big annotations, two containers.
    pub fn fat_pod(i: usize, namespaces: usize, nodes: usize) -> Pod {
        let mut annotations = BTreeMap::new();
        annotations.insert(
            "kubectl.kubernetes.io/last-applied-configuration".to_owned(),
            "x".repeat(2048),
        );
        annotations.insert("prometheus.io/scrape".to_owned(), "true".to_owned());
        let container = |name: &str| Container {
            name: name.to_owned(),
            image: Some(format!("registry.example.com/team/{name}:1.2.3")),
            args: Some(vec!["--flag".to_owned(); 8]),
            ..Default::default()
        };
        let status = |name: &str, ready| ContainerStatus {
            name: name.to_owned(),
            ready,
            restart_count: 3,
            image: format!("registry.example.com/team/{name}:1.2.3"),
            image_id: "sha256:".to_owned() + &"a".repeat(64),
            state: Some(ContainerState {
                waiting: (!ready).then(|| ContainerStateWaiting {
                    reason: Some("CrashLoopBackOff".to_owned()),
                    message: Some("back-off restarting".to_owned()),
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        Pod {
            metadata: ObjectMeta {
                name: Some(format!("app-{i}-7d9f8c6b5-x2k4p")),
                namespace: Some(format!("ns-{}", i % namespaces)),
                uid: Some(format!("00000000-0000-0000-0000-{i:012x}")),
                annotations: Some(annotations),
                labels: Some(BTreeMap::from([
                    ("app".to_owned(), format!("app-{i}")),
                    ("pod-template-hash".to_owned(), "7d9f8c6b5".to_owned()),
                ])),
                managed_fields: Some(vec![
                    ManagedFieldsEntry {
                        manager: Some("kube-controller-manager".to_owned()),
                        operation: Some("Update".to_owned()),
                        api_version: Some("v1".to_owned()),
                        ..Default::default()
                    };
                    4
                ]),
                owner_references: Some(vec![OwnerReference {
                    api_version: "apps/v1".to_owned(),
                    kind: "ReplicaSet".to_owned(),
                    name: format!("app-{i}-7d9f8c6b5"),
                    uid: "owner".to_owned(),
                    controller: Some(true),
                    ..Default::default()
                }]),
                ..Default::default()
            },
            spec: Some(PodSpec {
                containers: vec![container("app"), container("sidecar")],
                node_name: Some(format!("node-{}", i % nodes)),
                ..Default::default()
            }),
            status: Some(PodStatus {
                phase: Some("Running".to_owned()),
                pod_ip: Some("10.0.0.1".to_owned()),
                container_statuses: Some(vec![
                    status("app", true),
                    status("sidecar", !i.is_multiple_of(7)),
                ]),
                ..Default::default()
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::fat_pod;
    use super::*;

    #[test]
    fn uid_parses_uuid_and_falls_back() {
        let u = Uid::parse("0f8b3c2a-1d4e-4f5a-9b6c-7d8e9fa0b1c2");
        assert!(matches!(u, Uid::Uuid(_)));
        assert_eq!(format!("{u:?}"), "0f8b3c2a1d4e4f5a9b6c7d8e9fa0b1c2");
        assert_eq!(Uid::parse("abc"), Uid::Other("abc".into()));
    }

    #[test]
    fn pod_table_rows_become_pod_rows() {
        use k8s_openapi::serde_json::json;
        let table = json!({
            "kind": "Table",
            "columnDefinitions": [
                {"name": "Name"}, {"name": "Ready"}, {"name": "Status"}, {"name": "Restarts"},
                {"name": "Age"}, {"name": "IP"}, {"name": "Node"}
            ],
        });
        let row = |restarts: Value, node: &str| {
            json!({
                "cells": ["web-1", "1/2", "CrashLoopBackOff", restarts, "5d", "10.0.0.7", node],
                "object": {"metadata": {
                    "name": "web-1", "namespace": "shop",
                    "uid": "0f8b3c2a-1d4e-4f5a-9b6c-7d8e9fa0b1c2",
                    "creationTimestamp": "2024-01-01T00:00:00Z",
                    "ownerReferences": [{
                        "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web",
                        "uid": "x", "controller": true
                    }],
                }},
            })
        };
        let mut conv = PodTable::default();
        let mut s = Interner::default();
        conv.table(&table);
        let r = conv
            .row(&row(json!("3 (5m ago)"), "node-a"), &mut s)
            .unwrap();
        assert_eq!(
            (&*r.name, &*r.namespace, &*r.status),
            ("web-1", "shop", "CrashLoopBackOff")
        );
        assert_eq!((r.ready, r.containers, r.restarts), (1, 2, 3));
        assert_eq!(r.node.as_deref(), Some("node-a"));
        assert_eq!(r.ip, Some("10.0.0.7".parse().unwrap()));
        assert_eq!(r.created, 1_704_067_200);
        assert_eq!(r.owner_kind.as_deref(), Some("ReplicaSet"));

        let r = conv.row(&row(json!(0), "<none>"), &mut s).unwrap();
        assert_eq!((r.restarts, r.node), (0, None));
    }

    #[test]
    fn pod_row_keeps_displayed_fields() {
        let mut s = Interner::default();
        let row = PodRow::from_object(fat_pod(7, 3, 2), &mut s).unwrap();
        assert_eq!(&*row.name, "app-7-7d9f8c6b5-x2k4p");
        assert_eq!(&*row.namespace, "ns-1");
        assert_eq!(row.node.as_deref(), Some("node-1"));
        assert_eq!(&*row.status, "CrashLoopBackOff");
        assert_eq!((row.ready, row.containers, row.restarts), (1, 2, 6));
        assert_eq!(row.ip, Some("10.0.0.1".parse().unwrap()));
        assert_eq!(row.owner_kind.as_deref(), Some("ReplicaSet"));
        assert!(matches!(row.uid, Uid::Uuid(7)));

        let healthy = PodRow::from_object(fat_pod(1, 3, 2), &mut s).unwrap();
        assert_eq!(&*healthy.status, "Running");
        assert!(Arc::ptr_eq(&healthy.node.unwrap(), &row.node.unwrap()));
    }

    #[test]
    fn terminating_wins() {
        let mut pod = fat_pod(1, 1, 1);
        pod.metadata.deletion_timestamp =
            Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
                k8s_openapi::jiff::Timestamp::UNIX_EPOCH,
            ));
        let row = PodRow::from_object(pod, &mut Interner::default()).unwrap();
        assert_eq!(&*row.status, "Terminating");
    }

    #[test]
    fn pod_without_uid_is_skipped() {
        let mut pod = fat_pod(1, 1, 1);
        pod.metadata.uid = None;
        assert!(PodRow::from_object(pod, &mut Interner::default()).is_none());
    }
}
