//! What the details drawer shows of one fetched object, read from its JSON
//! form so typed kinds and `DynamicObject`s share one path. Built on the
//! tokio thread when a row is selected and dropped when the drawer closes.

use k8s_openapi::api::core::v1::Event;
use k8s_openapi::jiff::Timestamp;
use k8s_openapi::serde_json::{Map, Value};

use super::rows::{created, secs};

/// Annotation left out of the drawer: long, and already in the YAML.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// Most events the drawer lists.
pub const MAX_EVENTS: usize = 50;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Owner {
    pub kind: String,
    pub name: String,
    pub controller: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Condition {
    pub kind: String,
    pub status: String,
    pub reason: String,
    pub message: String,
    /// Unix seconds, 0 if unknown.
    pub last_transition: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Container {
    pub name: String,
    pub image: String,
    pub init: bool,
    pub ready: bool,
    pub restarts: i64,
    /// `Running`, `Waiting: CrashLoopBackOff`, `Terminated: Completed`, …;
    /// empty if the container has no status yet.
    pub state: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct EventInfo {
    pub kind: String,
    pub reason: String,
    pub message: String,
    pub count: i32,
    /// Unix seconds, 0 if unknown.
    pub last_seen: i64,
}

/// A titled list of key/value rows the drawer shows for some kinds (e.g.
/// a Gateway's listeners).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub rows: Vec<(String, String)>,
}

impl Section {
    pub fn new(title: &str, rows: Vec<(String, String)>) -> Self {
        Self {
            title: title.to_owned(),
            rows,
        }
    }
}

/// The object's details, minus events and kind-specific data.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ObjectDetails {
    pub uid: String,
    /// Unix seconds, 0 if unknown.
    pub created: i64,
    pub resource_version: String,
    pub generation: Option<i64>,
    pub finalizers: Vec<String>,
    pub labels: Vec<(String, String)>,
    pub annotations: Vec<(String, String)>,
    pub owners: Vec<Owner>,
    pub conditions: Vec<Condition>,
    pub containers: Vec<Container>,
    /// Kind-specific sections, e.g. for Gateway API objects.
    pub sections: Vec<Section>,
}

fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn array_at<'a>(v: Option<&'a Value>, key: &str) -> &'a [Value] {
    v.and_then(|v| v.get(key))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Unix seconds of an RFC 3339 timestamp field, 0 if absent or malformed.
fn time_at(v: &Value, key: &str) -> i64 {
    str_at(v, key)
        .parse::<Timestamp>()
        .map_or(0, Timestamp::as_second)
}

/// String map (labels, annotations) as pairs sorted by key.
fn string_map(v: Option<&Value>) -> Vec<(String, String)> {
    let mut pairs: Vec<_> = v
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
        .collect();
    pairs.sort_unstable();
    pairs
}

impl ObjectDetails {
    pub fn from_value(obj: &Value) -> Self {
        let meta = obj.get("metadata").unwrap_or(&Value::Null);
        let mut annotations = string_map(meta.get("annotations"));
        annotations.retain(|(k, _)| k != LAST_APPLIED);
        Self {
            uid: str_at(meta, "uid").to_owned(),
            created: time_at(meta, "creationTimestamp"),
            resource_version: str_at(meta, "resourceVersion").to_owned(),
            generation: meta.get("generation").and_then(Value::as_i64),
            finalizers: array_at(Some(meta), "finalizers")
                .iter()
                .filter_map(|f| f.as_str().map(str::to_owned))
                .collect(),
            labels: string_map(meta.get("labels")),
            annotations,
            owners: array_at(Some(meta), "ownerReferences")
                .iter()
                .map(|o| Owner {
                    kind: str_at(o, "kind").to_owned(),
                    name: str_at(o, "name").to_owned(),
                    controller: o.get("controller").and_then(Value::as_bool) == Some(true),
                })
                .collect(),
            conditions: array_at(obj.get("status"), "conditions")
                .iter()
                .map(|c| Condition {
                    kind: str_at(c, "type").to_owned(),
                    status: str_at(c, "status").to_owned(),
                    reason: str_at(c, "reason").to_owned(),
                    message: str_at(c, "message").to_owned(),
                    last_transition: time_at(c, "lastTransitionTime"),
                })
                .collect(),
            containers: containers(obj),
            sections: crate::backend::gateway::detail_sections(obj),
        }
    }
}

