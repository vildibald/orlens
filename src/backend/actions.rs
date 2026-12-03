//! Changes the context menu makes to objects: run an op over many objects,
//! scale, rollout restart, cordon/uncordon and drain.

use std::future::Future;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt as _;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::api::core::v1::{Node, Pod};
use k8s_openapi::jiff::Timestamp;
#[cfg(test)]
use k8s_openapi::serde_json;
use k8s_openapi::serde_json::{Value, json};
use kube::api::{EvictParams, ListParams, Patch, PatchParams};
use kube::{Api, Client};

use super::store::rows::qualified;

/// How many per-object requests run at once.
const CONCURRENCY: usize = 16;
/// How long an eviction a disruption budget blocks is retried.
const EVICT_TIMEOUT: Duration = Duration::from_secs(300);
const EVICT_RETRY: Duration = Duration::from_secs(5);
/// How long a drain waits for evicted pods to go away.
const DRAIN_WAIT: Duration = Duration::from_secs(120);
const DRAIN_POLL: Duration = Duration::from_secs(2);

/// Annotation `kubectl rollout restart` bumps.
const RESTARTED_AT: &str = "kubectl.kubernetes.io/restartedAt";
/// Annotation of static (mirror) pods.
const MIRROR: &str = "kubernetes.io/config.mirror";

/// Run `op(client, namespace, name)` for every target, [`CONCURRENCY`] at a
/// time. Resolves to one `namespace/name: error` message per failure;
/// objects already gone count as done.
pub async fn for_each_target<F, Fut>(
    client: Client,
    targets: Vec<(String, String)>,
    op: F,
) -> Vec<String>
where
    F: Fn(Client, String, String) -> Fut + Send + Sync,
    Fut: Future<Output = kube::Result<()>> + Send,
{
    futures::stream::iter(targets)
        .map(|(ns, name)| {
            let q = qualified(&ns, &name);
            let fut = op(client.clone(), ns, name);
            async move {
                match fut.await {
                    Ok(()) => None,
                    Err(kube::Error::Api(s)) if s.is_not_found() => None,
                    Err(e) => Some(format!("{q}: {e}")),
                }
            }
        })
        .buffer_unordered(CONCURRENCY)
        .filter_map(async |f| f)
        .collect()
        .await
}

/// A kind with a pod template, which a rollout restart applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workload {
    Deployment,
    StatefulSet,
    DaemonSet,
}

impl Workload {
    pub fn from_kind(kind: &str) -> Option<Self> {
        match kind {
            "Deployment" => Some(Self::Deployment),
            "StatefulSet" => Some(Self::StatefulSet),
            "DaemonSet" => Some(Self::DaemonSet),
            _ => None,
        }
    }
}

/// A kind with a replica count to scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scalable {
    Deployment,
    StatefulSet,
}

impl Scalable {
    pub fn from_kind(kind: &str) -> Option<Self> {
        match kind {
            "Deployment" => Some(Self::Deployment),
            "StatefulSet" => Some(Self::StatefulSet),
            _ => None,
        }
    }
}

/// Set the replica count of a deployment or stateful set.
///
/// # Errors
/// If the patch fails.
pub async fn scale(
    client: Client,
    w: Scalable,
    ns: String,
    name: String,
    replicas: u32,
) -> kube::Result<()> {
    let body = scale_body(replicas);
    let pp = PatchParams::default();
    match w {
        Scalable::Deployment => {
            Api::<Deployment>::namespaced(client, &ns)
                .patch_scale(&name, &pp, &Patch::Merge(&body))
                .await?;
        }
        Scalable::StatefulSet => {
            Api::<StatefulSet>::namespaced(client, &ns)
                .patch_scale(&name, &pp, &Patch::Merge(&body))
                .await?;
        }
    }
    Ok(())
}

fn scale_body(replicas: u32) -> Value {
    json!({ "spec": { "replicas": replicas } })
}

