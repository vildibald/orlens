//! YAML templates for new objects, built from the cluster's `OpenAPI` v3
//! schema: `apiVersion`, `kind`, `metadata` (name + namespace) and the
//! kind's `spec` fields, each set to its schema default or left empty.
//!
//! Every direct `spec` field is listed. A nested object or list is expanded
//! only when the schema marks it required (by the same rule, recursively);
//! optional ones are left empty.

use std::collections::HashSet;

use anyhow::{Context as _, Result, anyhow};
use k8s_openapi::serde_json::{Map, Value};
use kube::Client;

use crate::backend::discovery::ApiResourceInfo;

/// How deep required objects are expanded, against recursive schemas.
const MAX_DEPTH: usize = 8;

/// A kind's schema and the components its `$ref`s point into.
pub struct Schema {
    pub kind: Value,
    pub components: Value,
}

/// Fetch the `OpenAPI` v3 schema of `info`'s kind (built-in or CRD).
///
/// # Errors
/// If the `OpenAPI` endpoints cannot be read or do not describe the kind.
pub async fn fetch_schema(client: Client, info: &ApiResourceInfo) -> Result<Schema> {
    let get = |path: String| http::Request::get(path).body(Vec::new());
    let index: Value = client
        .request(get("/openapi/v3".into())?)
        .await
        .context("reading /openapi/v3")?;
    let key = if info.group.is_empty() {
        format!("api/{}", info.version)
    } else {
        format!("apis/{}/{}", info.group, info.version)
    };
    let url = index
        .pointer(&format!(
            "/paths/{}/serverRelativeURL",
            key.replace('/', "~1")
        ))
        .and_then(Value::as_str)
        .map_or_else(|| format!("/openapi/v3/{key}"), str::to_owned);
    let mut doc: Value = client
        .request(get(url)?)
        .await
        .with_context(|| format!("reading the OpenAPI schema of {key}"))?;
    let components = doc
        .pointer_mut("/components/schemas")
        .map(Value::take)
        .unwrap_or_default();
    let kind = find_kind(&components, info)
        .ok_or_else(|| anyhow!("no OpenAPI schema for {}", info.kind))?
        .clone();
    Ok(Schema { kind, components })
}

/// The schema in `components` tagged with `info`'s group/version/kind.
fn find_kind<'a>(components: &'a Value, info: &ApiResourceInfo) -> Option<&'a Value> {
    components.as_object()?.values().find(|s| {
        s.get("x-kubernetes-group-version-kind")
            .and_then(Value::as_array)
            .is_some_and(|gvks| {
                gvks.iter().any(|g| {
                    let f = |k| g.get(k).and_then(Value::as_str).unwrap_or_default();
                    f("group") == info.group
                        && f("version") == info.version
                        && f("kind") == info.kind
                })
            })
    })
}

/// The YAML template of a new `info` object in `namespace` (ignored for
/// cluster-scoped kinds); without a schema, just the skeleton and `spec:`.
pub fn template(
    info: &ApiResourceInfo,
    namespace: Option<&str>,
    schema: Option<&Schema>,
) -> String {
    let api_version = if info.group.is_empty() {
        info.version.clone()
    } else {
        format!("{}/{}", info.group, info.version)
    };
    let mut obj = skeleton(
        Some(&api_version),
        Some(&info.kind),
        info.namespaced.then_some(namespace.unwrap_or("default")),
    );
    let body = schema.map_or_else(
        || {
            let mut m = Map::new();
            m.insert("spec".into(), Value::Null);
            m
        },
        body,
    );
    if let Value::Object(o) = &mut obj {
        o.extend(body);
    }
    to_yaml(&obj)
}

/// `apiVersion`, `kind` and `metadata` with an empty name (and `namespace`
/// when given); `None` fields are left empty.
pub fn skeleton(api_version: Option<&str>, kind: Option<&str>, namespace: Option<&str>) -> Value {
    let s = |v: Option<&str>| v.map_or(Value::Null, |v| Value::String(v.to_owned()));
    let mut meta = Map::new();
    meta.insert("name".into(), Value::Null);
    if let Some(ns) = namespace {
        meta.insert("namespace".into(), ns.into());
    }
    let mut obj = Map::new();
    obj.insert("apiVersion".into(), s(api_version));
    obj.insert("kind".into(), s(kind));
    obj.insert("metadata".into(), Value::Object(meta));
    Value::Object(obj)
}

/// The top-level fields of the template: `spec`, or for kinds without one
/// (`ConfigMap`, `Role`, …) every other field but the identity and `status`.
fn body(schema: &Schema) -> Map<String, Value> {
    let comps = &schema.components;
    let kind = resolve(&schema.kind, comps);
    let props = kind.get("properties").and_then(Value::as_object);
    let required = required_of(kind);
    let mut out = Map::new();
    let Some(props) = props else {
        out.insert("spec".into(), Value::Null);
        return out;
    };
    if let Some(spec) = props.get("spec") {
        let mut seen = HashSet::new();
        out.insert("spec".into(), expand(spec, comps, 1, &mut seen));
        return out;
    }
    for (k, p) in props {
        if matches!(k.as_str(), "apiVersion" | "kind" | "metadata" | "status") {
            continue;
        }
        let mut seen = HashSet::new();
        out.insert(
            k.clone(),
            value(p, comps, required.contains(k), 1, &mut seen),
        );
    }
    out
}

