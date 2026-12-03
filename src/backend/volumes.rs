//! Usage of persistent volume claims, for the details drawer of a PVC or of
//! a pod that mounts one.
//!
//! Kubernetes serves volume usage only through the kubelet: its stats
//! summary (`/api/v1/nodes/{node}/proxy/stats/summary`, which needs `get`
//! on `nodes/proxy`) lists each mounted volume of each pod on the node,
//! with the claim it belongs to. While the drawer is open the summary of
//! the node that mounts the claim is read every [`INTERVAL`] and cut down
//! to the wanted claims on the tokio thread. Where a Prometheus is found,
//! [`volume_history`] reads the last hour of `kubelet_volume_stats_*` once,
//! so the chart starts filled.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use futures::{Stream, stream};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::serde_json::{self, Value};
use kube::api::ListParams;
use kube::{Api, Client};

use crate::backend::ClientPool;
use crate::backend::clients::is_auth_error;
use crate::backend::prometheus::{detect, query_range, time_span};
use crate::settings::{MetricsRange, PrometheusOverride};

/// Spacing of polls (the kubelet refreshes volume stats about once a
/// minute, but a claim that just filled up should show up soon).
pub const INTERVAL: Duration = Duration::from_secs(15);
/// Spacing of re-checks while volume stats cannot be read.
pub const RECHECK: Duration = Duration::from_mins(5);
/// How far back [`volume_history`] reads.
pub const BACKFILL_SECS: u32 = 3600;

/// Usage of one volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeUsage {
    pub used: u64,
    pub capacity: u64,
    /// Inodes in use and in total, when the filesystem reports them.
    pub inodes_used: Option<u64>,
    pub inodes: Option<u64>,
}

impl VolumeUsage {
    /// `used` as a fraction of `capacity`; `None` without a capacity.
    #[allow(clippy::cast_precision_loss)]
    pub fn fraction(&self) -> Option<f64> {
        (self.capacity > 0).then(|| self.used as f64 / self.capacity as f64)
    }
}

/// Whose claims a poller reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VolumeTarget {
    /// The claims a pod mounts, on the pod's node (empty if unscheduled).
    Pod {
        namespace: String,
        node: String,
        claims: Vec<String>,
    },
    /// One claim, on the node of a running pod that mounts it.
    Claim { namespace: String, name: String },
}

impl VolumeTarget {
    /// A pod's target, read from its JSON form; `None` if it mounts no
    /// claim.
    pub fn of_pod(obj: &Value) -> Option<Self> {
        let claims = pod_claims(obj);
        if claims.is_empty() {
            return None;
        }
        let at = |p: &str| obj.pointer(p).and_then(Value::as_str).unwrap_or_default();
        Some(Self::Pod {
            namespace: at("/metadata/namespace").to_owned(),
            node: at("/spec/nodeName").to_owned(),
            claims,
        })
    }

    fn namespace(&self) -> &str {
        match self {
            Self::Pod { namespace, .. } | Self::Claim { namespace, .. } => namespace,
        }
    }

    fn wants(&self, claim: &str) -> bool {
        match self {
            Self::Pod { claims, .. } => claims.iter().any(|c| c == claim),
            Self::Claim { name, .. } => name == claim,
        }
    }
}

/// Claims a pod's volumes refer to, in `spec.volumes` order: named ones,
/// and the `<pod>-<volume>` claims of generic ephemeral volumes.
pub fn pod_claims(obj: &Value) -> Vec<String> {
    let pod = obj
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for v in obj
        .pointer("/spec/volumes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let claim = if let Some(name) = v
            .pointer("/persistentVolumeClaim/claimName")
            .and_then(Value::as_str)
        {
            name.to_owned()
        } else if v.get("ephemeral").is_some()
            && let Some(vol) = v.get("name").and_then(Value::as_str)
        {
            format!("{pod}-{vol}")
        } else {
            continue;
        };
        if !out.contains(&claim) {
            out.push(claim);
        }
    }
    out
}

#[derive(Debug)]
pub enum VolumeEvent {
    /// Usage of the wanted claims the kubelet reported, taken at Unix
    /// second `at`, on `node`. A wanted claim missing here has no stats.
    Sample {
        at: i64,
        node: String,
        usage: Vec<(String, VolumeUsage)>,
    },
    /// No running pod mounts the claim (or the pod is not on a node yet),
    /// so no kubelet has stats for it.
    NotMounted(String),
    /// Reading volume stats is forbidden; the poller re-checks later.
    Unavailable(String),
    /// A failed poll; the poller keeps polling.
    Error(String),
}

