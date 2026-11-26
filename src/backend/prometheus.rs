//! Cluster metrics from Prometheus, found and queried the way Freelens
//! does: each provider knows how to find its Prometheus service and how to
//! phrase the cluster queries for the metrics its setup records. Queries
//! go through the API server's service proxy, so no port is forwarded.
//!
//! The query strings are Freelens's (`packages/technical-features/
//! prometheus/src/*-provider.injectable.ts`), for the cluster category.

use std::fmt::Write as _;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures::future::join_all;
use futures::{Stream, stream};
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::serde_json::Value;
use kube::api::ListParams;
use kube::{Api, Client};

use crate::backend::ClientPool;
use crate::backend::overview::{ClusterSeries, Metric};
use crate::settings::{MetricsRange, PrometheusOverride};

/// How often the metrics are queried again while the Cluster page is open.
pub const INTERVAL: Duration = Duration::from_mins(1);
/// How often a Prometheus that was not found is looked for again.
pub const RECHECK: Duration = Duration::from_mins(5);

/// Options of the cluster queries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryOpts {
    /// Node names joined by `|`, to keep to these nodes.
    pub nodes: Option<String>,
    /// GKE: the cluster to filter on when the project holds several.
    pub gke_cluster: Option<String>,
}

/// How a provider finds its service.
#[derive(Clone, Copy, Debug)]
enum Lookup {
    /// A service of this name in this namespace.
    Named(&'static str, &'static str),
    /// The first service in any namespace matching one of the label
    /// selectors, tried in order.
    Selectors(&'static [&'static str]),
    /// The GMP frontend.
    Gke,
}

/// A kind of Prometheus setup.
#[derive(Debug)]
pub struct Provider {
    pub kind: &'static str,
    pub name: &'static str,
    /// Tried by auto-detection only after every other provider.
    fallback: bool,
    lookup: Lookup,
    query: fn(&QueryOpts, Metric) -> Option<String>,
}

/// Every provider, in auto-detection order (Freelens's registration order,
/// fallbacks last).
pub static PROVIDERS: [Provider; 7] = [
    Provider {
        kind: "helm14",
        name: "Helm 14.x",
        fallback: false,
        lookup: Lookup::Selectors(&["app=prometheus,component=server,heritage=Helm"]),
        query: |o, m| Some(lens_like(o, m, "5m")),
    },
    Provider {
        kind: "helm",
        name: "Helm",
        fallback: false,
        lookup: Lookup::Selectors(&[
            "app.kubernetes.io/name=prometheus,app.kubernetes.io/component=server,app.kubernetes.io/managed-by=Helm",
        ]),
        query: |o, m| Some(helm_like(o, m, "5m", "component")),
    },
    Provider {
        kind: "lens",
        name: "Lens",
        fallback: false,
        lookup: Lookup::Named("lens-metrics", "prometheus"),
        query: |o, m| Some(lens_like(o, m, "1m")),
    },
    Provider {
        kind: "openshift",
        name: "OpenShift",
        fallback: false,
        lookup: Lookup::Named("openshift-monitoring", "prometheus-k8s"),
        query: |o, m| Some(operator_like(o, m, "1m")),
    },
    Provider {
        kind: "operator",
        name: "Prometheus Operator",
        fallback: false,
        lookup: Lookup::Selectors(&["operated-prometheus=true"]),
        query: |o, m| Some(operator_like(o, m, "1m")),
    },
    Provider {
        kind: "stacklight",
        name: "Stacklight",
        fallback: false,
        lookup: Lookup::Selectors(&["prometheus-server", "stacklight"]),
        query: |o, m| Some(helm_like(o, m, "1m", "kubernetes_name")),
    },
    Provider {
        kind: "gke",
        name: "Google Managed Prometheus",
        fallback: true,
        lookup: Lookup::Gke,
        query: gke,
    },
];

pub fn provider(kind: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.kind == kind)
}

/// `{label=~"nodes"}`, or nothing without a node filter.
fn node_filter(o: &QueryOpts, label: &str) -> String {
    o.nodes
        .as_ref()
        .map(|n| format!("{{{label}=~\"{n}\"}}"))
        .unwrap_or_default()
}

/// `,label=~"nodes"`, or nothing without a node filter.
fn node_filter_additive(o: &QueryOpts, label: &str) -> String {
    o.nodes
        .as_ref()
        .map(|n| format!(",{label}=~\"{n}\""))
        .unwrap_or_default()
}