/// `s` with a `$ref` or a single-element `allOf` wrapper followed.
fn resolve<'a>(mut s: &'a Value, comps: &'a Value) -> &'a Value {
    for _ in 0..MAX_DEPTH {
        if let Some(r) = ref_name(s) {
            match comps.get(r) {
                Some(t) => s = t,
                None => return s,
            }
        } else if let Some([one]) = s.get("allOf").and_then(Value::as_array).map(Vec::as_slice) {
            s = one;
        } else {
            break;
        }
    }
    s
}

/// The component a schema references, if it is a `$ref` (directly or in a
/// single-element `allOf`).
fn ref_name(s: &Value) -> Option<&str> {
    s.get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
}

fn ref_key(s: &Value) -> Option<String> {
    ref_name(s).map(str::to_owned).or_else(|| {
        s.get("allOf")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(ref_name)
            .map(str::to_owned)
    })
}

fn required_of(s: &Value) -> HashSet<String> {
    s.get("required")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The template value of a field with schema `s`: its default, the
/// expansion of a required object or list of objects, otherwise empty.
fn value(
    s: &Value,
    comps: &Value,
    required: bool,
    depth: usize,
    seen: &mut HashSet<String>,
) -> Value {
    // Built-in kinds give every struct field `default: {}`; that is no
    // default worth showing.
    let given = |s: &Value| {
        s.get("default")
            .filter(|d| d.as_object().is_none_or(|m| !m.is_empty()))
            .cloned()
    };
    if let Some(d) = given(s) {
        return d;
    }
    let r = resolve(s, comps);
    if let Some(d) = given(r) {
        return d;
    }
    if !required {
        return Value::Null;
    }
    match r.get("type").and_then(Value::as_str) {
        Some("array") => match r.get("items") {
            Some(items) if resolve(items, comps).get("properties").is_some() => {
                match expand(items, comps, depth, seen) {
                    Value::Null => Value::Null,
                    item => Value::Array(vec![item]),
                }
            }
            _ => Value::Null,
        },
        _ if r.get("properties").is_some() => expand(s, comps, depth, seen),
        _ => Value::Null,
    }
}

/// Every property of object schema `s`, each by [`value`]; empty past
/// [`MAX_DEPTH`] or when `s` recurses into itself.
fn expand(s: &Value, comps: &Value, depth: usize, seen: &mut HashSet<String>) -> Value {
    if depth > MAX_DEPTH {
        return Value::Null;
    }
    let key = ref_key(s);
    if let Some(k) = &key
        && !seen.insert(k.clone())
    {
        return Value::Null;
    }
    let r = resolve(s, comps);
    let required = required_of(r);
    let out = r
        .get("properties")
        .and_then(Value::as_object)
        .map_or(Value::Null, |props| {
            Value::Object(
                props
                    .iter()
                    .map(|(k, p)| {
                        (
                            k.clone(),
                            value(p, comps, required.contains(k), depth + 1, seen),
                        )
                    })
                    .collect(),
            )
        });
    if let Some(k) = key {
        seen.remove(&k);
    }
    out
}

/// `v` as YAML, with nulls written as empty values (`key:`, `-`).
pub fn to_yaml(v: &Value) -> String {
    let yaml = serde_yaml_ng::to_string(v).unwrap_or_default();
    let mut out = String::with_capacity(yaml.len());
    for line in yaml.lines() {
        let line = line
            .strip_suffix(": null")
            .map(|head| format!("{head}:"))
            .or_else(|| {
                line.strip_suffix("- null")
                    .filter(|h| h.trim().is_empty())
                    .map(|h| format!("{h}-"))
            })
            .unwrap_or_else(|| line.to_owned());
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Drop nulls, and the maps and lists left empty by dropping them; a map
/// or list that was empty to begin with stays (`emptyDir: {}`).
pub fn prune_empty(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|_, c| keep(c));
        }
        Value::Array(a) => a.retain_mut(keep),
        _ => {}
    }
}

