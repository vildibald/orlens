//! Config rows: config maps, secrets, resource quotas and horizontal pod
//! autoscalers. Config maps and secrets keep no values: rows hold key counts
//! only, and values are fetched on demand into the details drawer.

use std::collections::BTreeMap;
use std::sync::Arc;

use k8s_openapi::api::autoscaling::v2::{
    HorizontalPodAutoscaler, MetricSpec, MetricStatus, MetricTarget, MetricValueStatus,
};
use k8s_openapi::api::core::v1::{ConfigMap, ResourceQuota, Secret};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::serde_json::Value;

use super::{Row, TableConvFactory, Uid, created, name, namespace, sat_u16, sat_u32};
use crate::backend::store::intern::Interner;
use crate::backend::store::table_watch::TableConv;

/// Position of the column called `col` in a Table's column definitions.
fn column(defs: &[Value], col: &str) -> Option<usize> {
    defs.iter()
        .position(|d| d.get("name").and_then(Value::as_str) == Some(col))
}

/// The metadata and cells of a Table row.
fn table_row(row: &Value) -> Option<(ObjectMeta, &[Value])> {
    use k8s_openapi::serde::Deserialize as _;
    let meta = ObjectMeta::deserialize(row.get("object")?.get("metadata")?).ok()?;
    Some((meta, row.get("cells").and_then(Value::as_array)?))
}

/// The key count in a `Data` cell, which the server sends as a number.
fn data_cell(cells: &[Value], at: usize) -> u16 {
    cells
        .get(at)
        .and_then(Value::as_u64)
        .map_or(0, |n| sat_u16(usize::try_from(n).unwrap_or(usize::MAX)))
}

#[derive(Clone, Debug)]
pub struct ConfigMapRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// Number of `data` plus `binaryData` keys.
    pub keys: u16,
    pub created: i64,
}

impl Row for ConfigMapRow {
    type Object = ConfigMap;

    const TABLE: Option<TableConvFactory<Self>> = Some(|| Box::<ConfigMapTable>::default());

    fn from_object(c: ConfigMap, strings: &mut Interner) -> Option<Self> {
        let meta = &c.metadata;
        let keys = c.data.as_ref().map_or(0, BTreeMap::len)
            + c.binary_data.as_ref().map_or(0, BTreeMap::len);
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            keys: sat_u16(keys),
            created: created(meta),
        })
    }
}

row_ids!(ConfigMapRow);

/// [`ConfigMapRow`]s from the rows of a config map Table: no values cross the wire.
pub struct ConfigMapTable {
    data: usize,
}

impl Default for ConfigMapTable {
    /// kubectl's order, for a Table whose column definitions were not seen.
    fn default() -> Self {
        Self { data: 1 }
    }
}

impl TableConv<ConfigMapRow> for ConfigMapTable {
    fn table(&mut self, table: &Value) {
        if let Some(defs) = table.get("columnDefinitions").and_then(Value::as_array) {
            self.data = column(defs, "Data").unwrap_or(1);
        }
    }

    fn row(&mut self, row: &Value, strings: &mut Interner) -> Option<ConfigMapRow> {
        let (meta, cells) = table_row(row)?;
        Some(ConfigMapRow {
            uid: Uid::from_meta(&meta)?,
            name: name(&meta),
            namespace: namespace(&meta, strings),
            keys: data_cell(cells, self.data),
            created: created(&meta),
        })
    }
}

#[derive(Clone, Debug)]
pub struct SecretRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// `Opaque`, `kubernetes.io/tls`, …
    pub kind: Arc<str>,
    pub keys: u16,
    pub created: i64,
}

impl Row for SecretRow {
    type Object = Secret;

    const TABLE: Option<TableConvFactory<Self>> = Some(|| Box::<SecretTable>::default());

    fn from_object(s: Secret, strings: &mut Interner) -> Option<Self> {
        let meta = &s.metadata;
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            kind: strings.intern(s.type_.as_deref().unwrap_or("Opaque")),
            keys: sat_u16(s.data.as_ref().map_or(0, BTreeMap::len)),
            created: created(meta),
        })
    }
}

row_ids!(SecretRow);