/// Init containers then containers of a pod spec, joined with their
/// statuses by name; empty for objects without `spec.containers`.
fn containers(obj: &Value) -> Vec<Container> {
    let (spec, status) = (obj.get("spec"), obj.get("status"));
    let group = |init: bool, specs: &str, statuses: &str| {
        let statuses = array_at(status, statuses);
        array_at(spec, specs).iter().map(move |c| {
            let name = str_at(c, "name");
            let st = statuses.iter().find(|s| str_at(s, "name") == name);
            Container {
                name: name.to_owned(),
                image: str_at(c, "image").to_owned(),
                init,
                ready: st.and_then(|s| s.get("ready")).and_then(Value::as_bool) == Some(true),
                restarts: st
                    .and_then(|s| s.get("restartCount"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                state: st
                    .and_then(|s| s.get("state"))
                    .map(state)
                    .unwrap_or_default(),
            }
        })
    };
    group(true, "initContainers", "initContainerStatuses")
        .chain(group(false, "containers", "containerStatuses"))
        .collect()
}

/// A container state object as `Running`, `Waiting: <reason>` or
/// `Terminated: <reason>`.
fn state(s: &Value) -> String {
    let Some((phase, detail)) = s.as_object().and_then(|m| m.iter().next()) else {
        return String::new();
    };
    let mut phase = phase.clone();
    if let Some(first) = phase.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    match str_at(detail, "reason") {
        "" => phase,
        r => format!("{phase}: {r}"),
    }
}

impl EventInfo {
    pub fn from_event(e: &Event) -> Self {
        let last_seen = [
            secs(e.last_timestamp.as_ref()),
            e.event_time.as_ref().map_or(0, |t| t.0.as_second()),
            secs(e.first_timestamp.as_ref()),
            created(&e.metadata),
        ]
        .into_iter()
        .find(|&s| s != 0)
        .unwrap_or(0);
        Self {
            kind: e.type_.clone().unwrap_or_default(),
            reason: e.reason.clone().unwrap_or_default(),
            message: e.message.clone().unwrap_or_default(),
            count: e.count.unwrap_or(1),
            last_seen,
        }
    }
}

/// Newest first, at most [`MAX_EVENTS`].
pub fn events(list: &[Event]) -> Vec<EventInfo> {
    let mut out: Vec<EventInfo> = list.iter().map(EventInfo::from_event).collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.last_seen));
    out.truncate(MAX_EVENTS);
    out
}

/// The object as YAML; `metadata.managedFields` only if `managed_fields`.
/// Keys keep the API server's order (`apiVersion`, `kind`, `metadata`,
/// `spec`, `status`).
pub fn yaml(mut obj: Value, managed_fields: bool) -> String {
    if !managed_fields && let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.shift_remove("managedFields");
    }
    // An object without apiVersion/kind first (e.g. a typed object with
    // empty TypeMeta) still starts with them when they are present.
    if let Value::Object(m) = &mut obj {
        let mut ordered = Map::new();
        for k in ["apiVersion", "kind"] {
            // `shift_remove` keeps the other keys in order.
            if let Some(v) = m.shift_remove(k) {
                ordered.insert(k.to_owned(), v);
            }
        }
        ordered.append(m);
        *m = ordered;
    }
    serde_yaml_ng::to_string(&obj).unwrap_or_else(|e| format!("# cannot render YAML: {e}\n"))
}

#[cfg(test)]
mod tests {
    use k8s_openapi::serde_json::json;

    use super::*;