/// Prune `c`; whether it is still worth keeping.
fn keep(c: &mut Value) -> bool {
    let before = match c {
        Value::Null => return false,
        Value::Object(m) => m.len(),
        Value::Array(a) => a.len(),
        _ => return true,
    };
    prune_empty(c);
    let after = match c {
        Value::Object(m) => m.len(),
        Value::Array(a) => a.len(),
        _ => 1,
    };
    before == 0 || after > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::serde_json::json;

    fn info(group: &str, kind: &str, namespaced: bool) -> ApiResourceInfo {
        ApiResourceInfo {
            group: group.into(),
            version: "v1".into(),
            kind: kind.into(),
            plural: format!("{}s", kind.to_lowercase()),
            namespaced,
            is_crd: false,
        }
    }

    fn components() -> Value {
        json!({
            "io.Widget": {
                "x-kubernetes-group-version-kind": [{"group": "ex.io", "version": "v1", "kind": "Widget"}],
                "properties": {
                    "apiVersion": {"type": "string"},
                    "kind": {"type": "string"},
                    "metadata": {"allOf": [{"$ref": "#/components/schemas/io.Meta"}]},
                    "spec": {"allOf": [{"$ref": "#/components/schemas/io.WidgetSpec"}]},
                    "status": {"type": "object"}
                }
            },
            "io.Meta": {"properties": {"name": {"type": "string"}}},
            "io.WidgetSpec": {
                "required": ["parts", "owner"],
                "properties": {
                    "replicas": {"type": "integer", "default": 1},
                    "mode": {"type": "string"},
                    "optional": {"allOf": [{"$ref": "#/components/schemas/io.Part"}]},
                    "owner": {"default": {}, "allOf": [{"$ref": "#/components/schemas/io.Part"}]},
                    "parts": {"type": "array", "items": {"allOf": [{"$ref": "#/components/schemas/io.Part"}]}},
                    "tags": {"type": "array", "items": {"type": "string"}}
                }
            },
            "io.Part": {
                "required": ["name", "child"],
                "properties": {
                    "name": {"type": "string"},
                    "size": {"type": "string", "default": "small"},
                    "child": {"allOf": [{"$ref": "#/components/schemas/io.Part"}]}
                }
            },
            "io.Config": {
                "x-kubernetes-group-version-kind": [{"group": "", "version": "v1", "kind": "Config"}],
                "properties": {
                    "apiVersion": {"type": "string"},
                    "kind": {"type": "string"},
                    "metadata": {"type": "object"},
                    "data": {"type": "object", "additionalProperties": {"type": "string"}},
                    "immutable": {"type": "boolean"}
                }
            }
        })
    }

    fn schema_of(i: &ApiResourceInfo) -> Schema {
        let components = components();
        let kind = find_kind(&components, i).unwrap().clone();
        Schema { kind, components }
    }

    #[test]
    fn spec_fields_with_defaults_and_required_nesting() {
        let i = info("ex.io", "Widget", true);
        let yaml = template(&i, Some("team"), Some(&schema_of(&i)));
        assert_eq!(
            yaml,
            "apiVersion: ex.io/v1\n\
             kind: Widget\n\
             metadata:\n  name:\n  namespace: team\n\
             spec:\n\
             \x20 replicas: 1\n\
             \x20 mode:\n\
             \x20 optional:\n\
             \x20 owner:\n\
             \x20   name:\n\
             \x20   size: small\n\
             \x20   child:\n\
             \x20 parts:\n\
             \x20 - name:\n\
             \x20   size: small\n\
             \x20   child:\n\
             \x20 tags:\n"
        );
    }

    #[test]
    fn kinds_without_spec_list_their_other_fields() {
        let i = info("", "Config", false);
        let yaml = template(&i, Some("ignored"), Some(&schema_of(&i)));
        assert_eq!(
            yaml,
            "apiVersion: v1\nkind: Config\nmetadata:\n  name:\ndata:\nimmutable:\n"
        );
    }

    #[test]
    fn without_a_schema_only_the_skeleton() {
        let i = info("apps", "Deployment", true);
        assert_eq!(
            template(&i, None, None),
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name:\n  namespace: default\nspec:\n"
        );
    }

    #[test]
    fn quoted_null_strings_stay() {
        assert_eq!(to_yaml(&json!({"a": "null", "b": null})), "a: 'null'\nb:\n");
    }

    #[test]
    fn deployment_template_from_the_cluster() {
        use crate::backend::testutil as cluster;
        let Some(client) = cluster::block_on(cluster::client()) else {
            return;
        };
        let mut i = info("apps", "Deployment", true);
        i.plural = "deployments".into();
        let schema = cluster::block_on(fetch_schema(client, &i)).unwrap();
        let yaml = template(&i, Some("default"), Some(&schema));
        for want in [
            "\nspec:\n",
            "\n  replicas:",
            "\n  selector:\n",
            "\n  template:\n",
        ] {
            assert!(yaml.contains(want), "{want:?} in\n{yaml}");
        }
    }

    #[test]
    fn prunes_nulls_and_what_they_emptied() {
        let mut v = json!({
            "a": null,
            "b": {"c": null, "d": []},
            "e": {"f": null},
            "g": [null, {"h": null}, {"i": 1}],
            "j": {},
            "k": ""
        });
        prune_empty(&mut v);
        assert_eq!(
            v,
            json!({"b": {"d": []}, "g": [{"i": 1}], "j": {}, "k": ""})
        );
    }
}