/// Restart a workload's pods the way `kubectl rollout restart` does: bump
/// an annotation of its pod template.
///
/// # Errors
/// If the patch fails.
pub async fn restart(client: Client, w: Workload, ns: String, name: String) -> kube::Result<()> {
    let body = restart_body(&Timestamp::now().to_string());
    let pp = PatchParams::default();
    match w {
        Workload::Deployment => {
            Api::<Deployment>::namespaced(client, &ns)
                .patch(&name, &pp, &Patch::Merge(&body))
                .await?;
        }
        Workload::StatefulSet => {
            Api::<StatefulSet>::namespaced(client, &ns)
                .patch(&name, &pp, &Patch::Merge(&body))
                .await?;
        }
        Workload::DaemonSet => {
            Api::<DaemonSet>::namespaced(client, &ns)
                .patch(&name, &pp, &Patch::Merge(&body))
                .await?;
        }
    }
    Ok(())
}

fn restart_body(now: &str) -> Value {
    json!({
        "spec": { "template": { "metadata": { "annotations": { RESTARTED_AT: now } } } }
    })
}

/// Cordon (`true`) or uncordon node `name`.
///
/// # Errors
/// If the patch fails.
pub async fn set_unschedulable(client: Client, name: String, on: bool) -> kube::Result<()> {
    // `null` removes the field, as kubectl does on uncordon.
    let body =
        json!({ "spec": { "unschedulable": if on { Value::Bool(true) } else { Value::Null } } });
    Api::<Node>::all(client)
        .patch(&name, &PatchParams::default(), &Patch::Merge(&body))
        .await?;
    Ok(())
}

/// What a drain may remove besides pods with a controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainOpts {
    /// Evict pods with emptyDir volumes, losing that data.
    pub delete_emptydir: bool,
    /// Evict pods no controller will recreate.
    pub force: bool,
}

/// What a drain does with one pod.
#[derive(Debug, PartialEq, Eq)]
pub enum PodAction {
    /// Left alone: a mirror or `DaemonSet` pod, or one that has finished.
    Skip,
    Evict,
    /// Blocks the drain until an option allows it.
    Refuse(&'static str),
}

/// What a drain does with `pod`, as `kubectl drain --ignore-daemonsets` does.
pub fn classify(pod: &Pod, opts: DrainOpts) -> PodAction {
    let meta = &pod.metadata;
    if meta
        .annotations
        .as_ref()
        .is_some_and(|a| a.contains_key(MIRROR))
    {
        return PodAction::Skip;
    }
    let finished = pod
        .status
        .as_ref()
        .and_then(|s| s.phase.as_deref())
        .is_some_and(|p| p == "Succeeded" || p == "Failed");
    if finished {
        return PodAction::Evict;
    }
    let controller = meta
        .owner_references
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|o| o.controller == Some(true));
    if controller.is_some_and(|o| o.kind == "DaemonSet") {
        return PodAction::Skip;
    }
    if controller.is_none() && !opts.force {
        return PodAction::Refuse("not managed by a controller");
    }
    let emptydir = pod
        .spec
        .as_ref()
        .and_then(|s| s.volumes.as_deref())
        .unwrap_or_default()
        .iter()
        .any(|v| v.empty_dir.is_some());
    if emptydir && !opts.delete_emptydir {
        return PodAction::Refuse("uses emptyDir storage");
    }
    PodAction::Evict
}

/// Outcome of draining one node.
#[derive(Debug, Default)]
pub struct DrainReport {
    pub evicted: usize,
    pub skipped: usize,
    /// `namespace/name: reason` of pods that blocked the drain; nothing
    /// was evicted if any.
    pub refused: Vec<String>,
    /// `namespace/name: error` of failed evictions.
    pub failed: Vec<String>,
    /// Evicted pods still terminating when the drain stopped waiting.
    pub pending: usize,
}

