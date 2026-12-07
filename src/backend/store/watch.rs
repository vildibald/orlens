//! Turn a kube watcher into a stream of [`RowEvent`]s.

use std::fmt;
use std::sync::Arc;

use futures::{Stream, StreamExt as _, future};
use k8s_openapi::serde::de::DeserializeOwned;
use kube::api::{ApiResource, DynamicObject, ListParams, WatchParams};
use kube::runtime::{WatchStreamExt as _, watcher};
use kube::{Api, Client, Resource};

use super::intern::Interner;
use super::rows::{DynamicRow, PrinterColumn, Row, RowKey, Uid};
use super::table::RowEvent;
use crate::backend::ClientPool;
use crate::backend::clients::until_auth_failure;
use crate::backend::timing;

/// Page size for the initial list; keeps peak memory of a re-list bounded.
const PAGE_SIZE: u32 = 500;

/// Label and field selectors a watch lists by, passed to the API server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Selectors {
    /// Label selector, e.g. `app=web,tier in (a,b)`.
    pub labels: Option<Arc<str>>,
    /// Field selector, e.g. `status.phase=Running`.
    pub fields: Option<Arc<str>>,
}

impl Selectors {
    /// Only field selector `fields`.
    pub fn fields(fields: &str) -> Self {
        Self {
            labels: None,
            fields: Some(fields.into()),
        }
    }

    /// List parameters with these selectors.
    pub fn list_params(&self) -> ListParams {
        let mut lp = ListParams::default();
        if let Some(l) = &self.labels {
            lp = lp.labels(l);
        }
        if let Some(f) = &self.fields {
            lp = lp.fields(f);
        }
        lp
    }

    /// Watch parameters with these selectors.
    pub fn watch_params(&self) -> WatchParams {
        let mut wp = WatchParams::default();
        if let Some(l) = &self.labels {
            wp = wp.labels(l);
        }
        if let Some(f) = &self.fields {
            wp = wp.fields(f);
        }
        wp
    }
}

/// `events` keeping only rows `keep` accepts, by namespace and name, for
/// filters the API server can't apply. Removals pass: the store ignores
/// uids it doesn't hold.
pub fn filter_rows<R: RowKey>(
    events: impl Stream<Item = RowEvent<R>> + Send,
    keep: impl Fn(&str, &str) -> bool + Send + 'static,
) -> impl Stream<Item = RowEvent<R>> + Send {
    let keep_row = move |r: &R| keep(r.namespace(), r.name());
    events.filter_map(move |ev| {
        let out = match ev {
            RowEvent::Reset(mut rows) => {
                rows.retain(&keep_row);
                Some(RowEvent::Reset(rows))
            }
            RowEvent::Page {
                mut rows,
                first,
                last,
            } => {
                rows.retain(&keep_row);
                Some(RowEvent::Page { rows, first, last })
            }
            RowEvent::Upsert(r) => keep_row(&r).then_some(RowEvent::Upsert(r)),
            ev @ (RowEvent::Remove(_) | RowEvent::Error(_)) => Some(ev),
        };
        future::ready(out)
    })
}

/// Watch `R::Object`s in `context` (all namespaces when `namespace` is `None`;
/// ignored for cluster-scoped kinds),
/// converting each object to a row as it arrives. Must be polled on the tokio
/// runtime. Retries with backoff forever; drop the stream to stop.
pub fn watch_rows<R: Row>(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
) -> impl Stream<Item = RowEvent<R>> + Send {
    watch_rows_with(pool, context, namespace, Selectors::default())
}

/// Like [`watch_rows`], listing only objects that match `sel` (e.g. field
/// selector `type=Warning`).
pub fn watch_rows_with<R: Row>(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
    sel: Selectors,
) -> impl Stream<Item = RowEvent<R>> + Send {
    if let Some(make) = R::TABLE {
        let ar = ApiResource::erase::<R::Object>(&());
        let namespaced = super::rows::namespaced::<R::Object>();
        return super::table_watch::watch_conv(pool, context, namespace, ar, namespaced, sel, make)
            .left_stream();
    }
    watch_with(
        pool,
        context,
        move |client| super::rows::api(client, namespace.as_deref()),
        sel,
        R::from_object,
    )
    .right_stream()
}