/// Poll the usage of `target`'s claims in `context`. Must be polled on the
/// tokio runtime. Runs forever; drop the stream to stop.
pub fn poll_volumes(
    pool: ClientPool,
    context: String,
    target: VolumeTarget,
) -> impl Stream<Item = VolumeEvent> + Send {
    pool.resilient(
        context,
        move |client| polls(client, target.clone()),
        VolumeEvent::Error,
    )
}

/// A poller's state: the node last found to mount the claims.
struct Poll {
    client: Client,
    target: VolumeTarget,
    node: Option<String>,
    wait: Duration,
}

/// Poll forever, the first time right away; ends after a request whose
/// credentials were rejected, so the client is rebuilt.
fn polls(client: Client, target: VolumeTarget) -> impl Stream<Item = VolumeEvent> + Send {
    let node = match &target {
        VolumeTarget::Pod { node, .. } => Some(node.clone()),
        VolumeTarget::Claim { .. } => None,
    };
    let state = Poll {
        client,
        target,
        node,
        wait: Duration::ZERO,
    };
    stream::unfold(Some(state), |state| async move {
        let mut s = state?;
        tokio::time::sleep(s.wait).await;
        let (ev, auth_failed) = poll_once(&mut s).await;
        s.wait = match ev {
            VolumeEvent::Unavailable(_) => RECHECK,
            _ => INTERVAL,
        };
        Some((ev, (!auth_failed).then_some(s)))
    })
}

/// One poll: find the node if needed, then read its summary. Returns the
/// event and whether the credentials were rejected.
async fn poll_once(s: &mut Poll) -> (VolumeEvent, bool) {
    let node = match s.node.clone() {
        Some(n) if !n.is_empty() => n,
        Some(_) => {
            return (
                VolumeEvent::NotMounted("The pod is not scheduled to a node yet.".into()),
                false,
            );
        }
        None => {
            let VolumeTarget::Claim { namespace, name } = &s.target else {
                return (VolumeEvent::Error("no node".into()), false);
            };
            match mounting_node(&s.client, namespace, name).await {
                Ok(Some(n)) => {
                    s.node = Some(n.clone());
                    n
                }
                Ok(None) => {
                    return (
                        VolumeEvent::NotMounted("No running pod mounts this claim.".into()),
                        false,
                    );
                }
                Err(e) => return (classify(&e), is_auth_error(&e)),
            }
        }
    };
    match summary(&s.client, &node).await {
        Ok(text) => {
            let mut all = match parse_summary(&text) {
                Ok(all) => all,
                Err(e) => return (VolumeEvent::Error(format!("{e:#}")), false),
            };
            let ns = s.target.namespace();
            let usage: Vec<(String, VolumeUsage)> = all
                .drain()
                .filter(|((n, c), _)| n == ns && s.target.wants(c))
                .map(|((_, c), u)| (c, u))
                .collect();
            // The claim's pod may have moved: look for its node again.
            if usage.is_empty() && matches!(s.target, VolumeTarget::Claim { .. }) {
                s.node = None;
            }
            let ev = VolumeEvent::Sample {
                at: now(),
                node,
                usage,
            };
            (ev, false)
        }
        Err(e) => {
            if matches!(s.target, VolumeTarget::Claim { .. }) {
                s.node = None;
            }
            (classify(&e), is_auth_error(&e))
        }
    }
}

/// Node of the first running pod in `namespace` that mounts claim `name`.
async fn mounting_node(
    client: &Client,
    namespace: &str,
    name: &str,
) -> kube::Result<Option<String>> {
    let api: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let lp = ListParams::default().fields("status.phase=Running");
    let pods = api.list(&lp).await?;
    Ok(pods.items.into_iter().find_map(|p| {
        let node = p.spec.as_ref()?.node_name.clone()?;
        let obj = serde_json::to_value(&p).ok()?;
        pod_claims(&obj).iter().any(|c| c == name).then_some(node)
    }))
}

/// The kubelet stats summary of `node`, as text.
async fn summary(client: &Client, node: &str) -> kube::Result<String> {
    let req = http::Request::get(format!("/api/v1/nodes/{node}/proxy/stats/summary"))
        .body(Vec::new())
        .map_err(kube::Error::HttpError)?;
    client.request_text(req).await
}

/// A failed request as an event: forbidden is `Unavailable`, anything else
/// an `Error`.
fn classify(e: &kube::Error) -> VolumeEvent {
    match e {
        kube::Error::Api(s) if s.code == 403 => VolumeEvent::Unavailable(format!(
            "forbidden: {} (volume usage needs get on nodes/proxy)",
            s.message
        )),
        e => VolumeEvent::Error(e.to_string()),
    }
}