/// Requests and limits of pending and running pods; capacities of nodes.
/// `by` is the grouping suffix (` by (component)` or nothing).
fn kube_state(o: &QueryOpts, m: Metric, by: &str) -> Option<String> {
    let nf = node_filter_additive(o, "node");
    let phase = r#" * on (namespace, pod) group_left() max by (namespace, pod) (kube_pod_status_phase{phase=~"Pending|Running"} == 1)"#;
    let (metric, resource) = match m {
        Metric::MemoryRequests => ("kube_pod_container_resource_requests", "memory"),
        Metric::MemoryLimits => ("kube_pod_container_resource_limits", "memory"),
        Metric::CpuRequests => ("kube_pod_container_resource_requests", "cpu"),
        Metric::CpuLimits => ("kube_pod_container_resource_limits", "cpu"),
        Metric::MemoryCapacity => ("kube_node_status_capacity", "memory"),
        Metric::MemoryAllocatableCapacity => ("kube_node_status_allocatable", "memory"),
        Metric::CpuCapacity => ("kube_node_status_capacity", "cpu"),
        Metric::CpuAllocatableCapacity => ("kube_node_status_allocatable", "cpu"),
        Metric::PodCapacity => ("kube_node_status_capacity", "pods"),
        Metric::PodAllocatableCapacity => ("kube_node_status_allocatable", "pods"),
        _ => return None,
    };
    let per_pod = metric.starts_with("kube_pod_");
    Some(format!(
        "sum({metric}{{resource=\"{resource}\"{nf}}}{}){by}",
        if per_pod { phase } else { "" }
    ))
}

fn memory_usage(nf: &str) -> String {
    format!(
        "sum(node_memory_MemTotal_bytes{nf} - (node_memory_MemFree_bytes{nf} + node_memory_Buffers_bytes{nf} + node_memory_Cached_bytes{nf}))"
    )
}

/// The Lens and Helm 14 queries.
fn lens_like(o: &QueryOpts, m: Metric, rate: &str) -> String {
    match m {
        Metric::MemoryUsage => {
            format!(
                "{} by (kubernetes_name)",
                memory_usage(&node_filter(o, "kubernetes_node"))
            )
        }
        Metric::CpuUsage => format!(
            "sum(rate(node_cpu_seconds_total{{mode=~\"user|system\"{}}}[{rate}]))",
            node_filter_additive(o, "kubernetes_node")
        ),
        Metric::PodUsage => pod_usage(o, "instance"),
        _ => kube_state(o, m, " by (component)").unwrap_or_default(),
    }
}

/// The Helm and Stacklight queries; they differ in how memory usage is
/// grouped (`by`).
fn helm_like(o: &QueryOpts, m: Metric, rate: &str, by: &str) -> String {
    match m {
        Metric::MemoryUsage => format!("{} by ({by})", memory_usage(&node_filter(o, "node"))),
        Metric::CpuUsage => format!(
            "sum(rate(node_cpu_seconds_total{{mode=~\"user|system\"{}}}[{rate}]))",
            node_filter_additive(o, "node")
        ),
        Metric::PodUsage => pod_usage(o, "instance"),
        _ => kube_state(o, m, " by (component)").unwrap_or_default(),
    }
}

fn pod_usage(o: &QueryOpts, label: &str) -> String {
    format!(
        "sum({{__name__=~\"kubelet_running_pod_count|kubelet_running_pods\"{}}})",
        node_filter_additive(o, label)
    )
}

/// Node-exporter series carry no node name under the Prometheus Operator,
/// so filtering them by node joins `kube_pod_info`.
fn node_exporter_join(o: &QueryOpts) -> String {
    o.nodes
        .as_ref()
        .map(|n| {
            format!(
                " * on (pod,namespace) group_left(node) topk by (namespace, pod) (1, max by (namespace, pod, node) (kube_pod_info{{node=~\"{n}\"}}))"
            )
        })
        .unwrap_or_default()
}

/// The Prometheus Operator and `OpenShift` queries.
fn operator_like(o: &QueryOpts, m: Metric, rate: &str) -> String {
    match m {
        Metric::MemoryUsage => memory_usage(&node_exporter_join(o)),
        Metric::CpuUsage => format!(
            "sum(rate(node_cpu_seconds_total{{mode=~\"user|system\"}}[{rate}]){})",
            node_exporter_join(o)
        ),
        Metric::PodUsage => pod_usage(o, "node"),
        _ => kube_state(o, m, "").unwrap_or_default(),
    }
}