/// Like [`watch_rows`], for any resource `ar`, projected onto `cols`: as
/// server-side Tables when `cols` are Table cells, else as `DynamicObject`s.
pub fn watch_dynamic(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
    ar: ApiResource,
    namespaced: bool,
    cols: Arc<[PrinterColumn]>,
    sel: Selectors,
) -> impl Stream<Item = RowEvent<DynamicRow>> + Send {
    if cols.iter().any(PrinterColumn::is_table_cell) {
        return super::table_watch::watch_table(
            pool, context, namespace, ar, namespaced, cols, sel,
        )
        .left_stream();
    }
    watch_with(
        pool,
        context,
        move |client| dynamic_api(client, &ar, namespaced, namespace.as_deref()),
        sel,
        move |o, strings| DynamicRow::from_dynamic(&o, &cols, strings),
    )
    .right_stream()
}

/// An `Api` for `ar` in `ns`; `None` (or a cluster-scoped resource) means all.
pub fn dynamic_api(
    client: Client,
    ar: &ApiResource,
    namespaced: bool,
    ns: Option<&str>,
) -> Api<DynamicObject> {
    match ns.filter(|ns| namespaced && !ns.is_empty()) {
        Some(ns) => Api::namespaced_with(client, ns, ar),
        None => Api::all_with(client, ar),
    }
}

/// Watch the `Api` that `api` builds once the client is ready, converting
/// objects with `convert`.
fn watch_with<K, R>(
    pool: ClientPool,
    context: String,
    api: impl Fn(Client) -> Api<K> + Send + 'static,
    sel: Selectors,
    convert: impl FnMut(K, &mut Interner) -> Option<R> + Clone + Send + 'static,
) -> impl Stream<Item = RowEvent<R>> + Send
where
    K: Resource + Clone + DeserializeOwned + fmt::Debug + Send + 'static,
    R: Send + 'static,
{
    crate::backend::stats::counted_watch(pool.resilient(
        context,
        move |client| {
            // `Any` lists from the API server's watch cache instead of a quorum read from etcd.
            let mut cfg = watcher::Config::default()
                .page_size(PAGE_SIZE)
                .list_semantic(watcher::ListSemantic::Any);
            if let Some(labels) = &sel.labels {
                cfg = cfg.labels(labels);
            }
            if let Some(fields) = &sel.fields {
                cfg = cfg.fields(fields);
            }
            let events = until_auth_failure(watcher(api(client), cfg).default_backoff());
            rows(events, convert.clone())
        },
        RowEvent::Error,
    ))
}

