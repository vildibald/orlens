//! CPU and memory usage from metrics-server (`metrics.k8s.io`).
//!
//! The metrics API cannot be watched, so it is listed every [`INTERVAL`]
//! while a Pods or Nodes view is open. Each poll becomes one
//! [`MetricsEvent::Sample`] holding a compact [`Usage`] per object; the raw
//! objects are dropped on the tokio thread. When metrics-server is missing
//! (or reading metrics is forbidden) the poller reports
//! [`MetricsEvent::Unavailable`] and re-checks every [`RECHECK`].

use std::sync::Arc;
use std::time::Duration;

use futures::{Stream, stream};
use k8s_openapi::serde_json::Value;
use kube::Api;
use kube::api::{ApiResource, DynamicObject, GroupVersionKind, ListParams};

use crate::backend::ClientPool;
use crate::backend::clients::is_auth_error;
use crate::backend::store::intern::Interner;
use crate::backend::store::watch::dynamic_api;

/// Spacing of polls while metrics are served (metrics-server's default
/// resolution is 15 s).
pub const INTERVAL: Duration = Duration::from_secs(15);
/// Spacing of re-checks while metrics are unavailable.
pub const RECHECK: Duration = Duration::from_mins(5);

/// Usage of one pod (summed over its containers) or node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// CPU in millicores.
    pub cpu_m: u32,
    /// Memory in KiB.
    pub mem_kib: u32,
}

impl Usage {
    const fn saturating_add(self, o: Self) -> Self {
        Self {
            cpu_m: self.cpu_m.saturating_add(o.cpu_m),
            mem_kib: self.mem_kib.saturating_add(o.mem_kib),
        }
    }

    /// Usage from a `{cpu, memory}` quantity map; missing or malformed
    /// quantities count as 0.
    pub fn from_map(map: Option<&Value>) -> Self {
        let q = |k: &str| {
            map.and_then(|m| m.get(k))
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        Self {
            cpu_m: cpu_millis(q("cpu")).unwrap_or(0),
            mem_kib: mem_kib(q("memory")).unwrap_or(0),
        }
    }
}

/// What a poller lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricsTarget {
    Pods,
    Nodes,
}

impl MetricsTarget {
    fn api_resource(self) -> ApiResource {
        let (kind, plural) = match self {
            Self::Pods => ("PodMetrics", "pods"),
            Self::Nodes => ("NodeMetrics", "nodes"),
        };
        ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("metrics.k8s.io", "v1beta1", kind),
            plural,
        )
    }
}

/// One object's usage: (namespace, empty for nodes; name; usage).
pub type Entry = (Arc<str>, Box<str>, Usage);

#[derive(Debug)]
pub enum MetricsEvent {
    /// Usage of every listed object, taken at Unix second `at`.
    Sample { at: i64, usage: Vec<Entry> },
    /// Metrics are not served or not readable; the poller re-checks later.
    Unavailable(String),
    /// A failed poll; the poller keeps polling.
    Error(String),
}

/// Poll usage of `target` in `context` (all namespaces when `namespace` is
/// `None`; ignored for nodes). Must be polled on the tokio runtime. Runs
/// forever; drop the stream to stop.
pub fn poll_metrics(
    pool: ClientPool,
    context: String,
    target: MetricsTarget,
    namespace: Option<String>,
) -> impl Stream<Item = MetricsEvent> + Send {
    pool.resilient(
        context,
        move |client| {
            let pods = target == MetricsTarget::Pods;
            let api = dynamic_api(client, &target.api_resource(), pods, namespace.as_deref());
            polls(api, target)
        },
        MetricsEvent::Error,
    )
}

/// Poll forever, the first time right away; ends after a poll whose
/// credentials were rejected, so the client is rebuilt.
fn polls(
    api: Api<DynamicObject>,
    target: MetricsTarget,
) -> impl Stream<Item = MetricsEvent> + Send {
    let state = Some((api, Interner::default(), Duration::ZERO));
    stream::unfold(state, move |state| async move {
        let (api, mut strings, wait) = state?;
        tokio::time::sleep(wait).await;
        let (ev, auth_failed) = match api.list(&ListParams::default()).await {
            Ok(list) => (
                MetricsEvent::Sample {
                    at: now(),
                    usage: list
                        .items
                        .iter()
                        .filter_map(|o| entry(o, target, &mut strings))
                        .collect(),
                },
                false,
            ),
            Err(e) => (classify(&e), is_auth_error(&e)),
        };
        let next = match ev {
            MetricsEvent::Unavailable(_) => RECHECK,
            _ => INTERVAL,
        };
        let state = (!auth_failed).then_some((api, strings, next));
        Some((ev, state))
    })
}

/// A failed list as an event: missing or forbidden metrics are
/// `Unavailable`, anything else an `Error`.
fn classify(e: &kube::Error) -> MetricsEvent {
    match e {
        kube::Error::Api(s) if s.code == 404 || s.code == 503 => {
            MetricsEvent::Unavailable("metrics-server not found".to_owned())
        }
        kube::Error::Api(s) if s.code == 403 => {
            MetricsEvent::Unavailable(format!("forbidden: {}", s.message))
        }
        e => MetricsEvent::Error(e.to_string()),
    }
}

