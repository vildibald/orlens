//! Gateway API (`gateway.networking.k8s.io`): which kinds the Network section
//! lists, their table columns and their details-drawer sections. The kinds
//! are CRDs, so they are shown through dynamic views; this only picks what
//! those views show.

use std::collections::HashSet;
use std::fmt::Write as _;

use k8s_openapi::serde_json::Value;

use crate::backend::discovery::ApiResourceInfo;
use crate::backend::store::details::Section;
use crate::backend::store::rows::{ColType, PrinterColumn};

/// The standard API group.
pub const GROUP: &str = "gateway.networking.k8s.io";
/// The experimental API group (`XListenerSet`, …).
pub const EXPERIMENTAL_GROUP: &str = "gateway.networking.x-k8s.io";

/// Most backends a table cell lists before `+ N more…`.
const MAX_BACKENDS: usize = 3;

/// Known kinds and their Network section titles, in sidebar order.
const KINDS: &[(&str, &str)] = &[
    ("GatewayClass", "Gateway Classes"),
    ("Gateway", "Gateways"),
    ("HTTPRoute", "HTTP Routes"),
    ("GRPCRoute", "GRPC Routes"),
    ("TLSRoute", "TLS Routes"),
    ("TCPRoute", "TCP Routes"),
    ("UDPRoute", "UDP Routes"),
    ("ReferenceGrant", "Reference Grants"),
    ("BackendTLSPolicy", "Backend TLS Policies"),
    ("XListenerSet", "Listener Sets"),
    ("XBackendTrafficPolicy", "Backend Traffic Policies"),
];

/// Whether `group` is a Gateway API group.
pub fn is_gateway(group: &str) -> bool {
    group == GROUP || group == EXPERIMENTAL_GROUP
}

/// The Network section title of `kind`; the kind itself if unknown.
pub fn title(kind: &str) -> String {
    KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or_else(|| kind.to_owned(), |(_, t)| (*t).to_owned())
}

/// Sidebar position of `kind`; unknown kinds go last.
fn order(kind: &str) -> usize {
    KINDS
        .iter()
        .position(|(k, _)| *k == kind)
        .unwrap_or(KINDS.len())
}

/// The Gateway API resources of `list` with their titles, in sidebar order.
/// A kind served by both groups keeps both, the experimental one marked.
pub fn network_items(list: &[ApiResourceInfo]) -> Vec<(&ApiResourceInfo, String)> {
    let mut items: Vec<&ApiResourceInfo> = list.iter().filter(|r| is_gateway(&r.group)).collect();
    items.sort_by(|a, b| {
        (order(&a.kind), &a.kind, a.group != GROUP).cmp(&(
            order(&b.kind),
            &b.kind,
            b.group != GROUP,
        ))
    });
    let standard: HashSet<&str> = items
        .iter()
        .filter(|r| r.group == GROUP)
        .map(|r| r.kind.as_str())
        .collect();
    items
        .into_iter()
        .map(|r| {
            let mut t = title(&r.kind);
            if r.group != GROUP && standard.contains(r.kind.as_str()) {
                t.push_str(" (experimental)");
            }
            (r, t)
        })
        .collect()
}

/// `.status.conditions[?(@.type=="<ty>")].status`.
fn condition(name: &str, ty: &str) -> PrinterColumn {
    PrinterColumn::new(
        name,
        &format!(".status.conditions[?(@.type==\"{ty}\")].status"),
        ColType::Status,
    )
}