/// The GKE system metrics, through the GMP frontend.
fn gke(o: &QueryOpts, m: Metric) -> Option<String> {
    const NODE_LABEL: &str = "metadata_system_node_name";
    let quote = |v: &str| format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""));
    let series = |path: &str, resource: &str, matchers: &[String]| {
        let mut all = vec![format!("monitored_resource=\"{resource}\"")];
        all.extend(matchers.iter().cloned());
        if let Some(c) = &o.gke_cluster {
            all.push(format!("cluster_name={}", quote(c)));
        }
        format!("kubernetes_io:{path}{{{}}}", all.join(","))
    };
    let node_matchers = |resource: &str| -> Vec<String> {
        o.nodes
            .as_ref()
            .map(|n| {
                let label = if resource == "k8s_node" {
                    "node_name"
                } else {
                    NODE_LABEL
                };
                vec![format!("{label}=~\"{n}\"")]
            })
            .unwrap_or_default()
    };
    let containers = |path: &str| {
        let s = series(path, "k8s_container", &[]);
        match &o.nodes {
            Some(n) => {
                let uptime = series(
                    "container_uptime",
                    "k8s_container",
                    &[format!("{NODE_LABEL}=~\"{n}\"")],
                );
                format!(
                    "sum by (namespace_name, pod_name) ({s}) * on (namespace_name, pod_name) group_left ({NODE_LABEL}) (0 * bottomk by (namespace_name, pod_name) (1, {uptime}) + 1)"
                )
            }
            None => s,
        }
    };
    let nodes = |path: &str, extra: &[&str]| {
        let mut matchers: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
        matchers.extend(node_matchers("k8s_node"));
        series(path, "k8s_node", &matchers)
    };
    let non_evictable = ["memory_type=\"non-evictable\""];
    let sum = |e: String| format!("sum({e})");
    Some(match m {
        Metric::MemoryUsage => sum(nodes("node_memory_used_bytes", &non_evictable)),
        Metric::MemoryRequests => sum(containers("container_memory_request_bytes")),
        Metric::MemoryLimits => sum(containers("container_memory_limit_bytes")),
        Metric::MemoryCapacity => sum(nodes("node_memory_total_bytes", &[])),
        Metric::MemoryAllocatableCapacity => sum(nodes("node_memory_allocatable_bytes", &[])),
        Metric::CpuUsage => sum(format!(
            "rate({}[5m])",
            nodes("node_cpu_core_usage_time", &[])
        )),
        Metric::CpuRequests => sum(containers("container_cpu_request_cores")),
        Metric::CpuLimits => sum(containers("container_cpu_limit_cores")),
        Metric::CpuCapacity => sum(nodes("node_cpu_total_cores", &[])),
        Metric::CpuAllocatableCapacity => sum(nodes("node_cpu_allocatable_cores", &[])),
        Metric::PodUsage => format!(
            "count(count by (namespace_name, pod_name) ({}))",
            series(
                "container_uptime",
                "k8s_container",
                &node_matchers("k8s_container")
            )
        ),
        Metric::PodCapacity | Metric::PodAllocatableCapacity => return None,
    })
}

/// A found Prometheus: its proxy path and the queries to send it.
#[derive(Clone, Debug)]
pub struct Details {
    pub provider: &'static Provider,
    /// `namespace/services/[https:]name:port`.
    pub path: String,
    /// Path prefix of the Prometheus API behind the service.
    pub prefix: String,
    /// Options the provider found with the service.
    pub gke_cluster: Option<String>,
}

/// A service found by a provider: (namespace, name, port, GKE cluster).
type Found = (String, String, i32, Option<String>);