/// One metrics object as an entry; `None` without a name.
fn entry(o: &DynamicObject, target: MetricsTarget, strings: &mut Interner) -> Option<Entry> {
    let name: Box<str> = o.metadata.name.as_deref()?.into();
    let ns = strings.intern(o.metadata.namespace.as_deref().unwrap_or_default());
    let usage = match target {
        MetricsTarget::Nodes => Usage::from_map(o.data.get("usage")),
        MetricsTarget::Pods => o
            .data
            .get("containers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|c| Usage::from_map(c.get("usage")))
            .fold(Usage::default(), Usage::saturating_add),
    };
    Some((ns, name, usage))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Split a quantity into its number and suffix (`"250m"` → `(250.0, "m")`);
/// a decimal exponent (`"1e3"`) is folded into the number.
fn split_quantity(q: &str) -> Option<(f64, &str)> {
    let q = q.trim();
    let end = q
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
        .unwrap_or(q.len());
    let (num, suffix) = q.split_at(end);
    let num: f64 = num.parse().ok()?;
    // `E` alone (or `Ei`) is the exa suffix, `E3` an exponent.
    if let Some(exp) = suffix
        .strip_prefix(['e', 'E'])
        .and_then(|e| e.parse::<i32>().ok())
    {
        return Some((num * 10f64.powi(exp), ""));
    }
    Some((num, suffix))
}

/// Saturating, non-negative `f64` to `u32`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
const fn to_u32(v: f64) -> u32 {
    // `as` saturates and maps NaN to 0.
    v.round().max(0.) as u32
}

/// A CPU quantity in millicores (`"250m"`, `"1.5"`, `"12345678n"`).
pub fn cpu_millis(q: &str) -> Option<u32> {
    let (n, suffix) = split_quantity(q)?;
    let milli = match suffix {
        "n" => n / 1e6,
        "u" => n / 1e3,
        "m" => n,
        "" => n * 1e3,
        "k" => n * 1e6,
        _ => return None,
    };
    Some(to_u32(milli))
}

/// A memory quantity in KiB (`"128Mi"`, `"1G"`, `"4096"`, `"1e9"`).
pub fn mem_kib(q: &str) -> Option<u32> {
    let (n, suffix) = split_quantity(q)?;
    let factor: f64 = match suffix {
        "" => 1.,
        "Ki" => 1024.,
        "Mi" => 1024f64.powi(2),
        "Gi" => 1024f64.powi(3),
        "Ti" => 1024f64.powi(4),
        "Pi" => 1024f64.powi(5),
        "Ei" => 1024f64.powi(6),
        "m" => 1e-3,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        _ => return None,
    };
    Some(to_u32(n * factor / 1024.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::serde_json::json;
    use kube::core::Status;

    #[test]
    fn cpu_quantities() {
        assert_eq!(cpu_millis("250m"), Some(250));
        assert_eq!(cpu_millis("2"), Some(2000));
        assert_eq!(cpu_millis("1.5"), Some(1500));
        assert_eq!(cpu_millis("12345678n"), Some(12));
        assert_eq!(cpu_millis("1500u"), Some(2));
        assert_eq!(cpu_millis("0"), Some(0));
        assert_eq!(cpu_millis("1e3"), Some(1_000_000));
        assert_eq!(cpu_millis("abc"), None);
        assert_eq!(cpu_millis("5Mi"), None);
    }

    #[test]
    fn memory_quantities() {
        assert_eq!(mem_kib("128Mi"), Some(128 * 1024));
        assert_eq!(mem_kib("2Gi"), Some(2 * 1024 * 1024));
        assert_eq!(mem_kib("4096"), Some(4));
        assert_eq!(mem_kib("2048Ki"), Some(2048));
        assert_eq!(mem_kib("1G"), Some(976_563));
        assert_eq!(mem_kib("1e6"), Some(977));
        assert_eq!(mem_kib("100Ei"), Some(u32::MAX), "saturates");
        assert_eq!(mem_kib("x"), None);
    }

    fn metrics_object(ar: &ApiResource, ns: Option<&str>, data: Value) -> DynamicObject {
        let mut o = DynamicObject::new("web-1", ar).data(data);
        o.metadata.namespace = ns.map(str::to_owned);
        o
    }

    #[test]
    fn pod_usage_sums_containers() {
        let ar = MetricsTarget::Pods.api_resource();
        let o = metrics_object(
            &ar,
            Some("default"),
            json!({"containers": [
                {"name": "app", "usage": {"cpu": "100m", "memory": "64Mi"}},
                {"name": "side", "usage": {"cpu": "25000000n", "memory": "16Mi"}},
            ]}),
        );
        let (ns, name, usage) = entry(&o, MetricsTarget::Pods, &mut Interner::default()).unwrap();
        assert_eq!((&*ns, &*name), ("default", "web-1"));
        assert_eq!(
            usage,
            Usage {
                cpu_m: 125,
                mem_kib: 80 * 1024
            }
        );
    }

    #[test]
    fn node_usage() {
        let ar = MetricsTarget::Nodes.api_resource();
        let o = metrics_object(
            &ar,
            None,
            json!({"usage": {"cpu": "1500m", "memory": "2Gi"}}),
        );
        let (ns, _, usage) = entry(&o, MetricsTarget::Nodes, &mut Interner::default()).unwrap();
        assert_eq!(&*ns, "");
        assert_eq!(usage.cpu_m, 1500);
        assert_eq!(usage.mem_kib, 2 * 1024 * 1024);
    }

    fn api_error(code: u16) -> kube::Error {
        kube::Error::Api(Status::failure("nope", "Reason").with_code(code).boxed())
    }

    #[test]
    fn errors_are_classified() {
        assert!(matches!(
            classify(&api_error(404)),
            MetricsEvent::Unavailable(m) if m == "metrics-server not found"
        ));
        assert!(matches!(
            classify(&api_error(503)),
            MetricsEvent::Unavailable(_)
        ));
        assert!(matches!(
            classify(&api_error(403)),
            MetricsEvent::Unavailable(m) if m.starts_with("forbidden")
        ));
        assert!(matches!(classify(&api_error(500)), MetricsEvent::Error(_)));
    }
}
