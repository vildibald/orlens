//! Storage rows: persistent volume claims, persistent volumes and storage
//! classes.

use std::collections::BTreeMap;
use std::sync::Arc;

use k8s_openapi::api::core::v1::{PersistentVolume, PersistentVolumeClaim};
use k8s_openapi::api::storage::v1::StorageClass;
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;

use super::{Row, Uid, created, name, namespace};
use crate::backend::store::intern::Interner;

/// kubectl's short access modes: `RWO,ROX`.
fn access_modes(modes: Option<&[String]>) -> String {
    modes
        .unwrap_or_default()
        .iter()
        .map(|m| match m.as_str() {
            "ReadWriteOnce" => "RWO",
            "ReadOnlyMany" => "ROX",
            "ReadWriteMany" => "RWX",
            "ReadWriteOncePod" => "RWOP",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn storage(capacity: Option<&BTreeMap<String, Quantity>>) -> Option<Box<str>> {
    capacity?.get("storage").map(|q| q.0.as_str().into())
}

#[derive(Clone, Debug)]
pub struct PvcRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// `Pending`, `Bound` or `Lost`.
    pub status: Arc<str>,
    pub volume: Option<Box<str>>,
    pub capacity: Option<Box<str>>,
    pub access_modes: Arc<str>,
    pub storage_class: Option<Arc<str>>,
    pub created: i64,
}

impl Row for PvcRow {
    type Object = PersistentVolumeClaim;

    fn from_object(p: PersistentVolumeClaim, strings: &mut Interner) -> Option<Self> {
        let meta = &p.metadata;
        let spec = p.spec.as_ref();
        let st = p.status.as_ref();
        let status = if meta.deletion_timestamp.is_some() {
            "Terminating"
        } else {
            st.and_then(|s| s.phase.as_deref()).unwrap_or("Pending")
        };
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            status: strings.intern(status),
            volume: spec.and_then(|s| s.volume_name.as_deref()).map(Into::into),
            capacity: storage(st.and_then(|s| s.capacity.as_ref())),
            access_modes: strings.intern(&access_modes(
                st.and_then(|s| s.access_modes.as_deref())
                    .or_else(|| spec.and_then(|s| s.access_modes.as_deref())),
            )),
            storage_class: spec
                .and_then(|s| s.storage_class_name.as_deref())
                .map(|c| strings.intern(c)),
            created: created(meta),
        })
    }
}

row_ids!(PvcRow);

#[derive(Clone, Debug)]
pub struct PvRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub capacity: Option<Box<str>>,
    pub access_modes: Arc<str>,
    pub reclaim_policy: Option<Arc<str>>,
    /// `Available`, `Bound`, `Released`, `Failed` or `Pending`.
    pub status: Arc<str>,
    /// `namespace/name` of the bound claim.
    pub claim: Option<Box<str>>,
    pub storage_class: Option<Arc<str>>,
    pub created: i64,
}

impl Row for PvRow {
    type Object = PersistentVolume;

    fn from_object(p: PersistentVolume, strings: &mut Interner) -> Option<Self> {
        let meta = &p.metadata;
        let spec = p.spec.as_ref();
        let status = if meta.deletion_timestamp.is_some() {
            "Terminating"
        } else {
            p.status
                .as_ref()
                .and_then(|s| s.phase.as_deref())
                .unwrap_or("Pending")
        };
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            capacity: storage(spec.and_then(|s| s.capacity.as_ref())),
            access_modes: strings
                .intern(&access_modes(spec.and_then(|s| s.access_modes.as_deref()))),
            reclaim_policy: spec
                .and_then(|s| s.persistent_volume_reclaim_policy.as_deref())
                .map(|r| strings.intern(r)),
            status: strings.intern(status),
            claim: spec.and_then(|s| s.claim_ref.as_ref()).map(|c| {
                super::qualified(
                    c.namespace.as_deref().unwrap_or_default(),
                    c.name.as_deref().unwrap_or_default(),
                )
                .into()
            }),
            storage_class: spec
                .and_then(|s| s.storage_class_name.as_deref())
                .map(|c| strings.intern(c)),
            created: created(meta),
        })
    }
}

row_ids!(PvRow, cluster);

/// Marks the cluster's default storage class.
const DEFAULT_CLASS: &str = "storageclass.kubernetes.io/is-default-class";

#[derive(Clone, Debug)]
pub struct StorageClassRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub provisioner: Arc<str>,
    /// `Delete` (the default) or `Retain`.
    pub reclaim_policy: Arc<str>,
    /// `Immediate` (the default) or `WaitForFirstConsumer`.
    pub binding_mode: Arc<str>,
    pub allow_expansion: bool,
    /// Annotated as the cluster default.
    pub default: bool,
    pub created: i64,
}

impl Row for StorageClassRow {
    type Object = StorageClass;

    fn from_object(s: StorageClass, strings: &mut Interner) -> Option<Self> {
        let meta = &s.metadata;
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            provisioner: strings.intern(&s.provisioner),
            reclaim_policy: strings.intern(s.reclaim_policy.as_deref().unwrap_or("Delete")),
            binding_mode: strings.intern(s.volume_binding_mode.as_deref().unwrap_or("Immediate")),
            allow_expansion: s.allow_volume_expansion.unwrap_or(false),
            default: meta
                .annotations
                .as_ref()
                .and_then(|a| a.get(DEFAULT_CLASS))
                .is_some_and(|v| v == "true"),
            created: created(meta),
        })
    }
}

row_ids!(StorageClassRow, cluster);

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    #[test]
    fn short_access_modes() {
        let modes = ["ReadWriteOnce".to_owned(), "ReadWriteMany".to_owned()];
        assert_eq!(access_modes(Some(&modes)), "RWO,RWX");
        assert_eq!(access_modes(None), "");
    }

    #[test]
    fn storage_class_defaults() {
        let sc = StorageClass {
            metadata: ObjectMeta {
                uid: Some("u".to_owned()),
                annotations: Some([(DEFAULT_CLASS.to_owned(), "true".to_owned())].into()),
                ..Default::default()
            },
            provisioner: "rancher.io/local-path".to_owned(),
            ..Default::default()
        };
        let row = StorageClassRow::from_object(sc, &mut Interner::default()).unwrap();
        assert_eq!(&*row.provisioner, "rancher.io/local-path");
        assert_eq!(&*row.reclaim_policy, "Delete");
        assert_eq!(&*row.binding_mode, "Immediate");
        assert!(!row.allow_expansion);
        assert!(row.default);
    }
}