/// Find the Prometheus to query: the override's, else the first provider
/// (in [`PROVIDERS`] order) whose lookup succeeds. Lookups run at once.
///
/// # Errors
/// If no provider finds a service.
pub async fn detect(client: Client, over: Option<&PrometheusOverride>) -> Result<Details> {
    let prefix = over.map(|o| o.prefix.clone()).unwrap_or_default();
    let https = over.is_some_and(|o| o.https);
    let wanted = over.and_then(|o| o.provider.as_deref());
    let path = |ns: &str, svc: &str, port: i32| {
        format!(
            "{ns}/services/{}{svc}:{port}",
            if https { "https:" } else { "" }
        )
    };
    if let Some(kind) = wanted {
        let p = provider(kind).ok_or_else(|| anyhow!("Unknown Prometheus provider \"{kind}\""))?;
        if let Some(svc) = over.and_then(|o| o.service.as_deref()) {
            let (ns, name, port) = parse_service(svc)?;
            return Ok(Details {
                provider: p,
                path: path(&ns, &name, port),
                prefix,
                gke_cluster: None,
            });
        }
        let (ns, name, port, gke_cluster) = lookup(&client, p.lookup).await?;
        return Ok(Details {
            provider: p,
            path: path(&ns, &name, port),
            prefix,
            gke_cluster,
        });
    }
    if over.and_then(|o| o.service.as_deref()).is_some() {
        bail!("A Prometheus service in settings.toml needs a provider too");
    }
    let found = join_all(PROVIDERS.iter().map(|p| lookup(&client, p.lookup))).await;
    let mut results: Vec<(&'static Provider, Result<Found>)> =
        PROVIDERS.iter().zip(found).collect();
    // Stable: fallbacks after every other provider, otherwise in order.
    results.sort_by_key(|(p, _)| p.fallback);
    let mut errors = Vec::new();
    for (p, res) in results {
        match res {
            Ok((ns, name, port, gke_cluster)) => {
                return Ok(Details {
                    provider: p,
                    path: path(&ns, &name, port),
                    prefix,
                    gke_cluster,
                });
            }
            Err(e) => errors.push(format!("{}: {e}", p.name)),
        }
    }
    bail!("No Prometheus service found ({})", errors.join("; "))
}

/// `namespace/service:port`.
fn parse_service(s: &str) -> Result<(String, String, i32)> {
    let (ns, rest) = s
        .split_once('/')
        .ok_or_else(|| anyhow!("expected namespace/service:port, got \"{s}\""))?;
    let (name, port) = rest
        .split_once(':')
        .ok_or_else(|| anyhow!("expected namespace/service:port, got \"{s}\""))?;
    let port = port.parse().map_err(|_| anyhow!("bad port in \"{s}\""))?;
    Ok((ns.to_owned(), name.to_owned(), port))
}

async fn lookup(client: &Client, l: Lookup) -> Result<Found> {
    match l {
        Lookup::Named(ns, name) => {
            let svc = Api::<Service>::namespaced(client.clone(), ns)
                .get(name)
                .await
                .map_err(|e| anyhow!("Failed to read service {ns}/{name}: {e}"))?;
            let port =
                first_port(&svc).ok_or_else(|| anyhow!("Service {ns}/{name} has no ports"))?;
            Ok((ns.to_owned(), name.to_owned(), port, None))
        }
        Lookup::Selectors(selectors) => {
            let api = Api::<Service>::all(client.clone());
            for sel in selectors {
                let list = api
                    .list(&ListParams::default().labels(sel))
                    .await
                    .map_err(|e| anyhow!("Failed to list services in all namespaces: {e}"))?;
                if let Some(svc) = list.items.first()
                    && let (Some(ns), Some(name), Some(port)) = (
                        svc.metadata.namespace.clone(),
                        svc.metadata.name.clone(),
                        first_port(svc),
                    )
                {
                    return Ok((ns, name, port, None));
                }
            }
            bail!("No service found from any namespace")
        }
        Lookup::Gke => gke_frontend(client).await,
    }
}

fn first_port(svc: &Service) -> Option<i32> {
    svc.spec.as_ref()?.ports.as_ref()?.first().map(|p| p.port)
}

const GMP_IMAGE: &str = "gke.gcr.io/prometheus-engine/frontend";

/// The GMP frontend: a service of a known name in a known namespace, or
/// labelled `app=…` anywhere, whose pods run the frontend image.
async fn gke_frontend(client: &Client) -> Result<Found> {
    let mut candidates: Vec<Service> = Vec::new();
    for name in ["gmp-frontend", "frontend"] {
        for ns in ["gmp-public", "gmp-system", "monitoring", "default"] {
            if let Ok(svc) = Api::<Service>::namespaced(client.clone(), ns)
                .get(name)
                .await
            {
                candidates.push(svc);
            }
        }
    }
    for app in ["gmp-frontend", "frontend"] {
        if let Ok(list) = Api::<Service>::all(client.clone())
            .list(&ListParams::default().labels(&format!("app={app}")))
            .await
        {
            candidates.extend(list.items);
        }
    }
    let mut checked = std::collections::HashSet::new();
    for svc in candidates {
        let (Some(ns), Some(name)) = (svc.metadata.namespace.clone(), svc.metadata.name.clone())
        else {
            continue;
        };
        let ports = svc
            .spec
            .as_ref()
            .and_then(|s| s.ports.as_deref())
            .unwrap_or_default();
        let Some(port) = ports
            .iter()
            .find(|p| p.name.as_deref() == Some("web"))
            .or_else(|| ports.first())
        else {
            continue;
        };
        if !checked.insert(format!("{ns}/{name}")) {
            continue;
        }
        let selector: Vec<String> = svc
            .spec
            .as_ref()
            .and_then(|s| s.selector.as_ref())
            .into_iter()
            .flatten()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        if selector.is_empty() {
            continue;
        }
        let Ok(pods) = Api::<Pod>::namespaced(client.clone(), &ns)
            .list(&ListParams::default().labels(&selector.join(",")))
            .await
        else {
            continue;
        };
        let runs = pods.items.iter().any(|p| {
            p.spec.as_ref().is_some_and(|s| {
                s.containers.iter().any(|c| {
                    c.image.as_deref().is_some_and(|i| {
                        i == GMP_IMAGE
                            || i.starts_with(&format!("{GMP_IMAGE}:"))
                            || i.starts_with(&format!("{GMP_IMAGE}@"))
                    })
                })
            })
        });
        if !runs {
            continue;
        }
        let cluster = svc
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get("freelens.app/gke-cluster-name"))
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        return Ok((ns, name, port.port, cluster));
    }
    bail!("No service found whose pods run {GMP_IMAGE}")
}