/// [`SecretRow`]s from the rows of a secret Table: no values cross the wire.
pub struct SecretTable {
    kind: usize,
    data: usize,
}

impl Default for SecretTable {
    /// kubectl's order, for a Table whose column definitions were not seen.
    fn default() -> Self {
        Self { kind: 1, data: 2 }
    }
}

impl TableConv<SecretRow> for SecretTable {
    fn table(&mut self, table: &Value) {
        if let Some(defs) = table.get("columnDefinitions").and_then(Value::as_array) {
            let d = Self::default();
            self.kind = column(defs, "Type").unwrap_or(d.kind);
            self.data = column(defs, "Data").unwrap_or(d.data);
        }
    }

    fn row(&mut self, row: &Value, strings: &mut Interner) -> Option<SecretRow> {
        let (meta, cells) = table_row(row)?;
        let kind = cells.get(self.kind).and_then(Value::as_str);
        Some(SecretRow {
            uid: Uid::from_meta(&meta)?,
            name: name(&meta),
            namespace: namespace(&meta, strings),
            kind: strings.intern(kind.unwrap_or("Opaque")),
            keys: data_cell(cells, self.data),
            created: created(&meta),
        })
    }
}

/// kubectl-style `cpu: 1/4, memory: 1Gi/8Gi` for the `hard` keys `keep`
/// accepts; `None` if there are none.
fn quota_usage(
    hard: &BTreeMap<String, Quantity>,
    used: Option<&BTreeMap<String, Quantity>>,
    keep: impl Fn(&str) -> bool,
) -> Option<Box<str>> {
    let parts: Vec<String> = hard
        .iter()
        .filter(|(k, _)| keep(k))
        .map(|(k, h)| {
            let u = used.and_then(|u| u.get(k)).map_or("0", |q| q.0.as_str());
            format!("{k}: {u}/{}", h.0)
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(", ").into())
}

#[derive(Clone, Debug)]
pub struct ResourceQuotaRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// Used/hard of every non-`limits.*` resource.
    pub request: Option<Box<str>>,
    /// Used/hard of the `limits.*` resources.
    pub limit: Option<Box<str>>,
    pub created: i64,
}

impl Row for ResourceQuotaRow {
    type Object = ResourceQuota;

    fn from_object(q: ResourceQuota, strings: &mut Interner) -> Option<Self> {
        let meta = &q.metadata;
        let status = q.status.unwrap_or_default();
        // Status mirrors spec once the controller has seen it; before that,
        // fall back to the spec.
        let hard = status
            .hard
            .or_else(|| q.spec.and_then(|s| s.hard))
            .unwrap_or_default();
        let used = status.used.as_ref();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            request: quota_usage(&hard, used, |k| !k.starts_with("limits.")),
            limit: quota_usage(&hard, used, |k| k.starts_with("limits.")),
            created: created(meta),
        })
    }
}

row_ids!(ResourceQuotaRow);

/// The value `target` is measured in: `80%`, `500m` or `1k`.
fn target_value(t: &MetricTarget) -> Option<String> {
    match t.type_.as_str() {
        "Utilization" => t.average_utilization.map(|u| format!("{u}%")),
        "AverageValue" => t.average_value.as_ref().map(|q| q.0.clone()),
        _ => t.value.as_ref().map(|q| q.0.clone()),
    }
}

/// The current value in the same unit as `t`.
fn current_value(c: &MetricValueStatus, t: &MetricTarget) -> Option<String> {
    match t.type_.as_str() {
        "Utilization" => c.average_utilization.map(|u| format!("{u}%")),
        "AverageValue" => c.average_value.as_ref().map(|q| q.0.clone()),
        _ => c.value.as_ref().map(|q| q.0.clone()),
    }
}

/// (type, metric name, target) of a spec metric.
fn spec_metric(m: &MetricSpec) -> Option<(&str, &str, &MetricTarget)> {
    let (name, target) = if let Some(r) = &m.resource {
        (r.name.as_str(), &r.target)
    } else if let Some(r) = &m.container_resource {
        (r.name.as_str(), &r.target)
    } else if let Some(p) = &m.pods {
        (p.metric.name.as_str(), &p.target)
    } else if let Some(o) = &m.object {
        (o.metric.name.as_str(), &o.target)
    } else {
        let e = m.external.as_ref()?;
        (e.metric.name.as_str(), &e.target)
    };
    Some((m.type_.as_str(), name, target))
}