/// Cordon node `name`, then evict its pods, as `kubectl drain
/// --ignore-daemonsets` does. Evictions a disruption budget blocks are
/// retried for a while; then the drain waits for the pods to go away.
///
/// # Errors
/// If the node cannot be cordoned or its pods cannot be listed.
pub async fn drain(client: Client, name: String, opts: DrainOpts) -> Result<DrainReport> {
    set_unschedulable(client.clone(), name.clone(), true).await?;
    let pods = Api::<Pod>::all(client.clone())
        .list(&ListParams::default().fields(&format!("spec.nodeName={name}")))
        .await?;
    let mut report = DrainReport::default();
    let mut evict = Vec::new();
    for pod in pods.items {
        let ns = pod.metadata.namespace.clone().unwrap_or_default();
        let pod_name = pod.metadata.name.clone().unwrap_or_default();
        match classify(&pod, opts) {
            PodAction::Skip => report.skipped += 1,
            PodAction::Evict => evict.push((ns, pod_name, pod.metadata.uid.clone())),
            PodAction::Refuse(why) => report
                .refused
                .push(format!("{}: {why}", qualified(&ns, &pod_name))),
        }
    }
    if !report.refused.is_empty() {
        return Ok(report);
    }
    let results: Vec<_> = futures::stream::iter(evict)
        .map(|(ns, n, uid)| {
            let client = client.clone();
            async move {
                let res = evict_pod(client, &ns, &n).await;
                (ns, n, uid, res)
            }
        })
        .buffer_unordered(CONCURRENCY)
        .collect()
        .await;
    let mut waiting = Vec::new();
    for (ns, n, uid, res) in results {
        match res {
            Ok(()) => waiting.push((ns, n, uid)),
            Err(kube::Error::Api(s)) if s.is_not_found() => {}
            Err(e) => report.failed.push(format!("{}: {e}", qualified(&ns, &n))),
        }
    }
    report.evicted = waiting.len();

    // Wait for the evicted pods to go away (or be replaced under the same name).
    let deadline = Instant::now() + DRAIN_WAIT;
    while !waiting.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(DRAIN_POLL).await;
        let mut still = Vec::new();
        for (ns, n, uid) in waiting {
            match Api::<Pod>::namespaced(client.clone(), &ns)
                .get_opt(&n)
                .await
            {
                Ok(Some(p)) if p.metadata.uid != uid => {}
                Ok(None) => {}
                // Still there, or can't tell: keep waiting on it.
                Ok(Some(_)) | Err(_) => still.push((ns, n, uid)),
            }
        }
        waiting = still;
    }
    report.pending = waiting.len();
    Ok(report)
}