/// Freelens's `calculateAdaptiveStep`: the step of a range query, so the
/// number of points stays bounded.
pub const fn adaptive_step(range: i64) -> i64 {
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;
    if range <= 4 * HOUR {
        60
    } else if range <= DAY {
        10 * 60
    } else if range <= 4 * DAY {
        HOUR
    } else if range <= 14 * DAY {
        3 * HOUR
    } else if range <= 30 * DAY {
        6 * HOUR
    } else {
        12 * HOUR
    }
}

/// (start, end, step) of `range` at Unix second `now`, with `start` moved
/// back so that `end` is an evaluation point.
pub fn time_span(range: MetricsRange, now: i64) -> (i64, i64, i64) {
    let (start, end) = match range {
        MetricsRange::Last(secs) => (now - i64::from(secs), now),
        MetricsRange::Custom { start, end } => (start, end),
    };
    let step = adaptive_step(end - start);
    let start = if end > start {
        end - (end - start + step - 1) / step * step
    } else {
        start
    };
    (start, end, step)
}

/// Percent-encode `s` for a form body.
fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Attempts at a query; only server-side failures are retried.
const ATTEMPTS: u64 = 5;

/// One range query, retried after 1, 2, 3, 4 s unless the request itself
/// was rejected (4xx).
async fn query_range(
    client: &Client,
    d: &Details,
    query: &str,
    (start, end, step): (i64, i64, i64),
) -> Result<Vec<(i64, f64)>> {
    let uri = format!(
        "/api/v1/namespaces/{}/proxy{}/api/v1/query_range",
        d.path, d.prefix
    );
    let body = format!(
        "query={}&start={start}&end={end}&step={step}",
        form_encode(query.trim())
    );
    let mut attempt = 0;
    loop {
        let req = http::Request::post(&uri)
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded;charset=UTF-8",
            )
            .body(body.clone().into_bytes())?;
        match client.request_text(req).await {
            Ok(text) => return parse_matrix(&text),
            Err(e) => {
                attempt += 1;
                let rejected = matches!(&e, kube::Error::Api(s) if (400..500).contains(&s.code));
                if rejected || attempt >= ATTEMPTS {
                    bail!("Metrics not available: {e}");
                }
                tokio::time::sleep(Duration::from_secs(attempt)).await;
            }
        }
    }
}

/// The values of the first series of a `query_range` response.
fn parse_matrix(text: &str) -> Result<Vec<(i64, f64)>> {
    let v: Value = k8s_openapi::serde_json::from_str(text)?;
    if v.get("status").and_then(Value::as_str) != Some("success") {
        bail!(
            "Prometheus: {}",
            v.get("error")
                .and_then(Value::as_str)
                .unwrap_or("query failed")
        );
    }
    let Some(values) = v.pointer("/data/result/0/values").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    Ok(values
        .iter()
        .filter_map(|p| {
            let p = p.as_array()?;
            #[allow(clippy::cast_possible_truncation)]
            let t = p.first()?.as_f64()? as i64;
            let v: f64 = p.get(1)?.as_str()?.parse().ok()?;
            Some((t, v))
        })
        .collect())
}