    fn pod() -> Value {
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": "web-1",
                "uid": "u-1",
                "resourceVersion": "42",
                "creationTimestamp": "1970-01-01T00:01:40Z",
                "labels": {"b": "2", "a": "1"},
                "annotations": {LAST_APPLIED: "{...}", "note": "hi"},
                "ownerReferences": [{"kind": "ReplicaSet", "name": "web", "controller": true}],
                "managedFields": [{"manager": "kubectl"}],
            },
            "spec": {
                "initContainers": [{"name": "init", "image": "busybox"}],
                "containers": [
                    {"name": "app", "image": "nginx:1"},
                    {"name": "side", "image": "envoy"},
                ],
            },
            "status": {
                "conditions": [{"type": "Ready", "status": "False", "reason": "ContainersNotReady",
                                "lastTransitionTime": "1970-01-01T00:03:20Z"}],
                "initContainerStatuses": [{"name": "init", "ready": false, "restartCount": 0,
                    "state": {"terminated": {"reason": "Completed"}}}],
                "containerStatuses": [
                    {"name": "side", "ready": false, "restartCount": 3,
                     "state": {"waiting": {"reason": "CrashLoopBackOff"}}},
                    {"name": "app", "ready": true, "restartCount": 0,
                     "state": {"running": {"startedAt": "1970-01-01T00:03:20Z"}}},
                ],
            },
        })
    }

    #[test]
    fn pod_details() {
        let d = ObjectDetails::from_value(&pod());
        assert_eq!(d.uid, "u-1");
        assert_eq!(d.created, 100);
        assert_eq!(d.resource_version, "42");
        assert_eq!(
            d.labels,
            [("a".into(), "1".into()), ("b".into(), "2".into())]
        );
        assert_eq!(d.annotations, [("note".into(), "hi".into())]);
        assert_eq!(
            d.owners,
            [Owner {
                kind: "ReplicaSet".into(),
                name: "web".into(),
                controller: true
            }]
        );
        assert_eq!(d.conditions[0].kind, "Ready");
        assert_eq!(d.conditions[0].status, "False");
        assert_eq!(d.conditions[0].last_transition, 200);
        let c: Vec<_> = d
            .containers
            .iter()
            .map(|c| {
                (
                    c.name.as_str(),
                    c.init,
                    c.ready,
                    c.restarts,
                    c.state.as_str(),
                )
            })
            .collect();
        assert_eq!(
            c,
            [
                ("init", true, false, 0, "Terminated: Completed"),
                ("app", false, true, 0, "Running"),
                ("side", false, false, 3, "Waiting: CrashLoopBackOff"),
            ]
        );
    }

    #[test]
    fn custom_resource_without_status() {
        let d = ObjectDetails::from_value(&json!({
            "apiVersion": "example.com/v1",
            "kind": "Widget",
            "metadata": {"name": "w", "uid": "u", "generation": 3},
            "spec": {"size": 1},
        }));
        assert_eq!(d.generation, Some(3));
        assert_eq!(d.conditions, []);
        assert_eq!(d.containers, []);
        assert_eq!(d.owners, []);
    }

    #[test]
    fn yaml_drops_managed_fields_and_leads_with_type() {
        let mut obj = pod();
        // Typed objects may serialize metadata before apiVersion/kind.
        let m = obj.as_object_mut().unwrap();
        let api = m.shift_remove("apiVersion").unwrap();
        m.insert("apiVersion".into(), api);
        let y = yaml(obj.clone(), false);
        assert!(
            y.starts_with("apiVersion: v1\nkind: Pod\nmetadata:\n"),
            "{y}"
        );
        assert!(!y.contains("managedFields"));
        assert!(y.contains("CrashLoopBackOff"));
        let y = yaml(obj, true);
        assert!(y.contains("managedFields:\n  - manager: kubectl\n"), "{y}");
    }

    #[test]
    fn events_newest_first_and_capped() {
        use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
        let list: Vec<Event> = (0..60)
            .map(|i| Event {
                last_timestamp: Some(Time(Timestamp::from_second(i).unwrap())),
                reason: Some(format!("r{i}")),
                ..Default::default()
            })
            .collect();
        let e = events(&list);
        assert_eq!(e.len(), MAX_EVENTS);
        assert_eq!(e[0].reason, "r59");
        assert_eq!(e[0].count, 1);
    }
}