/// Evict pod `name`, retrying while a disruption budget blocks it (429).
async fn evict_pod(client: Client, ns: &str, name: &str) -> kube::Result<()> {
    let api = Api::<Pod>::namespaced(client, ns);
    let deadline = Instant::now() + EVICT_TIMEOUT;
    loop {
        match api.evict(name, &EvictParams::default()).await {
            Err(kube::Error::Api(s)) if s.code == 429 && Instant::now() < deadline => {
                tokio::time::sleep(EVICT_RETRY).await;
            }
            res => return res.map(drop),
        }
    }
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
    use std::collections::BTreeMap;

    use k8s_openapi::api::core::v1::{EmptyDirVolumeSource, PodSpec, PodStatus, Volume};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

    use super::*;

    fn show(v: &Value) -> String {
        serde_json::to_string(v).unwrap_or_default()
    }

    fn pod(owner: Option<&str>) -> Pod {
        let mut p = Pod::default();
        p.metadata.owner_references = owner.map(|kind| {
            vec![OwnerReference {
                kind: kind.to_owned(),
                controller: Some(true),
                ..OwnerReference::default()
            }]
        });
        p
    }

    fn with_emptydir(mut p: Pod) -> Pod {
        p.spec = Some(PodSpec {
            volumes: Some(vec![Volume {
                name: "scratch".into(),
                empty_dir: Some(EmptyDirVolumeSource::default()),
                ..Volume::default()
            }]),
            ..PodSpec::default()
        });
        p
    }

    const NONE: DrainOpts = DrainOpts {
        delete_emptydir: false,
        force: false,
    };
    const ALL: DrainOpts = DrainOpts {
        delete_emptydir: true,
        force: true,
    };

    #[test]
    fn managed_pods_are_evicted() {
        assert_eq!(classify(&pod(Some("ReplicaSet")), NONE), PodAction::Evict);
    }

    #[test]
    fn daemonset_and_mirror_pods_are_skipped() {
        assert_eq!(classify(&pod(Some("DaemonSet")), ALL), PodAction::Skip);
        let mut mirror = pod(None);
        mirror.metadata.annotations = Some(BTreeMap::from([(MIRROR.into(), "x".into())]));
        assert_eq!(classify(&mirror, NONE), PodAction::Skip);
    }

    #[test]
    fn finished_pods_are_evicted_without_options() {
        let mut p = with_emptydir(pod(None));
        p.status = Some(PodStatus {
            phase: Some("Succeeded".into()),
            ..PodStatus::default()
        });
        assert_eq!(classify(&p, NONE), PodAction::Evict);
    }

    #[test]
    fn unmanaged_pods_need_force() {
        assert!(matches!(classify(&pod(None), NONE), PodAction::Refuse(_)));
        assert_eq!(
            classify(
                &pod(None),
                DrainOpts {
                    force: true,
                    ..NONE
                }
            ),
            PodAction::Evict
        );
    }

    #[test]
    fn emptydir_pods_need_the_option() {
        let p = with_emptydir(pod(Some("ReplicaSet")));
        assert!(matches!(classify(&p, NONE), PodAction::Refuse(_)));
        let opts = DrainOpts {
            delete_emptydir: true,
            ..NONE
        };
        assert_eq!(classify(&p, opts), PodAction::Evict);
    }

    #[test]
    fn patch_bodies() {
        assert_eq!(show(&scale_body(3)), r#"{"spec":{"replicas":3}}"#);
        assert_eq!(
            show(&restart_body("2026-01-01T00:00:00Z")),
            r#"{"spec":{"template":{"metadata":{"annotations":{"kubectl.kubernetes.io/restartedAt":"2026-01-01T00:00:00Z"}}}}}"#
        );
    }

    #[test]
    fn workloads() {
        assert_eq!(
            Workload::from_kind("Deployment"),
            Some(Workload::Deployment)
        );
        assert_eq!(Workload::from_kind("Pod"), None);
        assert_eq!(
            Scalable::from_kind("StatefulSet"),
            Some(Scalable::StatefulSet)
        );
        assert_eq!(Scalable::from_kind("DaemonSet"), None);
    }

    use crate::backend::testutil;
    use kube::api::{ApiResource, DynamicObject, GroupVersionKind, PostParams};

    /// Create a zero-replica `kind` (Deployment, StatefulSet or DaemonSet).
    async fn create_workload(client: &Client, name: &str, kind: &str) {
        let mut spec = json!({
            "selector": {"matchLabels": {"app": name}},
            "template": {
                "metadata": {"labels": {"app": name}},
                "spec": {"containers": [{"name": "c", "image": "busybox:1.36", "command": ["sleep", "3600"]}]}
            }
        });
        match kind {
            "Deployment" => spec["replicas"] = json!(0),
            "StatefulSet" => {
                spec["replicas"] = json!(0);
                spec["serviceName"] = json!(name);
            }
            // A DaemonSet that matches no node.
            _ => spec["template"]["spec"]["nodeSelector"] = json!({"orlens-test": "none"}),
        }
        let body = json!({"apiVersion": "apps/v1", "kind": kind, "metadata": {"name": name}, "spec": spec});
        let ar = ApiResource::from_gvk(&GroupVersionKind::gvk("apps", "v1", kind));
        let obj: DynamicObject = serde_json::from_value(body).unwrap();
        Api::<DynamicObject>::namespaced_with(client.clone(), "default", &ar)
            .create(&PostParams::default(), &obj)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn scales_and_restarts_workloads_on_a_real_cluster() {
        let Some(client) = testutil::client().await else {
            return;
        };
        for (name, kind) in [
            ("act-dep", "Deployment"),
            ("act-sts", "StatefulSet"),
            ("act-ds", "DaemonSet"),
        ] {
            create_workload(&client, name, kind).await;
        }
        let ns = || "default".to_owned();

        scale(
            client.clone(),
            Scalable::Deployment,
            ns(),
            "act-dep".into(),
            1,
        )
        .await
        .unwrap();
        scale(
            client.clone(),
            Scalable::StatefulSet,
            ns(),
            "act-sts".into(),
            1,
        )
        .await
        .unwrap();
        let dep = Api::<Deployment>::namespaced(client.clone(), "default")
            .get("act-dep")
            .await
            .unwrap();
        assert_eq!(dep.spec.replicas, Some(1));
        let sts = Api::<StatefulSet>::namespaced(client.clone(), "default")
            .get("act-sts")
            .await
            .unwrap();
        assert_eq!(sts.spec.replicas, Some(1));

        for (name, w) in [
            ("act-dep", Workload::Deployment),
            ("act-sts", Workload::StatefulSet),
            ("act-ds", Workload::DaemonSet),
        ] {
            restart(client.clone(), w, ns(), name.into()).await.unwrap();
        }
        let ds = Api::<DaemonSet>::namespaced(client.clone(), "default")
            .get("act-ds")
            .await
            .unwrap();
        let annotations = ds.spec.template.metadata.unwrap().annotations.unwrap();
        assert!(annotations.contains_key(RESTARTED_AT));

        let missing = scale(client, Scalable::Deployment, ns(), "nope".into(), 1).await;
        assert!(matches!(missing, Err(kube::Error::Api(s)) if s.is_not_found()));
    }

    #[tokio::test]
    async fn for_each_target_reports_failures_but_not_missing_objects() {
        let Some(client) = testutil::client().await else {
            return;
        };
        create_workload(&client, "act-each", "Deployment").await;
        let targets = vec![
            ("default".to_owned(), "act-each".to_owned()),
            ("default".to_owned(), "gone".to_owned()),
            ("no-such-namespace".to_owned(), "x".to_owned()),
        ];
        let failures = for_each_target(client, targets, |c, ns, name| async move {
            // Deleting a missing object (404) counts as done.
            Api::<Deployment>::namespaced(c, &ns)
                .delete(&name, &Default::default())
                .await
                .map(drop)
        })
        .await;
        // A missing namespace is a 404 too; nothing is reported.
        assert!(failures.is_empty(), "{failures:?}");

        let failures = for_each_target(
            testutil::client().await.unwrap(),
            vec![("default".to_owned(), "bad name".to_owned())],
            |c, ns, name| async move {
                Api::<Deployment>::namespaced(c, &ns)
                    .get(&name)
                    .await
                    .map(drop)
            },
        )
        .await;
        assert_eq!(
            failures.len(),
            1,
            "an invalid name is a real failure: {failures:?}"
        );
        assert!(failures[0].starts_with("default/bad name: "));
    }

    #[tokio::test]
    async fn cordons_uncordons_and_drain_refuses_unmovable_pods() {
        let Some(client) = testutil::client().await else {
            return;
        };
        let nodes = Api::<Node>::all(client.clone());
        let node = testutil::server_node(&client).await;

        set_unschedulable(client.clone(), node.clone(), true)
            .await
            .unwrap();
        assert_eq!(
            nodes.get(&node).await.unwrap().spec.unwrap().unschedulable,
            Some(true)
        );
        set_unschedulable(client.clone(), node.clone(), false)
            .await
            .unwrap();
        assert_ne!(
            nodes.get(&node).await.unwrap().spec.unwrap().unschedulable,
            Some(true)
        );

        // Without the force options the node's bare and emptyDir pods block the
        // drain, so nothing is evicted.
        testutil::run_pod(&client, "act-bare", 9, "sleep 3600").await;
        let report = drain(client.clone(), node.clone(), DrainOpts::default())
            .await
            .unwrap();
        assert!(
            report
                .refused
                .iter()
                .any(|r| r.starts_with("default/act-bare: ")),
            "{report:?}"
        );
        assert_eq!(report.evicted, 0);
        set_unschedulable(client, node, false).await.unwrap();
    }

    /// Pod template of `app` that runs only on the agent node. It takes ~3 s
    /// to stop, so the drain has to wait for it.
    fn agent_pod_spec(app: &str) -> Value {
        json!({
            "metadata": {"labels": {"app": app}},
            "spec": {
                "nodeSelector": {(testutil::AGENT_LABEL): "true"},
                "tolerations": [{"key": testutil::AGENT_LABEL, "operator": "Exists", "effect": "NoSchedule"}],
                "terminationGracePeriodSeconds": 10,
                "volumes": [{"name": "scratch", "emptyDir": {}}],
                "containers": [{
                    "name": "c", "image": "busybox:1.36",
                    "command": ["sh", "-c", "trap 'sleep 3; exit 0' TERM; sleep 3600 & wait"],
                    "volumeMounts": [{"name": "scratch", "mountPath": "/scratch"}]
                }]
            }
        })
    }

    /// The one running pod labelled `app=<app>`, once there is one.
    async fn running_pod(pods: &Api<Pod>, app: &str) -> Pod {
        let lp = ListParams::default().labels(&format!("app={app}"));
        let deadline = Instant::now() + Duration::from_secs(240);
        loop {
            let list = pods.list(&lp).await.unwrap();
            if let Some(p) = list.items.into_iter().find(|p| {
                p.metadata.deletion_timestamp.is_none()
                    && p.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Running")
            }) {
                return p;
            }
            assert!(Instant::now() < deadline, "no running pod app={app}");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    #[tokio::test]
    async fn drain_evicts_retries_budget_blocked_pods_and_waits() {
        let Some(client) = testutil::client().await else {
            return;
        };
        let node = testutil::agent_node(&client).await;
        let pods = Api::<Pod>::namespaced(client.clone(), "default");

        // A managed pod a disruption budget protects, a bare pod with
        // emptyDir storage, and a DaemonSet pod, all on the agent node.
        let mut bare = agent_pod_spec("drain-bare");
        bare["apiVersion"] = json!("v1");
        bare["kind"] = json!("Pod");
        bare["metadata"]["name"] = json!("drain-bare");
        testutil::create_json(&client, bare).await;
        for kind in ["Deployment", "DaemonSet"] {
            let app = format!("drain-{}", kind.to_lowercase());
            testutil::create_json(
                &client,
                json!({
                    "apiVersion": "apps/v1", "kind": kind, "metadata": {"name": app},
                    "spec": {"selector": {"matchLabels": {"app": app}}, "template": agent_pod_spec(&app)}
                }),
            )
            .await;
        }
        testutil::create_json(
            &client,
            json!({
                "apiVersion": "policy/v1", "kind": "PodDisruptionBudget",
                "metadata": {"name": "drain-pdb"},
                "spec": {"maxUnavailable": 0, "selector": {"matchLabels": {"app": "drain-deployment"}}}
            }),
        )
        .await;
        let managed = running_pod(&pods, "drain-deployment").await;
        let managed_uid = managed.metadata.uid.clone();
        running_pod(&pods, "drain-bare").await;
        running_pod(&pods, "drain-daemonset").await;

        let opts = DrainOpts {
            delete_emptydir: true,
            force: true,
        };
        // Without kube's own retrying, so the 429s reach `evict_pod`.
        let raw = testutil::client_without_retry().await.unwrap();
        let drained = tokio::spawn(drain(raw, node.clone(), opts));

        // The budget turns the managed pod's eviction away (429) and the drain
        // keeps retrying; once the budget is gone the eviction goes through.
        tokio::time::sleep(EVICT_RETRY + Duration::from_secs(2)).await;
        assert!(!drained.is_finished(), "drain should still be retrying");
        let blocked = pods
            .get_opt(managed.metadata.name.as_deref().unwrap())
            .await
            .unwrap()
            .expect("budget-protected pod evicted");
        assert_eq!(blocked.metadata.uid, managed_uid);
        assert!(blocked.metadata.deletion_timestamp.is_none());
        Api::<k8s_openapi::api::policy::v1::PodDisruptionBudget>::namespaced(
            client.clone(),
            "default",
        )
        .delete("drain-pdb", &Default::default())
        .await
        .unwrap();

        let report = tokio::time::timeout(Duration::from_secs(90), drained)
            .await
            .expect("drain did not finish in time")
            .unwrap()
            .unwrap();
        assert!(report.refused.is_empty(), "{report:?}");
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(report.evicted, 2, "{report:?}");
        assert_eq!(report.pending, 0, "{report:?}");
        assert!(
            report.skipped >= 1,
            "the DaemonSet pod is skipped: {report:?}"
        );

        // The drain returned only once the evicted pods were gone.
        assert!(pods.get_opt("drain-bare").await.unwrap().is_none());
        let all = pods.list(&ListParams::default()).await.unwrap();
        assert!(
            all.items.iter().all(|p| p.metadata.uid != managed_uid),
            "evicted pod still there"
        );
        assert_eq!(
            Api::<Node>::all(client.clone())
                .get(&node)
                .await
                .unwrap()
                .spec
                .unwrap()
                .unschedulable,
            Some(true)
        );

        for (kind, name) in [
            ("Deployment", "drain-deployment"),
            ("DaemonSet", "drain-daemonset"),
        ] {
            let ar = ApiResource::from_gvk(&GroupVersionKind::gvk("apps", "v1", kind));
            Api::<DynamicObject>::namespaced_with(client.clone(), "default", &ar)
                .delete(name, &Default::default())
                .await
                .unwrap();
        }
        set_unschedulable(client, node, false).await.unwrap();
    }
}