/// Every cluster metric over `span`. Metrics whose query fails come back
/// empty, unless every query fails.
///
/// # Errors
/// If every query fails.
pub async fn cluster_metrics(
    client: &Client,
    d: &Details,
    nodes: Option<String>,
    span: (i64, i64, i64),
) -> Result<ClusterSeries> {
    let opts = QueryOpts {
        nodes,
        gke_cluster: d.gke_cluster.clone(),
    };
    let queries: Vec<Option<String>> = Metric::ALL
        .iter()
        .map(|&m| (d.provider.query)(&opts, m))
        .collect();
    let results = join_all(queries.iter().map(|q| async move {
        match q {
            Some(q) => Some(query_range(client, d, q, span).await),
            None => None,
        }
    }))
    .await;
    let sent = results.iter().flatten().count();
    let failed: Vec<&anyhow::Error> = results
        .iter()
        .flatten()
        .filter_map(|r| r.as_ref().err())
        .collect();
    if sent > 0 && failed.len() == sent {
        bail!("{}", failed[0]);
    }
    let mut out: ClusterSeries = Default::default();
    for (o, r) in out.iter_mut().zip(results) {
        if let Some(Ok(v)) = r {
            *o = v;
        }
    }
    Ok(out)
}

/// What the Cluster page hears from its Prometheus poller.
#[derive(Debug)]
pub enum PromEvent {
    /// Metrics over the selected range, from the named provider.
    Metrics {
        provider: &'static str,
        series: Box<ClusterSeries>,
    },
    /// No Prometheus found, or none of its queries worked; looked for again
    /// later.
    Unavailable(String),
}

/// Look for Prometheus in `context` and query its cluster metrics over
/// `range` every [`INTERVAL`] (once for a fixed range), keeping to `nodes`
/// if set. Must be polled on the tokio runtime; drop the stream to stop.
pub fn poll_cluster(
    pool: ClientPool,
    context: String,
    over: Option<PrometheusOverride>,
    nodes: Option<String>,
    range: MetricsRange,
) -> impl Stream<Item = PromEvent> + Send {
    pool.resilient(
        context,
        move |client| polls(client, over.clone(), nodes.clone(), range),
        PromEvent::Unavailable,
    )
}