/// Usage of every claim-backed volume in a kubelet stats summary, keyed
/// by (namespace, claim). A claim mounted by several pods appears once.
///
/// # Errors
/// If `text` is not JSON.
pub fn parse_summary(text: &str) -> Result<HashMap<(String, String), VolumeUsage>> {
    let v: Value = serde_json::from_str(text)?;
    let u64_at = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
    let mut out = HashMap::new();
    for vol in v
        .get("pods")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|p| {
            p.get("volume")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
    {
        let Some(r) = vol.get("pvcRef") else {
            continue;
        };
        let str_at = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default();
        let (ns, claim) = (str_at("namespace"), str_at("name"));
        if claim.is_empty() {
            continue;
        }
        let usage = VolumeUsage {
            used: u64_at(vol, "usedBytes").unwrap_or(0),
            capacity: u64_at(vol, "capacityBytes").unwrap_or(0),
            inodes_used: u64_at(vol, "inodesUsed"),
            inodes: u64_at(vol, "inodes"),
        };
        out.entry((ns.to_owned(), claim.to_owned()))
            .or_insert(usage);
    }
    Ok(out)
}

/// The last [`BACKFILL_SECS`] of each claim's usage from the context's
/// Prometheus (`kubelet_volume_stats_*`), oldest first. A claim whose
/// query fails or finds nothing is left out.
///
/// # Errors
/// If no Prometheus is found.
pub async fn volume_history(
    pool: ClientPool,
    context: String,
    over: Option<PrometheusOverride>,
    namespace: String,
    claims: Vec<String>,
) -> Result<Vec<(String, Vec<(i64, VolumeUsage)>)>> {
    let client = pool.client(Some(&context)).await?;
    let d = detect(client.clone(), over.as_ref()).await?;
    let span = time_span(MetricsRange::Last(BACKFILL_SECS), now());
    let one = |claim: String| {
        let (client, d, namespace) = (&client, &d, &namespace);
        async move {
            let q = |metric: &str| {
                format!(
                    "max({metric}{{namespace=\"{namespace}\",persistentvolumeclaim=\"{claim}\"}})"
                )
            };
            let (used_q, cap_q) = (
                q("kubelet_volume_stats_used_bytes"),
                q("kubelet_volume_stats_capacity_bytes"),
            );
            let (used, capacity) = futures::join!(
                query_range(client, d, &used_q, span),
                query_range(client, d, &cap_q, span),
            );
            let points = merge_series(&used.ok()?, &capacity.unwrap_or_default());
            (!points.is_empty()).then_some((claim, points))
        }
    };
    let found = futures::future::join_all(claims.into_iter().map(one)).await;
    Ok(found.into_iter().flatten().collect())
}

/// Used bytes joined with the capacity at the same time (or the latest
/// capacity before it).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn merge_series(used: &[(i64, f64)], capacity: &[(i64, f64)]) -> Vec<(i64, VolumeUsage)> {
    let mut cap = capacity.iter().peekable();
    let mut last_cap = 0.;
    used.iter()
        .map(|&(at, u)| {
            while let Some(&&(t, c)) = cap.peek()
                && t <= at
            {
                last_cap = c;
                cap.next();
            }
            let usage = VolumeUsage {
                used: u.max(0.) as u64,
                capacity: last_cap.max(0.) as u64,
                inodes_used: None,
                inodes: None,
            };
            (at, usage)
        })
        .collect()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use k8s_openapi::serde_json::json;

    use super::*;

    #[test]
    fn summary_keeps_claim_volumes_once() {
        let text = json!({
            "node": {"nodeName": "n1"},
            "pods": [
                {"podRef": {"name": "a", "namespace": "ns"}, "volume": [
                    {"name": "data", "usedBytes": 10, "capacityBytes": 100,
                     "inodesUsed": 3, "inodes": 50,
                     "pvcRef": {"name": "claim", "namespace": "ns"}},
                    {"name": "tmp", "usedBytes": 1, "capacityBytes": 2},
                ]},
                {"podRef": {"name": "b", "namespace": "ns"}, "volume": [
                    {"name": "data", "usedBytes": 10, "capacityBytes": 100,
                     "pvcRef": {"name": "claim", "namespace": "ns"}},
                    {"name": "other", "usedBytes": 5,
                     "pvcRef": {"name": "other", "namespace": "ns2"}},
                ]},
                {"podRef": {"name": "c", "namespace": "ns"}},
            ],
        })
        .to_string();
        let got = parse_summary(&text).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(
            got[&("ns".to_owned(), "claim".to_owned())],
            VolumeUsage {
                used: 10,
                capacity: 100,
                inodes_used: Some(3),
                inodes: Some(50),
            }
        );
        let other = got[&("ns2".to_owned(), "other".to_owned())];
        assert_eq!((other.used, other.capacity, other.inodes), (5, 0, None));
        assert_eq!(other.fraction(), None);
        assert!(parse_summary("not json").is_err());
    }

    #[test]
    fn pod_claims_include_ephemeral_volumes() {
        let pod = json!({
            "metadata": {"name": "web-0", "namespace": "ns"},
            "spec": {"nodeName": "n1", "volumes": [
                {"name": "data", "persistentVolumeClaim": {"claimName": "data-web-0"}},
                {"name": "cfg", "configMap": {"name": "cfg"}},
                {"name": "scratch", "ephemeral": {"volumeClaimTemplate": {}}},
                {"name": "again", "persistentVolumeClaim": {"claimName": "data-web-0"}},
            ]},
        });
        assert_eq!(pod_claims(&pod), ["data-web-0", "web-0-scratch"]);
        assert_eq!(
            VolumeTarget::of_pod(&pod),
            Some(VolumeTarget::Pod {
                namespace: "ns".into(),
                node: "n1".into(),
                claims: vec!["data-web-0".into(), "web-0-scratch".into()],
            })
        );
        let bare = json!({"metadata": {"name": "p"}, "spec": {"volumes": []}});
        assert_eq!(VolumeTarget::of_pod(&bare), None);
    }

    #[test]
    fn history_joins_capacity_by_time() {
        let used = [(10, 1.), (20, 2.), (30, 3.)];
        let cap = [(10, 100.), (25, 200.)];
        let got: Vec<(i64, u64, u64)> = merge_series(&used, &cap)
            .into_iter()
            .map(|(t, u)| (t, u.used, u.capacity))
            .collect();
        assert_eq!(got, [(10, 1, 100), (20, 2, 100), (30, 3, 200)]);
    }

    #[test]
    fn forbidden_is_unavailable() {
        let e = kube::Error::Api(
            kube::core::Status::failure("nodes \"n\" is forbidden", "Forbidden")
                .with_code(403)
                .boxed(),
        );
        assert!(matches!(classify(&e), VolumeEvent::Unavailable(m) if m.contains("nodes/proxy")));
    }
}

