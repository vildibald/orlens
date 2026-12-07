//! Memory-lean resource store.
//!
//! Watchers convert full Kubernetes objects into compact rows on the tokio
//! thread, so `managedFields`, annotations and specs are dropped before
//! anything crosses into the UI. Rows live in an insertion-ordered
//! `IndexMap<Uid, Row>`; the full object is fetched on demand only.

#[cfg(test)]
mod bench;
pub mod demo;
pub mod details;
pub mod intern;
pub mod rows;
pub mod table;
pub mod table_watch;
pub mod watch;

pub use rows::{
    ConfigMapRow, CrdRow, CronJobRow, DaemonSetRow, DeploymentRow, DynamicRow, EndpointSliceRow,
    EventRow, HpaRow, IngressRow, JobRow, NamespaceRow, NetworkPolicyRow, NodeRow, PodLimitsRow,
    PodRow, PvRow, PvcRow, ReplicaSetRow, ResourceQuotaRow, Row, RowKey, SecretRow, ServiceRow,
    StatefulSetRow, StorageClassRow, Uid,
};
pub use table::RowStore;
pub use watch::{Selectors, filter_rows, watch_dynamic, watch_rows, watch_rows_with};