/// The table columns of a Gateway API resource, beyond name, namespace and
/// age; `None` for other resources and unknown kinds.
pub fn columns(info: &ApiResourceInfo) -> Option<Vec<PrinterColumn>> {
    use ColType::{Integer, Status, String as Str};
    if !is_gateway(&info.group) {
        return None;
    }
    let hostnames = || PrinterColumn::new("Hostnames", ".spec.hostnames[*]", Str);
    let parents = || PrinterColumn::derived("Parents", Str, route_parents);
    let backends = || PrinterColumn::derived("Backends", Str, route_backends);
    let accepted = || PrinterColumn::derived("Accepted", Status, parents_accepted);
    Some(match info.kind.as_str() {
        "GatewayClass" => vec![
            PrinterColumn::new("Controller", ".spec.controllerName", Str),
            condition("Accepted", "Accepted"),
            PrinterColumn::new("Description", ".spec.description", Str),
        ],
        "Gateway" => vec![
            PrinterColumn::new("Class", ".spec.gatewayClassName", Str),
            PrinterColumn::derived("Listeners", Str, |o| listeners(o.get("spec"))),
            PrinterColumn::new("Addresses", ".status.addresses[*].value", Str),
            PrinterColumn::derived("Routes", Integer, attached_routes),
            condition("Programmed", "Programmed"),
        ],
        "HTTPRoute" | "GRPCRoute" => vec![
            hostnames(),
            parents(),
            backends(),
            PrinterColumn::derived("Rules", Integer, rule_count),
            accepted(),
        ],
        "TLSRoute" => vec![hostnames(), parents(), backends(), accepted()],
        "TCPRoute" | "UDPRoute" => vec![parents(), backends(), accepted()],
        "ReferenceGrant" => vec![
            PrinterColumn::derived("From", Str, grant_from),
            PrinterColumn::derived("To", Str, grant_to),
        ],
        "BackendTLSPolicy" => vec![
            PrinterColumn::derived("Targets", Str, policy_targets),
            PrinterColumn::new("Hostname", ".spec.validation.hostname", Str),
            accepted(),
        ],
        "XListenerSet" => vec![
            PrinterColumn::new("Parent", ".spec.parentRef.name", Str),
            PrinterColumn::derived("Listeners", Str, |o| listeners(o.get("spec"))),
            condition("Accepted", "Accepted"),
        ],
        _ => return None,
    })
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn array_at<'a>(v: Option<&'a Value>, key: &str) -> &'a [Value] {
    v.and_then(|v| v.get(key))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `None` for an empty list, else the items comma-joined.
fn joined(items: &[String]) -> Option<String> {
    (!items.is_empty()).then(|| items.join(","))
}

/// `http:80/HTTP,https:443/HTTPS` of `spec.listeners`.
fn listeners(spec: Option<&Value>) -> Option<String> {
    joined(
        &array_at(spec, "listeners")
            .iter()
            .map(|l| {
                format!(
                    "{}:{}/{}",
                    str_at(l, "name").unwrap_or("-"),
                    l.get("port").map_or_else(|| "-".to_owned(), scalar),
                    str_at(l, "protocol").unwrap_or("-"),
                )
            })
            .collect::<Vec<_>>(),
    )
}