#[cfg(test)]
mod cluster_tests {
    use std::time::Duration;

    use futures::StreamExt as _;
    use k8s_openapi::api::core::v1::Pod;
    use k8s_openapi::serde_json;
    use kube::Api;

    use super::*;
    use crate::backend::testutil;

    /// The first `Sample` holding a claim, or every event seen if none
    /// comes within `limit` (the kubelet computes volume stats about once
    /// a minute).
    async fn first_usage(
        events: impl futures::Stream<Item = VolumeEvent>,
        limit: Duration,
    ) -> Result<(String, Vec<(String, VolumeUsage)>), Vec<String>> {
        let mut seen = Vec::new();
        let mut events = std::pin::pin!(events);
        let found = tokio::time::timeout(limit, async {
            while let Some(ev) = events.next().await {
                if let VolumeEvent::Sample { node, usage, .. } = &ev
                    && !usage.is_empty()
                {
                    return Some((node.clone(), usage.clone()));
                }
                seen.push(format!("{ev:?}"));
            }
            None
        })
        .await;
        found.ok().flatten().ok_or(seen)
    }

    #[tokio::test]
    async fn kubelet_reports_a_mounted_claims_usage() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        testutil::run_pod_with_claim(&client, "vol-writer", "vol-data").await;
        let api = Api::<Pod>::namespaced(client, "default");

        // From the PVC: the node is found through the running pod.
        let claim = VolumeTarget::Claim {
            namespace: "default".into(),
            name: "vol-data".into(),
        };
        let events = poll_volumes(pool.clone(), testutil::CONTEXT.into(), claim);
        let (node, usage) = first_usage(events, Duration::from_secs(150))
            .await
            .unwrap_or_else(|seen| panic!("no usage for the claim; saw {seen:?}"));
        let pod = api.get("vol-writer").await.unwrap();
        assert_eq!(Some(&node), pod.spec.as_ref().unwrap().node_name.as_ref());
        assert_eq!(usage.len(), 1);
        let (name, u) = &usage[0];
        assert_eq!(name, "vol-data");
        assert!(u.used >= 2 * 1024 * 1024, "{u:?}");
        assert!(u.capacity >= u.used, "{u:?}");

        // From the pod: its claims, on its node.
        let target = VolumeTarget::of_pod(&serde_json::to_value(&pod).unwrap()).unwrap();
        let events = poll_volumes(pool, testutil::CONTEXT.into(), target);
        let (_, usage) = first_usage(events, Duration::from_secs(60))
            .await
            .unwrap_or_else(|seen| panic!("no usage for the pod; saw {seen:?}"));
        assert_eq!(usage[0].0, "vol-data");
    }
}