/// Convert raw watcher events. The first list goes out in `PAGE_SIZE` slices so the table paints
/// after one round trip; a re-list is buffered into one `Reset` so the table doesn't shrink first.
fn rows<K: Resource, R>(
    events: impl Stream<Item = Result<watcher::Event<K>, watcher::Error>> + Send,
    mut convert: impl FnMut(K, &mut Interner) -> Option<R> + Send,
) -> impl Stream<Item = RowEvent<R>> + Send
where
    R: Send,
{
    let mut strings = Interner::default();
    let mut init: Vec<R> = Vec::new();
    let mut initial = true;
    let mut paged = false;
    let kind = std::any::type_name::<R>();
    let mut started = std::time::Instant::now();
    let mut seen = 0_usize;
    events.filter_map(move |ev| {
        let out = match ev {
            Ok(watcher::Event::Init) => {
                init.clear();
                started = std::time::Instant::now();
                seen = 0;
                None
            }
            Ok(watcher::Event::InitApply(o)) => {
                if seen == 0 {
                    timing::log(format_args!("{kind}: first object"), started);
                }
                seen += 1;
                init.extend(convert(o, &mut strings));
                if initial && init.len() >= PAGE_SIZE as usize {
                    let first = !paged;
                    paged = true;
                    Some(RowEvent::Page {
                        rows: std::mem::take(&mut init),
                        first,
                        last: false,
                    })
                } else {
                    None
                }
            }
            Ok(watcher::Event::InitDone) => {
                timing::log(format_args!("{kind}: list done, {seen} objects"), started);
                let rows = std::mem::take(&mut init);
                let out = if paged {
                    RowEvent::Page {
                        rows,
                        first: false,
                        last: true,
                    }
                } else {
                    RowEvent::Reset(rows)
                };
                initial = false;
                paged = false;
                Some(out)
            }
            Ok(watcher::Event::Apply(o)) => convert(o, &mut strings).map(RowEvent::Upsert),
            Ok(watcher::Event::Delete(o)) => o
                .meta()
                .uid
                .as_deref()
                .map(|u| RowEvent::Remove(Uid::parse(u))),
            Err(e) => Some(RowEvent::Error(e.to_string())),
        };
        future::ready(out)
    })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::future_not_send,
        clippy::too_many_lines,
        clippy::items_after_statements,
        clippy::semicolon_if_nothing_returned,
        clippy::redundant_closure_for_method_calls,
        clippy::default_trait_access,
        clippy::large_futures,
        clippy::needless_pass_by_ref_mut,
        clippy::doc_markdown
    )]
    use super::*;
    use crate::backend::store::rows::test_support::fat_pod;
    use crate::backend::store::rows::{ColType, PodRow};
    use futures::executor::block_on;
    use futures::stream;
    use k8s_openapi::serde_json::json;
    use kube::api::GroupVersionKind;
    use watcher::Event;

    #[test]
    fn a_long_first_list_is_paged_and_a_relist_is_not() {
        let n = PAGE_SIZE as usize;
        let mut evs = vec![Ok(Event::Init)];
        evs.extend((0..=n).map(|i| Ok(Event::InitApply(fat_pod(i, 1, 1)))));
        evs.push(Ok(Event::InitDone));
        evs.push(Ok(Event::Init));
        evs.extend((0..=n).map(|i| Ok(Event::InitApply(fat_pod(i, 1, 1)))));
        evs.push(Ok(Event::InitDone));
        let out: Vec<RowEvent<PodRow>> =
            block_on(rows(stream::iter(evs), PodRow::from_object).collect());
        assert_eq!(out.len(), 3);
        assert!(
            matches!(&out[0], RowEvent::Page { rows, first: true, last: false } if rows.len() == n)
        );
        assert!(
            matches!(&out[1], RowEvent::Page { rows, first: false, last: true } if rows.len() == 1)
        );
        assert!(matches!(&out[2], RowEvent::Reset(v) if v.len() == n + 1));
    }

    #[test]
    fn filter_rows_keeps_passing_rows() {
        let row =
            |i: usize| PodRow::from_object(fat_pod(i, 1, 1), &mut Interner::default()).unwrap();
        let (keep, drop) = (row(1), row(2));
        let (keep_name, keep_uid) = (keep.name().to_owned(), keep.uid.clone());
        let events = stream::iter(vec![
            RowEvent::Reset(vec![row(1), row(2)]),
            RowEvent::Page {
                rows: vec![row(2)],
                first: true,
                last: false,
            },
            RowEvent::Upsert(drop),
            RowEvent::Upsert(keep),
            RowEvent::Remove(Uid::Uuid(2)),
            RowEvent::Error("x".into()),
        ]);
        let name = keep_name.clone();
        let out: Vec<RowEvent<PodRow>> =
            block_on(filter_rows(events, move |_, n| n == name).collect());
        assert_eq!(out.len(), 5);
        assert!(matches!(&out[0], RowEvent::Reset(v) if v.len() == 1 && v[0].name() == keep_name));
        assert!(matches!(&out[1], RowEvent::Page { rows, first: true, .. } if rows.is_empty()));
        assert!(matches!(&out[2], RowEvent::Upsert(r) if r.uid == keep_uid));
        assert!(matches!(&out[3], RowEvent::Remove(Uid::Uuid(2))));
        assert!(matches!(&out[4], RowEvent::Error(_)));
    }

    #[test]
    fn initial_list_becomes_one_reset() {
        let events = stream::iter(vec![
            Ok(Event::Init),
            Ok(Event::InitApply(fat_pod(1, 1, 1))),
            Ok(Event::InitApply(fat_pod(2, 1, 1))),
            Ok(Event::InitDone),
            Ok(Event::Apply(fat_pod(3, 1, 1))),
            Ok(Event::Delete(fat_pod(1, 1, 1))),
            Ok(Event::Init),
            Ok(Event::InitApply(fat_pod(9, 1, 1))),
            Ok(Event::InitDone),
        ]);
        let out: Vec<RowEvent<PodRow>> = block_on(rows(events, PodRow::from_object).collect());
        assert_eq!(out.len(), 4);
        assert!(matches!(&out[0], RowEvent::Reset(v) if v.len() == 2));
        assert!(matches!(&out[1], RowEvent::Upsert(r) if r.uid == Uid::Uuid(3)));
        assert!(matches!(&out[2], RowEvent::Remove(Uid::Uuid(1))));
        assert!(matches!(&out[3], RowEvent::Reset(v) if v.len() == 1));
    }

    #[test]
    fn dynamic_objects_become_rows() {
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("example.com", "v1", "Widget"),
            "widgets",
        );
        let widget = |i: u32, phase: &str| {
            let mut o =
                DynamicObject::new(&format!("w{i}"), &ar).data(json!({"status": {"phase": phase}}));
            o.metadata.uid = Some(format!("00000000-0000-0000-0000-{i:012x}"));
            o
        };
        let cols: Arc<[PrinterColumn]> = vec![PrinterColumn::new(
            "Phase",
            ".status.phase",
            ColType::String,
        )]
        .into();
        let events = stream::iter(vec![
            Ok(Event::Init),
            Ok(Event::InitApply(widget(1, "Ready"))),
            Ok(Event::InitDone),
            Ok(Event::Apply(widget(2, "Pending"))),
        ]);
        let out: Vec<RowEvent<DynamicRow>> =
            block_on(rows(events, |o, s| DynamicRow::from_dynamic(&o, &cols, s)).collect());
        assert!(matches!(&out[0], RowEvent::Reset(v) if &*v[0].name == "w1"));
        assert!(matches!(
            &out[1],
            RowEvent::Upsert(r) if r.cells[0] == crate::backend::store::rows::Cell::Text("Pending".into())
        ));
    }

    use super::super::rows::*;
    use crate::backend::testutil;
    use std::time::Duration;

    /// Whether the initial list of `R` holds an object called `name` (any
    /// object when `name` is empty).
    async fn lists<R: Row>(pool: &ClientPool, name: &str) -> bool {
        let mut events = Box::pin(watch_rows::<R>(
            pool.clone(),
            testutil::CONTEXT.into(),
            None,
        ));
        loop {
            match tokio::time::timeout(Duration::from_secs(60), events.next())
                .await
                .unwrap_or_else(|_| panic!("no list of {}", std::any::type_name::<R>()))
                .unwrap()
            {
                RowEvent::Reset(rows) => {
                    return rows.iter().any(|r| name.is_empty() || r.name() == name);
                }
                RowEvent::Error(e) => panic!("{}: {e}", std::any::type_name::<R>()),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn every_row_kind_is_listed_from_a_real_cluster() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        let pod_template = |app: &str| {
            json!({
                "metadata": {"labels": {"app": app}},
                "spec": {"containers": [{"name": "c", "image": "busybox:1.36", "command": ["sleep", "3600"]}]}
            })
        };
        let selector = |app: &str| json!({"matchLabels": {"app": app}});
        let objects = [
            json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "w-cm"}, "data": {"a": "b"}}),
            json!({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": "w-secret"}, "type": "Opaque", "stringData": {"a": "b"}}),
            json!({"apiVersion": "v1", "kind": "ResourceQuota", "metadata": {"name": "w-quota"}, "spec": {"hard": {"pods": "100"}}}),
            json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": {"name": "w-pvc"},
                "spec": {"accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "1Gi"}}}}),
            json!({"apiVersion": "v1", "kind": "PersistentVolume", "metadata": {"name": "w-pv"},
                "spec": {"capacity": {"storage": "1Gi"}, "accessModes": ["ReadWriteOnce"], "hostPath": {"path": "/tmp/w-pv"}}}),
            json!({"apiVersion": "storage.k8s.io/v1", "kind": "StorageClass", "metadata": {"name": "w-sc"}, "provisioner": "example.com/none"}),
            json!({"apiVersion": "v1", "kind": "Service", "metadata": {"name": "w-svc"},
                "spec": {"selector": {"app": "w"}, "ports": [{"port": 80}]}}),
            json!({"apiVersion": "networking.k8s.io/v1", "kind": "Ingress", "metadata": {"name": "w-ing"},
                "spec": {"rules": [{"host": "w.example.com", "http": {"paths": [{"path": "/", "pathType": "Prefix",
                    "backend": {"service": {"name": "w-svc", "port": {"number": 80}}}}]}}]}}),
            json!({"apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy", "metadata": {"name": "w-np"},
                "spec": {"podSelector": {}, "policyTypes": ["Ingress"]}}),
            json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "w-dep"},
                "spec": {"replicas": 1, "selector": selector("w-dep"), "template": pod_template("w-dep")}}),
            json!({"apiVersion": "apps/v1", "kind": "StatefulSet", "metadata": {"name": "w-sts"},
                "spec": {"replicas": 1, "serviceName": "w-sts", "selector": selector("w-sts"), "template": pod_template("w-sts")}}),
            json!({"apiVersion": "apps/v1", "kind": "DaemonSet", "metadata": {"name": "w-ds"},
                "spec": {"selector": selector("w-ds"), "template": pod_template("w-ds")}}),
            json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "w-job"},
                "spec": {"template": {"spec": {"restartPolicy": "Never", "containers": [{"name": "c", "image": "busybox:1.36", "command": ["true"]}]}}}}),
            json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "w-cron"},
                "spec": {"schedule": "*/5 * * * *", "jobTemplate": {"spec": {"template": {"spec": {"restartPolicy": "Never",
                    "containers": [{"name": "c", "image": "busybox:1.36", "command": ["true"]}]}}}}}}),
            json!({"apiVersion": "autoscaling/v2", "kind": "HorizontalPodAutoscaler", "metadata": {"name": "w-hpa"},
                "spec": {"scaleTargetRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "w-dep"}, "minReplicas": 1, "maxReplicas": 3,
                    "metrics": [{"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 50}}}]}}),
            json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "w-pod"}, "spec": pod_template("w-pod")["spec"].clone()}),
            json!({"apiVersion": "v1", "kind": "Event", "metadata": {"name": "w-event"}, "type": "Warning", "reason": "Test", "message": "m",
                "involvedObject": {"kind": "Pod", "name": "w-pod", "namespace": "default"}}),
        ];
        for o in objects {
            testutil::create_json(&client, o).await;
        }

        assert!(lists::<ConfigMapRow>(&pool, "w-cm").await);
        assert!(lists::<SecretRow>(&pool, "w-secret").await);
        assert!(lists::<ResourceQuotaRow>(&pool, "w-quota").await);
        assert!(lists::<HpaRow>(&pool, "w-hpa").await);
        assert!(lists::<PodRow>(&pool, "w-pod").await);
        assert!(lists::<PvcRow>(&pool, "w-pvc").await);
        assert!(lists::<PvRow>(&pool, "w-pv").await);
        assert!(lists::<StorageClassRow>(&pool, "w-sc").await);
        assert!(lists::<DeploymentRow>(&pool, "w-dep").await);
        assert!(lists::<StatefulSetRow>(&pool, "w-sts").await);
        assert!(lists::<DaemonSetRow>(&pool, "w-ds").await);
        assert!(lists::<ReplicaSetRow>(&pool, "").await);
        assert!(lists::<JobRow>(&pool, "w-job").await);
        assert!(lists::<CronJobRow>(&pool, "w-cron").await);
        assert!(lists::<NodeRow>(&pool, "").await);
        assert!(lists::<NamespaceRow>(&pool, "default").await);
        assert!(lists::<CrdRow>(&pool, "").await);
        assert!(lists::<ServiceRow>(&pool, "w-svc").await);
        assert!(lists::<EndpointSliceRow>(&pool, "").await);
        assert!(lists::<IngressRow>(&pool, "w-ing").await);
        assert!(lists::<NetworkPolicyRow>(&pool, "w-np").await);
        assert!(lists::<EventRow>(&pool, "w-event").await);
        assert!(lists::<overview::OvPod>(&pool, "w-pod").await);
        assert!(lists::<overview::OvDeployment>(&pool, "w-dep").await);
        assert!(lists::<overview::OvCronJob>(&pool, "w-cron").await);
        assert!(lists::<overview::OvNode>(&pool, "").await);

        // A field selector and a namespace scope narrow the list.
        let mut warnings = Box::pin(watch_rows_with::<EventRow>(
            pool.clone(),
            testutil::CONTEXT.into(),
            Some("default".into()),
            Selectors::fields("type=Warning"),
        ));
        let RowEvent::Reset(rows) = warnings.next().await.unwrap() else {
            panic!("expected Reset")
        };
        assert!(rows.iter().any(|r| r.name() == "w-event"));
    }

    #[tokio::test]
    async fn label_selectors_narrow_both_watch_paths() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("", "v1", "Namespace"),
            "namespaces",
        );
        let sel = Selectors {
            labels: Some("kubernetes.io/metadata.name in (default,kube-system)".into()),
            fields: Some("metadata.name!=kube-system".into()),
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        let table: Arc<[PrinterColumn]> =
            super::super::table_watch::fetch_columns(&client, &ar, false, None)
                .await
                .unwrap()
                .into();
        let by_object: Arc<[PrinterColumn]> = vec![PrinterColumn::new(
            "Phase",
            ".status.phase",
            ColType::String,
        )]
        .into();
        for cols in [table, by_object] {
            let mut events = Box::pin(watch_dynamic(
                pool.clone(),
                testutil::CONTEXT.into(),
                None,
                ar.clone(),
                false,
                cols,
                sel.clone(),
            ));
            let RowEvent::Reset(rows) =
                tokio::time::timeout(Duration::from_secs(60), events.next())
                    .await
                    .unwrap()
                    .unwrap()
            else {
                panic!("expected Reset")
            };
            let names: Vec<&str> = rows.iter().map(|r| r.name()).collect();
            assert_eq!(names, ["default"]);
        }
    }

    #[tokio::test]
    async fn dynamic_watch_by_object_and_by_table() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("", "v1", "Namespace"),
            "namespaces",
        );
        let by_object: Arc<[PrinterColumn]> = vec![PrinterColumn::new(
            "Phase",
            ".status.phase",
            ColType::String,
        )]
        .into();
        let mut events = Box::pin(watch_dynamic(
            pool.clone(),
            testutil::CONTEXT.into(),
            None,
            ar.clone(),
            false,
            by_object,
            Selectors::default(),
        ));
        let RowEvent::Reset(rows) = tokio::time::timeout(Duration::from_secs(60), events.next())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        assert!(rows.iter().any(|r| r.name() == "default"));

        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        let cols = super::super::table_watch::fetch_columns(&client, &ar, false, None)
            .await
            .unwrap();
        let cols: Arc<[PrinterColumn]> = cols.into();
        assert!(cols.iter().any(PrinterColumn::is_table_cell));
        let mut events = Box::pin(watch_dynamic(
            pool,
            testutil::CONTEXT.into(),
            None,
            ar,
            false,
            cols,
            Selectors::default(),
        ));
        let RowEvent::Reset(rows) = tokio::time::timeout(Duration::from_secs(60), events.next())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        assert!(rows.iter().any(|r| r.name() == "default"));
    }
}