/// (type, metric name, current) of a status metric.
fn status_metric(m: &MetricStatus) -> Option<(&str, &str, &MetricValueStatus)> {
    let (name, current) = if let Some(r) = &m.resource {
        (r.name.as_str(), &r.current)
    } else if let Some(r) = &m.container_resource {
        (r.name.as_str(), &r.current)
    } else if let Some(p) = &m.pods {
        (p.metric.name.as_str(), &p.current)
    } else if let Some(o) = &m.object {
        (o.metric.name.as_str(), &o.current)
    } else {
        let e = m.external.as_ref()?;
        (e.metric.name.as_str(), &e.current)
    };
    Some((m.type_.as_str(), name, current))
}

#[derive(Clone, Debug)]
pub struct HpaRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// `Deployment/web`.
    pub reference: Box<str>,
    /// First metric as `cpu: 40%/80%`, then `+ N more…`.
    pub targets: Option<Box<str>>,
    pub min: u32,
    pub max: u32,
    pub replicas: u32,
    pub created: i64,
}

impl Row for HpaRow {
    type Object = HorizontalPodAutoscaler;

    fn from_object(h: HorizontalPodAutoscaler, strings: &mut Interner) -> Option<Self> {
        let meta = &h.metadata;
        let spec = h.spec;
        let status = h.status.unwrap_or_default();
        let metrics: Vec<_> = spec
            .metrics
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter_map(spec_metric)
            .collect();
        let current: Vec<_> = status
            .current_metrics
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter_map(status_metric)
            .collect();
        let targets = metrics.first().map(|&(kind, metric, target)| {
            let now = current
                .iter()
                .find(|(k, m, _)| *k == kind && *m == metric)
                .and_then(|(_, _, c)| current_value(c, target))
                .unwrap_or_else(|| "<unknown>".to_owned());
            let want = target_value(target).unwrap_or_else(|| "<unknown>".to_owned());
            let first = format!("{metric}: {now}/{want}");
            match metrics.len() - 1 {
                0 => first.into(),
                more => format!("{first} + {more} more…").into(),
            }
        });
        let r = &spec.scale_target_ref;
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            reference: format!("{}/{}", r.kind, r.name).into(),
            targets,
            min: sat_u32(spec.min_replicas.unwrap_or(1)),
            max: sat_u32(spec.max_replicas),
            replicas: sat_u32(status.current_replicas.unwrap_or(0)),
            created: created(meta),
        })
    }
}

