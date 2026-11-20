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
}