fn polls(
    client: Client,
    over: Option<PrometheusOverride>,
    nodes: Option<String>,
    range: MetricsRange,
) -> impl Stream<Item = PromEvent> + Send {
    let state: (Option<Details>, Duration) = (None, Duration::ZERO);
    stream::unfold(Some(state), move |state| {
        let (client, over, nodes) = (client.clone(), over.clone(), nodes.clone());
        async move {
            let (details, wait) = state?;
            tokio::time::sleep(wait).await;
            let details = match details {
                Some(d) => d,
                None => match detect(client.clone(), over.as_ref()).await {
                    Ok(d) => d,
                    Err(e) => {
                        return Some((
                            PromEvent::Unavailable(format!("{e:#}")),
                            Some((None, RECHECK)),
                        ));
                    }
                },
            };
            let span = time_span(range, now());
            let fixed = matches!(range, MetricsRange::Custom { .. });
            match cluster_metrics(&client, &details, nodes, span).await {
                Ok(series) => {
                    let ev = PromEvent::Metrics {
                        provider: details.provider.kind,
                        series: Box::new(series),
                    };
                    // A fixed range does not change; keep the stream open, idle.
                    let next = if fixed {
                        Duration::from_secs(u64::from(u32::MAX))
                    } else {
                        INTERVAL
                    };
                    Some((ev, Some((Some(details), next))))
                }
                Err(e) => Some((
                    PromEvent::Unavailable(format!("{e:#}")),
                    Some((Some(details), INTERVAL)),
                )),
            }
        }
    })
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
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

    fn q(kind: &str, m: Metric, nodes: Option<&str>) -> String {
        let o = QueryOpts {
            nodes: nodes.map(str::to_owned),
            gke_cluster: None,
        };
        (provider(kind).unwrap().query)(&o, m).unwrap()
    }

    #[test]
    fn lens_queries() {
        assert_eq!(
            q("lens", Metric::CpuUsage, Some("a|b")),
            r#"sum(rate(node_cpu_seconds_total{mode=~"user|system",kubernetes_node=~"a|b"}[1m]))"#
        );
        assert_eq!(
            q("lens", Metric::MemoryUsage, None),
            "sum(node_memory_MemTotal_bytes - (node_memory_MemFree_bytes + node_memory_Buffers_bytes + node_memory_Cached_bytes)) by (kubernetes_name)"
        );
        assert_eq!(
            q("lens", Metric::MemoryUsage, Some("a")),
            r#"sum(node_memory_MemTotal_bytes{kubernetes_node=~"a"} - (node_memory_MemFree_bytes{kubernetes_node=~"a"} + node_memory_Buffers_bytes{kubernetes_node=~"a"} + node_memory_Cached_bytes{kubernetes_node=~"a"})) by (kubernetes_name)"#
        );
        assert_eq!(
            q("helm14", Metric::CpuRequests, Some("a")),
            r#"sum(kube_pod_container_resource_requests{resource="cpu",node=~"a"} * on (namespace, pod) group_left() max by (namespace, pod) (kube_pod_status_phase{phase=~"Pending|Running"} == 1)) by (component)"#
        );
        assert_eq!(
            q("lens", Metric::PodAllocatableCapacity, None),
            r#"sum(kube_node_status_allocatable{resource="pods"}) by (component)"#
        );
        assert_eq!(
            q("lens", Metric::PodUsage, Some("a")),
            r#"sum({__name__=~"kubelet_running_pod_count|kubelet_running_pods",instance=~"a"})"#
        );
    }

    #[test]
    fn operator_queries() {
        assert_eq!(
            q("operator", Metric::CpuUsage, Some("a")),
            r#"sum(rate(node_cpu_seconds_total{mode=~"user|system"}[1m]) * on (pod,namespace) group_left(node) topk by (namespace, pod) (1, max by (namespace, pod, node) (kube_pod_info{node=~"a"})))"#
        );
        assert_eq!(
            q("operator", Metric::MemoryLimits, None),
            r#"sum(kube_pod_container_resource_limits{resource="memory"} * on (namespace, pod) group_left() max by (namespace, pod) (kube_pod_status_phase{phase=~"Pending|Running"} == 1))"#
        );
        assert_eq!(
            q("operator", Metric::PodUsage, Some("a")),
            r#"sum({__name__=~"kubelet_running_pod_count|kubelet_running_pods",node=~"a"})"#
        );
    }

    #[test]
    fn helm_and_stacklight_queries() {
        assert_eq!(
            q("helm", Metric::CpuUsage, None),
            r#"sum(rate(node_cpu_seconds_total{mode=~"user|system"}[5m]))"#
        );
        assert!(q("helm", Metric::MemoryUsage, None).ends_with(" by (component)"));
        assert!(q("stacklight", Metric::MemoryUsage, None).ends_with(" by (kubernetes_name)"));
    }

    #[test]
    fn gke_queries() {
        let o = QueryOpts {
            nodes: Some("a".into()),
            gke_cluster: Some("c\"1".into()),
        };
        assert_eq!(
            gke(&o, Metric::CpuCapacity).unwrap(),
            r#"sum(kubernetes_io:node_cpu_total_cores{monitored_resource="k8s_node",node_name=~"a",cluster_name="c\"1"})"#
        );
        assert!(gke(&o, Metric::PodCapacity).is_none());
        let o = QueryOpts::default();
        assert_eq!(
            gke(&o, Metric::CpuRequests).unwrap(),
            r#"sum(kubernetes_io:container_cpu_request_cores{monitored_resource="k8s_container"})"#
        );
    }

    #[test]
    fn steps_and_spans() {
        assert_eq!(adaptive_step(3600), 60);
        assert_eq!(adaptive_step(86_400), 600);
        assert_eq!(adaptive_step(2 * 86_400), 3600);
        assert_eq!(
            time_span(MetricsRange::Last(3600), 10_000),
            (6400, 10_000, 60)
        );
        // 90 s range, 60 s step: start moves back to a whole number of steps.
        assert_eq!(
            time_span(
                MetricsRange::Custom {
                    start: 10,
                    end: 100
                },
                0
            ),
            (-20, 100, 60)
        );
    }

    #[test]
    fn providers_are_ordered_with_fallbacks_last() {
        let kinds: Vec<&str> = PROVIDERS.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                "helm14",
                "helm",
                "lens",
                "openshift",
                "operator",
                "stacklight",
                "gke"
            ]
        );
        assert!(PROVIDERS.last().unwrap().fallback);
    }

    #[test]
    fn matrix_parsing() {
        let text = r#"{"status":"success","data":{"resultType":"matrix","result":[{"metric":{},"values":[[1700000000,"0.5"],[1700000060,"1.25"]]}]}}"#;
        assert_eq!(
            parse_matrix(text).unwrap(),
            vec![(1_700_000_000, 0.5), (1_700_000_060, 1.25)]
        );
        let empty = r#"{"status":"success","data":{"resultType":"matrix","result":[]}}"#;
        assert_eq!(parse_matrix(empty).unwrap(), Vec::new());
        assert!(parse_matrix(r#"{"status":"error","error":"bad"}"#).is_err());
    }

    #[test]
    fn encoding_and_service_parsing() {
        assert_eq!(
            form_encode("sum(a{b=\"c\"}) by (d)"),
            "sum%28a%7Bb%3D%22c%22%7D%29+by+%28d%29"
        );
        assert_eq!(
            parse_service("monitoring/prom:9090").unwrap(),
            ("monitoring".into(), "prom".into(), 9090)
        );
        assert!(parse_service("prom").is_err());
    }

    use crate::backend::testutil;
    use futures::StreamExt as _;

    fn over(prefix: &str, provider: Option<&str>, service: Option<&str>) -> PrometheusOverride {
        PrometheusOverride {
            provider: provider.map(str::to_owned),
            service: service.map(str::to_owned),
            prefix: prefix.to_owned(),
            https: false,
        }
    }

    #[tokio::test]
    async fn finds_and_queries_a_prometheus_through_the_service_proxy() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        testutil::fake_prometheus(&client).await;

        let found = detect(client.clone(), Some(&over("/cgi-bin", None, None)))
            .await
            .unwrap();
        assert_eq!(found.provider.kind, "lens");
        assert_eq!(found.path, "lens-metrics/services/prometheus:8080");

        let named = detect(client.clone(), Some(&over("/cgi-bin", Some("lens"), None)))
            .await
            .unwrap();
        assert_eq!(named.path, found.path);
        let explicit = detect(
            client.clone(),
            Some(&over("/cgi-bin", Some("helm"), Some("default/fake:80"))),
        )
        .await
        .unwrap();
        assert_eq!(explicit.path, "default/services/fake:80");
        assert!(
            detect(client.clone(), Some(&over("", Some("nope"), None)))
                .await
                .is_err()
        );
        assert!(
            detect(client.clone(), Some(&over("", None, Some("a/b:1"))))
                .await
                .is_err()
        );
        assert!(
            detect(client.clone(), Some(&over("", Some("helm"), None)))
                .await
                .is_err()
        );

        let span = time_span(MetricsRange::Last(3600), now());
        let series = cluster_metrics(&client, &found, Some("node-a|node-b".into()), span)
            .await
            .unwrap();
        assert!(series.iter().any(|s| !s.is_empty()));
        assert!(
            series
                .iter()
                .filter(|s| !s.is_empty())
                .all(|s| s.as_slice() == [(1, 2.5), (2, 3.5)])
        );

        let mut events = Box::pin(poll_cluster(
            pool.clone(),
            testutil::CONTEXT.into(),
            Some(over("/cgi-bin", None, None)),
            None,
            MetricsRange::Last(600),
        ));
        match tokio::time::timeout(Duration::from_secs(60), events.next())
            .await
            .unwrap()
            .unwrap()
        {
            PromEvent::Metrics { provider, series } => {
                assert_eq!(provider, "lens");
                assert!(series.iter().any(|s| !s.is_empty()));
            }
            PromEvent::Unavailable(e) => panic!("unavailable: {e}"),
        }

        let fixed = MetricsRange::Custom {
            start: 1000,
            end: 2000,
        };
        let mut events = Box::pin(poll_cluster(
            pool.clone(),
            testutil::CONTEXT.into(),
            Some(over("/cgi-bin", None, None)),
            None,
            fixed,
        ));
        assert!(matches!(
            events.next().await,
            Some(PromEvent::Metrics { .. })
        ));

        // A service that does not exist: every query is rejected.
        let missing = over("", Some("lens"), Some("default/nope:1"));
        let mut events = Box::pin(poll_cluster(
            pool,
            testutil::CONTEXT.into(),
            Some(missing),
            None,
            MetricsRange::Last(600),
        ));
        assert!(matches!(
            events.next().await,
            Some(PromEvent::Unavailable(_))
        ));
    }
}