row_ids!(HpaRow);

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::autoscaling::v2::{
        CrossVersionObjectReference, HorizontalPodAutoscalerSpec, HorizontalPodAutoscalerStatus,
        ResourceMetricSource, ResourceMetricStatus,
    };
    use k8s_openapi::api::core::v1::{ResourceQuotaSpec, ResourceQuotaStatus};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    fn meta() -> ObjectMeta {
        ObjectMeta {
            uid: Some("u".to_owned()),
            ..Default::default()
        }
    }

    fn quantities(kv: &[(&str, &str)]) -> BTreeMap<String, Quantity> {
        kv.iter()
            .map(|(k, v)| ((*k).to_owned(), Quantity((*v).to_owned())))
            .collect()
    }

    #[test]
    fn quota_splits_requests_and_limits() {
        let q = ResourceQuota {
            metadata: meta(),
            spec: None,
            status: Some(ResourceQuotaStatus {
                hard: Some(quantities(&[
                    ("cpu", "4"),
                    ("memory", "8Gi"),
                    ("limits.cpu", "8"),
                ])),
                used: Some(quantities(&[("cpu", "1"), ("limits.cpu", "2")])),
            }),
        };
        let row = ResourceQuotaRow::from_object(q, &mut Interner::default()).unwrap();
        assert_eq!(row.request.as_deref(), Some("cpu: 1/4, memory: 0/8Gi"));
        assert_eq!(row.limit.as_deref(), Some("limits.cpu: 2/8"));
    }

    #[test]
    fn quota_without_status_uses_spec() {
        let q = ResourceQuota {
            metadata: meta(),
            spec: Some(ResourceQuotaSpec {
                hard: Some(quantities(&[("pods", "10")])),
                ..Default::default()
            }),
            status: None,
        };
        let row = ResourceQuotaRow::from_object(q, &mut Interner::default()).unwrap();
        assert_eq!(row.request.as_deref(), Some("pods: 0/10"));
        assert_eq!(row.limit, None);
    }

    fn cpu_target(utilization: i32) -> MetricSpec {
        MetricSpec {
            type_: "Resource".to_owned(),
            resource: Some(ResourceMetricSource {
                name: "cpu".to_owned(),
                target: MetricTarget {
                    type_: "Utilization".to_owned(),
                    average_utilization: Some(utilization),
                    ..Default::default()
                },
            }),
            ..Default::default()
        }
    }

    #[test]
    fn hpa_targets_and_replicas() {
        let hpa = HorizontalPodAutoscaler {
            metadata: meta(),
            spec: HorizontalPodAutoscalerSpec {
                scale_target_ref: CrossVersionObjectReference {
                    kind: "Deployment".to_owned(),
                    name: "web".to_owned(),
                    ..Default::default()
                },
                min_replicas: None,
                max_replicas: 5,
                metrics: Some(vec![cpu_target(80), cpu_target(90)]),
                ..Default::default()
            },
            status: Some(HorizontalPodAutoscalerStatus {
                current_replicas: Some(2),
                current_metrics: Some(vec![MetricStatus {
                    type_: "Resource".to_owned(),
                    resource: Some(ResourceMetricStatus {
                        name: "cpu".to_owned(),
                        current: MetricValueStatus {
                            average_utilization: Some(40),
                            ..Default::default()
                        },
                    }),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
        };
        let row = HpaRow::from_object(hpa, &mut Interner::default()).unwrap();
        assert_eq!(&*row.reference, "Deployment/web");
        assert_eq!(row.targets.as_deref(), Some("cpu: 40%/80% + 1 more…"));
        assert_eq!((row.min, row.max, row.replicas), (1, 5, 2));
    }

    #[test]
    fn hpa_without_current_metrics_is_unknown() {
        let hpa = HorizontalPodAutoscaler {
            metadata: meta(),
            spec: HorizontalPodAutoscalerSpec {
                max_replicas: 3,
                metrics: Some(vec![cpu_target(80)]),
                ..Default::default()
            },
            status: None,
        };
        let row = HpaRow::from_object(hpa, &mut Interner::default()).unwrap();
        assert_eq!(row.targets.as_deref(), Some("cpu: <unknown>/80%"));
    }

    #[test]
    fn secret_and_config_map_tables_become_rows() {
        use k8s_openapi::serde_json::json;
        let meta = json!({
            "name": "tls", "namespace": "shop",
            "uid": "0f8b3c2a-1d4e-4f5a-9b6c-7d8e9fa0b1c2",
            "creationTimestamp": "2024-01-01T00:00:00Z",
        });
        let mut s = Interner::default();

        let mut conv = SecretTable::default();
        conv.table(&json!({"columnDefinitions": [
            {"name": "Name"}, {"name": "Type"}, {"name": "Data"}, {"name": "Age"}
        ]}));
        let row =
            json!({"cells": ["tls", "kubernetes.io/tls", 2, "5d"], "object": {"metadata": meta}});
        let r = conv.row(&row, &mut s).unwrap();
        assert_eq!(
            (&*r.name, &*r.namespace, &*r.kind),
            ("tls", "shop", "kubernetes.io/tls")
        );
        assert_eq!((r.keys, r.created), (2, 1_704_067_200));

        let mut conv = ConfigMapTable::default();
        conv.table(&json!({"columnDefinitions": [
            {"name": "Name"}, {"name": "Data"}, {"name": "Age"}
        ]}));
        let row = json!({"cells": ["tls", 3, "5d"], "object": {"metadata": meta}});
        assert_eq!(conv.row(&row, &mut s).unwrap().keys, 3);
    }
}