/// Routes attached to all listeners, as the gateway reports them.
fn attached_routes(obj: &Value) -> Option<String> {
    let listeners = array_at(obj.get("status"), "listeners");
    (!listeners.is_empty()).then(|| {
        listeners
            .iter()
            .filter_map(|l| l.get("attachedRoutes").and_then(Value::as_i64))
            .sum::<i64>()
            .to_string()
    })
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A parent or ancestor reference: `gw`, `ns/gw`, `gw:section`, or
/// `Service/mesh-svc` for a kind other than Gateway.
fn parent_ref(r: &Value) -> String {
    let mut s = String::new();
    if let Some(kind) = str_at(r, "kind").filter(|k| *k != "Gateway") {
        s.push_str(kind);
        s.push('/');
    }
    if let Some(ns) = str_at(r, "namespace") {
        s.push_str(ns);
        s.push('/');
    }
    s.push_str(str_at(r, "name").unwrap_or("-"));
    if let Some(section) = str_at(r, "sectionName") {
        s.push(':');
        s.push_str(section);
    }
    if let Some(port) = r.get("port").filter(|p| !p.is_null()) {
        s.push(':');
        s.push_str(&scalar(port));
    }
    s
}

/// A backend reference: `svc:80`, `ns/svc:80`, or `Kind/name` for a kind
/// other than Service.
fn backend_ref(r: &Value) -> String {
    let mut s = String::new();
    if let Some(kind) = str_at(r, "kind").filter(|k| *k != "Service") {
        s.push_str(kind);
        s.push('/');
    }
    if let Some(ns) = str_at(r, "namespace") {
        s.push_str(ns);
        s.push('/');
    }
    s.push_str(str_at(r, "name").unwrap_or("-"));
    if let Some(port) = r.get("port").filter(|p| !p.is_null()) {
        s.push(':');
        s.push_str(&scalar(port));
    }
    s
}

fn route_parents(obj: &Value) -> Option<String> {
    joined(
        &array_at(obj.get("spec"), "parentRefs")
            .iter()
            .map(parent_ref)
            .collect::<Vec<_>>(),
    )
}

/// Distinct backends of all rules, at most [`MAX_BACKENDS`] then `+ N more…`.
fn route_backends(obj: &Value) -> Option<String> {
    let mut seen = HashSet::new();
    let all: Vec<String> = array_at(obj.get("spec"), "rules")
        .iter()
        .flat_map(|r| array_at(Some(r), "backendRefs"))
        .map(backend_ref)
        .filter(|b| seen.insert(b.clone()))
        .collect();
    if all.is_empty() {
        return None;
    }
    let shown = all[..all.len().min(MAX_BACKENDS)].join(",");
    Some(match all.len().saturating_sub(MAX_BACKENDS) {
        0 => shown,
        more => format!("{shown} + {more} more…"),
    })
}

fn rule_count(obj: &Value) -> Option<String> {
    obj.get("spec")
        .and_then(|s| s.get("rules"))
        .and_then(Value::as_array)
        .map(|r| r.len().to_string())
}

/// Whether `entry` (a route parent or policy ancestor status) has condition
/// `ty` with status `True`.
fn has_true(entry: &Value, ty: &str) -> bool {
    array_at(Some(entry), "conditions")
        .iter()
        .any(|c| str_at(c, "type") == Some(ty) && str_at(c, "status") == Some("True"))
}

/// `status.parents` of a route, or `status.ancestors` of a policy.
fn parent_statuses(obj: &Value) -> &[Value] {
    let status = obj.get("status");
    let parents = array_at(status, "parents");
    if parents.is_empty() {
        array_at(status, "ancestors")
    } else {
        parents
    }
}

/// `True` if every reported parent accepted the route, `False` if none did,
/// else `accepted/total`; empty if no parent reported yet.
fn parents_accepted(obj: &Value) -> Option<String> {
    let parents = parent_statuses(obj);
    let ok = parents.iter().filter(|p| has_true(p, "Accepted")).count();
    match (ok, parents.len()) {
        (_, 0) => None,
        (ok, n) if ok == n => Some("True".to_owned()),
        (0, _) => Some("False".to_owned()),
        (ok, n) => Some(format!("{ok}/{n}")),
    }
}

/// `HTTPRoute@apps,GRPCRoute@apps` of a reference grant's `from`.
fn grant_from(obj: &Value) -> Option<String> {
    joined(
        &array_at(obj.get("spec"), "from")
            .iter()
            .map(|f| {
                format!(
                    "{}@{}",
                    str_at(f, "kind").unwrap_or("-"),
                    str_at(f, "namespace").unwrap_or("-")
                )
            })
            .collect::<Vec<_>>(),
    )
}

/// `Service,Secret/cert` of a reference grant's `to`.
fn grant_to(obj: &Value) -> Option<String> {
    joined(
        &array_at(obj.get("spec"), "to")
            .iter()
            .map(|t| {
                let kind = str_at(t, "kind").unwrap_or("-");
                str_at(t, "name").map_or_else(|| kind.to_owned(), |n| format!("{kind}/{n}"))
            })
            .collect::<Vec<_>>(),
    )
}

/// `Service/web,Service/api:https` of a policy's `targetRefs`.
fn policy_targets(obj: &Value) -> Option<String> {
    joined(
        &array_at(obj.get("spec"), "targetRefs")
            .iter()
            .map(|t| {
                let mut s = format!(
                    "{}/{}",
                    str_at(t, "kind").unwrap_or("-"),
                    str_at(t, "name").unwrap_or("-")
                );
                if let Some(section) = str_at(t, "sectionName") {
                    s.push(':');
                    s.push_str(section);
                }
                s
            })
            .collect::<Vec<_>>(),
    )
}

/// `Accepted=True, ResolvedRefs=False (BackendNotFound)`: every condition,
/// with the reason of those not `True`.
fn conditions(entry: &Value) -> String {
    array_at(Some(entry), "conditions")
        .iter()
        .map(|c| {
            let (ty, status) = (
                str_at(c, "type").unwrap_or("-"),
                str_at(c, "status").unwrap_or("Unknown"),
            );
            let mut s = format!("{ty}={status}");
            if let Some(reason) = str_at(c, "reason").filter(|_| status != "True") {
                let _ = write!(s, " ({reason})");
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Kind-specific details-drawer sections of a Gateway API object; empty for
/// other objects.
pub fn detail_sections(obj: &Value) -> Vec<Section> {
    let group = str_at(obj, "apiVersion")
        .and_then(|v| v.split_once('/'))
        .map_or("", |(g, _)| g);
    if !is_gateway(group) {
        return Vec::new();
    }
    let sections = match str_at(obj, "kind").unwrap_or_default() {
        "Gateway" | "XListenerSet" => vec![listener_section(obj), addresses_section(obj)],
        "HTTPRoute" | "GRPCRoute" | "TLSRoute" | "TCPRoute" | "UDPRoute" => {
            vec![parents_section(obj, "Parents"), rules_section(obj)]
        }
        "GatewayClass" => vec![Section::new(
            "Parameters",
            obj.get("spec")
                .and_then(|s| s.get("parametersRef"))
                .map(|p| ("Reference".to_owned(), parent_ref(p)))
                .into_iter()
                .collect(),
        )],
        "ReferenceGrant" => grant_sections(obj),
        "BackendTLSPolicy" => vec![parents_section(obj, "Ancestors"), validation_section(obj)],
        _ => Vec::new(),
    };
    sections
        .into_iter()
        .filter(|s| !s.rows.is_empty())
        .collect()
}

/// One row per listener: protocol, port, hostname, TLS, attached routes and
/// conditions.
fn listener_section(obj: &Value) -> Section {
    let statuses = array_at(obj.get("status"), "listeners");
    let rows = array_at(obj.get("spec"), "listeners")
        .iter()
        .map(|l| {
            let name = str_at(l, "name").unwrap_or("-");
            let mut parts = vec![format!(
                "{} :{}",
                str_at(l, "protocol").unwrap_or("-"),
                l.get("port").map_or_else(|| "-".to_owned(), scalar)
            )];
            parts.extend(str_at(l, "hostname").map(str::to_owned));
            if let Some(tls) = l.get("tls") {
                let mode = str_at(tls, "mode").unwrap_or("Terminate");
                let certs: Vec<String> = array_at(Some(tls), "certificateRefs")
                    .iter()
                    .map(backend_ref)
                    .collect();
                parts.push(if certs.is_empty() {
                    format!("TLS {mode}")
                } else {
                    format!("TLS {mode} ({})", certs.join(", "))
                });
            }
            if let Some(st) = statuses.iter().find(|s| str_at(s, "name") == Some(name)) {
                if let Some(n) = st.get("attachedRoutes").and_then(Value::as_i64) {
                    parts.push(format!("{n} routes"));
                }
                let conds = conditions(st);
                if !conds.is_empty() {
                    parts.push(conds);
                }
            }
            (name.to_owned(), parts.join(" · "))
        })
        .collect();
    Section::new("Listeners", rows)
}

fn addresses_section(obj: &Value) -> Section {
    let rows = array_at(obj.get("status"), "addresses")
        .iter()
        .map(|a| {
            (
                str_at(a, "type").unwrap_or("IPAddress").to_owned(),
                str_at(a, "value").unwrap_or("-").to_owned(),
            )
        })
        .collect();
    Section::new("Addresses", rows)
}

/// One row per reported parent (or policy ancestor) with its conditions and
/// controller; the spec's references if none reported yet.
fn parents_section(obj: &Value, title: &str) -> Section {
    let statuses = parent_statuses(obj);
    let rows = if statuses.is_empty() {
        let refs = array_at(obj.get("spec"), "parentRefs");
        refs.iter()
            .map(|r| (parent_ref(r), "no status reported".to_owned()))
            .collect()
    } else {
        statuses
            .iter()
            .map(|p| {
                let r = p.get("parentRef").or_else(|| p.get("ancestorRef"));
                let mut value = conditions(p);
                if let Some(ctrl) = str_at(p, "controllerName") {
                    if !value.is_empty() {
                        value.push_str(" · ");
                    }
                    value.push_str(ctrl);
                }
                (r.map_or_else(|| "-".to_owned(), parent_ref), value)
            })
            .collect()
    };
    Section::new(title, rows)
}

/// One row per rule: `matches → backends · filters`.
fn rules_section(obj: &Value) -> Section {
    let rows = array_at(obj.get("spec"), "rules")
        .iter()
        .enumerate()
        .map(|(i, rule)| {
            let key = str_at(rule, "name").map_or_else(|| format!("#{}", i + 1), str::to_owned);
            let matches: Vec<String> = array_at(Some(rule), "matches")
                .iter()
                .map(rule_match)
                .collect();
            let backends: Vec<String> = array_at(Some(rule), "backendRefs")
                .iter()
                .map(|b| {
                    let mut s = backend_ref(b);
                    if let Some(w) = b.get("weight").and_then(Value::as_i64) {
                        let _ = write!(s, " (w={w})");
                    }
                    s
                })
                .collect();
            let filters: Vec<&str> = array_at(Some(rule), "filters")
                .iter()
                .filter_map(|f| str_at(f, "type"))
                .collect();
            let mut value = format!(
                "{} → {}",
                if matches.is_empty() {
                    "*".to_owned()
                } else {
                    matches.join(" | ")
                },
                if backends.is_empty() {
                    "-".to_owned()
                } else {
                    backends.join(", ")
                }
            );
            if !filters.is_empty() {
                value.push_str(" · filters: ");
                value.push_str(&filters.join(", "));
            }
            (key, value)
        })
        .collect();
    Section::new("Rules", rows)
}

/// An HTTP or gRPC route match: `PathPrefix /api GET header:x-env=dev`.
fn rule_match(m: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(path) = m.get("path") {
        parts.push(format!(
            "{} {}",
            str_at(path, "type").unwrap_or("PathPrefix"),
            str_at(path, "value").unwrap_or("/")
        ));
    }
    if let Some(method) = m.get("method") {
        match method {
            // HTTPRoute: `GET`; GRPCRoute: `{service, method}`.
            Value::String(s) => parts.push(s.clone()),
            Value::Object(_) => parts.push(format!(
                "{}/{}",
                str_at(method, "service").unwrap_or("*"),
                str_at(method, "method").unwrap_or("*")
            )),
            _ => {}
        }
    }
    for (key, label) in [("headers", "header"), ("queryParams", "query")] {
        for h in array_at(Some(m), key) {
            parts.push(format!(
                "{label}:{}={}",
                str_at(h, "name").unwrap_or("-"),
                str_at(h, "value").unwrap_or_default()
            ));
        }
    }
    if parts.is_empty() {
        "*".to_owned()
    } else {
        parts.join(" ")
    }
}

fn grant_sections(obj: &Value) -> Vec<Section> {
    let spec = obj.get("spec");
    let from = array_at(spec, "from")
        .iter()
        .map(|f| {
            (
                str_at(f, "kind").unwrap_or("-").to_owned(),
                str_at(f, "namespace").unwrap_or("-").to_owned(),
            )
        })
        .collect();
    let to = array_at(spec, "to")
        .iter()
        .map(|t| {
            (
                str_at(t, "kind").unwrap_or("-").to_owned(),
                str_at(t, "name").unwrap_or("*").to_owned(),
            )
        })
        .collect();
    vec![Section::new("From", from), Section::new("To", to)]
}

fn validation_section(obj: &Value) -> Section {
    let v = obj.get("spec").and_then(|s| s.get("validation"));
    let mut rows = Vec::new();
    if let Some(h) = v.and_then(|v| str_at(v, "hostname")) {
        rows.push(("Hostname".to_owned(), h.to_owned()));
    }
    let cas: Vec<String> = array_at(v, "caCertificateRefs")
        .iter()
        .map(backend_ref)
        .collect();
    if !cas.is_empty() {
        rows.push(("CA certificates".to_owned(), cas.join(", ")));
    }
    if let Some(w) = v.and_then(|v| str_at(v, "wellKnownCACertificates")) {
        rows.push(("Well-known CAs".to_owned(), w.to_owned()));
    }
    Section::new("Validation", rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::intern::Interner;
    use crate::backend::store::rows::{Cell, DynamicRow};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
    use k8s_openapi::serde_json::json;
    use kube::api::{ApiResource, DynamicObject, GroupVersionKind};

    fn info(group: &str, kind: &str) -> ApiResourceInfo {
        ApiResourceInfo {
            group: group.to_owned(),
            version: "v1".to_owned(),
            kind: kind.to_owned(),
            plural: format!("{}s", kind.to_lowercase()),
            namespaced: true,
            is_crd: true,
        }
    }

    /// The cells of `kind`'s columns for an object with body `data`.
    fn cells(kind: &str, data: &Value) -> Vec<Cell> {
        let i = info(GROUP, kind);
        let cols = columns(&i).unwrap();
        let ar =
            ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(GROUP, "v1", kind), &i.plural);
        let mut obj = DynamicObject::new("x", &ar).data(data.clone());
        obj.metadata = ObjectMeta {
            name: Some("x".to_owned()),
            namespace: Some("ns".to_owned()),
            uid: Some("00000000-0000-0000-0000-000000000001".to_owned()),
            ..Default::default()
        };
        DynamicRow::from_dynamic(&obj, &cols, &mut Interner::default())
            .unwrap()
            .cells
            .into_vec()
    }

    fn text(s: &str) -> Cell {
        Cell::Text(s.into())
    }

    fn status(s: &str) -> Cell {
        Cell::Status(s.into())
    }

    fn gateway() -> Value {
        json!({
            "apiVersion": "gateway.networking.k8s.io/v1",
            "kind": "Gateway",
            "spec": {
                "gatewayClassName": "eg",
                "listeners": [
                    {"name": "http", "port": 80, "protocol": "HTTP"},
                    {"name": "https", "port": 443, "protocol": "HTTPS", "hostname": "*.example.com",
                     "tls": {"certificateRefs": [{"kind": "Secret", "name": "cert"}]}}
                ]
            },
            "status": {
                "addresses": [{"type": "IPAddress", "value": "10.0.0.9"}],
                "conditions": [{"type": "Programmed", "status": "True"}],
                "listeners": [
                    {"name": "http", "attachedRoutes": 2,
                     "conditions": [{"type": "Programmed", "status": "True"}]},
                    {"name": "https", "attachedRoutes": 1,
                     "conditions": [{"type": "ResolvedRefs", "status": "False", "reason": "InvalidCertificateRef"}]}
                ]
            }
        })
    }

    fn route() -> Value {
        json!({
            "apiVersion": "gateway.networking.k8s.io/v1",
            "kind": "HTTPRoute",
            "spec": {
                "hostnames": ["a.example.com", "b.example.com"],
                "parentRefs": [
                    {"name": "gw", "sectionName": "https"},
                    {"name": "shared", "namespace": "infra"}
                ],
                "rules": [
                    {"matches": [{"path": {"type": "PathPrefix", "value": "/api"}, "method": "GET"}],
                     "backendRefs": [{"name": "api", "port": 80, "weight": 90},
                                     {"name": "api-canary", "port": 80, "weight": 10}],
                     "filters": [{"type": "URLRewrite"}]},
                    {"backendRefs": [{"name": "api", "port": 80}, {"name": "web", "port": 8080},
                                     {"name": "docs", "port": 80, "namespace": "docs"}]}
                ]
            },
            "status": {
                "parents": [
                    {"parentRef": {"name": "gw", "sectionName": "https"}, "controllerName": "example.com/gw",
                     "conditions": [{"type": "Accepted", "status": "True"},
                                    {"type": "ResolvedRefs", "status": "False", "reason": "BackendNotFound"}]},
                    {"parentRef": {"name": "shared", "namespace": "infra"},
                     "conditions": [{"type": "Accepted", "status": "False", "reason": "NotAllowedByListeners"}]}
                ]
            }
        })
    }

    #[test]
    fn gateway_columns() {
        assert_eq!(
            cells("Gateway", &gateway()),
            [
                text("eg"),
                text("http:80/HTTP,https:443/HTTPS"),
                text("10.0.0.9"),
                Cell::Int(3),
                status("True"),
            ]
        );
    }

    #[test]
    fn route_columns() {
        assert_eq!(
            cells("HTTPRoute", &route()),
            [
                text("a.example.com,b.example.com"),
                text("gw:https,infra/shared"),
                text("api:80,api-canary:80,web:8080 + 1 more…"),
                Cell::Int(2),
                status("1/2"),
            ]
        );
    }

    #[test]
    fn accepted_summary() {
        let parents = |accepted: &[bool]| {
            json!({"status": {"parents": accepted.iter().map(|a| json!({
                "conditions": [{"type": "Accepted", "status": if *a { "True" } else { "False" }}]
            })).collect::<Vec<_>>()}})
        };
        assert_eq!(parents_accepted(&parents(&[])), None);
        assert_eq!(
            parents_accepted(&parents(&[true, true])).as_deref(),
            Some("True")
        );
        assert_eq!(
            parents_accepted(&parents(&[false])).as_deref(),
            Some("False")
        );
        assert_eq!(
            parents_accepted(&parents(&[true, false])).as_deref(),
            Some("1/2")
        );
    }

    #[test]
    fn unknown_kinds_keep_crd_columns() {
        assert!(columns(&info(GROUP, "FancyRoute")).is_none());
        assert!(columns(&info("example.com", "Gateway")).is_none());
        assert!(columns(&info(EXPERIMENTAL_GROUP, "XListenerSet")).is_some());
    }

    #[test]
    fn network_items_in_catalogue_order() {
        let list = [
            info("apps", "Deployment"),
            info(GROUP, "HTTPRoute"),
            info(GROUP, "FancyRoute"),
            info(EXPERIMENTAL_GROUP, "HTTPRoute"),
            info(GROUP, "Gateway"),
            info(EXPERIMENTAL_GROUP, "XListenerSet"),
        ];
        let titles: Vec<String> = network_items(&list).into_iter().map(|(_, t)| t).collect();
        assert_eq!(
            titles,
            [
                "Gateways",
                "HTTP Routes",
                "HTTP Routes (experimental)",
                "Listener Sets",
                "FancyRoute",
            ]
        );
    }

    #[test]
    fn gateway_sections() {
        let s = detail_sections(&gateway());
        let titles: Vec<&str> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Listeners", "Addresses"]);
        assert_eq!(
            s[0].rows,
            [
                (
                    "http".to_owned(),
                    "HTTP :80 · 2 routes · Programmed=True".to_owned()
                ),
                (
                    "https".to_owned(),
                    "HTTPS :443 · *.example.com · TLS Terminate (Secret/cert) · 1 routes \
                     · ResolvedRefs=False (InvalidCertificateRef)"
                        .to_owned()
                ),
            ]
        );
        assert_eq!(s[1].rows, [("IPAddress".to_owned(), "10.0.0.9".to_owned())]);
    }

    #[test]
    fn route_sections() {
        let s = detail_sections(&route());
        let titles: Vec<&str> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Parents", "Rules"]);
        assert_eq!(
            s[0].rows[0],
            (
                "gw:https".to_owned(),
                "Accepted=True, ResolvedRefs=False (BackendNotFound) · example.com/gw".to_owned()
            )
        );
        assert_eq!(
            s[1].rows[0],
            (
                "#1".to_owned(),
                "PathPrefix /api GET → api:80 (w=90), api-canary:80 (w=10) · filters: URLRewrite"
                    .to_owned()
            )
        );
        assert_eq!(s[1].rows[1].1, "* → api:80, web:8080, docs/docs:80");
    }

    #[test]
    fn other_objects_have_no_sections() {
        let pod = json!({"apiVersion": "v1", "kind": "Pod"});
        assert_eq!(detail_sections(&pod), []);
    }
}
