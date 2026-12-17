//! Editing an object's YAML and sending it back as a JSON merge patch (as
//! `kubectl edit` does): turning the edited text into the patch, classifying
//! the API server's answer, placing its complaints on YAML lines, and
//! diffing the result.

use std::fmt;

use k8s_openapi::serde_json::{Map, Value};

/// Field manager orlens writes as.
pub const FIELD_MANAGER: &str = "orlens";

/// What an edit must keep: the object it started from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRef {
    pub api_version: String,
    pub kind: String,
    /// Empty for cluster-scoped objects.
    pub namespace: String,
    pub name: String,
}

impl ObjectRef {
    pub fn from_value(obj: &Value) -> Self {
        let s = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_owned();
        let meta = obj.get("metadata");
        Self {
            api_version: s(obj.get("apiVersion")),
            kind: s(obj.get("kind")),
            namespace: s(meta.and_then(|m| m.get("namespace"))),
            name: s(meta.and_then(|m| m.get("name"))),
        }
    }
}

/// Why edited YAML cannot be applied, found before asking the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YamlError {
    /// Not YAML; `line` and `col` are 0-based.
    Parse { line: u32, col: u32, msg: String },
    /// Valid YAML, but not the object being edited.
    Mismatch(String),
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { msg, .. } | Self::Mismatch(msg) => f.write_str(msg),
        }
    }
}

/// The apply body for edited `text` of the object `expect`: its JSON form
/// without `metadata.managedFields` (apply rejects it) and `status` (a
/// subresource, ignored here). `metadata.resourceVersion` is kept, so an
/// edit of an object changed meanwhile fails instead of overwriting it.
pub fn apply_body(text: &str, expect: &ObjectRef) -> Result<Value, YamlError> {
    let mut obj = parse_object(text)?;
    let got = ObjectRef::from_value(&obj);
    for (what, want, have) in [
        ("apiVersion", &expect.api_version, &got.api_version),
        ("kind", &expect.kind, &got.kind),
        ("metadata.namespace", &expect.namespace, &got.namespace),
        ("metadata.name", &expect.name, &got.name),
    ] {
        if want != have {
            return Err(YamlError::Mismatch(format!(
                "{what} must stay `{want}` (found `{have}`)"
            )));
        }
    }
    strip_server_fields(&mut obj);
    Ok(obj)
}

/// The merge patch (RFC 7386) that turns `original` (the YAML the edit
/// started from) into `edited`, both of the object `expect`. A field the
/// edit deleted is `null` in it, so the server removes it whichever field
/// manager owns it (server-side apply would keep it). The edited
/// `metadata.resourceVersion` is always in it, so an edit of an object
/// changed meanwhile fails instead of overwriting it.
pub fn edit_patch(original: &str, edited: &str, expect: &ObjectRef) -> Result<Value, YamlError> {
    let new = apply_body(edited, expect)?;
    let mut old = parse_object(original)?;
    strip_server_fields(&mut old);
    let mut patch = merge_diff(&old, &new).unwrap_or_else(|| Value::Object(Map::new()));
    let rv = new
        .get("metadata")
        .and_then(|m| m.get("resourceVersion"))
        .cloned();
    if let (Some(rv), Some(p)) = (rv, patch.as_object_mut()) {
        let meta = p
            .entry("metadata")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(meta) = meta.as_object_mut() {
            meta.insert("resourceVersion".into(), rv);
        }
    }
    Ok(patch)
}

/// The merge patch from `old` to `new`; `None` if they are equal. Objects
/// are diffed key by key (a removed key is `null`); anything else that
/// differs, lists included, is replaced whole.
fn merge_diff(old: &Value, new: &Value) -> Option<Value> {
    if old == new {
        return None;
    }
    let (Value::Object(o), Value::Object(n)) = (old, new) else {
        return Some(new.clone());
    };
    let mut patch = Map::new();
    for (k, ov) in o {
        match n.get(k) {
            None => {
                patch.insert(k.clone(), Value::Null);
            }
            Some(nv) => {
                if let Some(d) = merge_diff(ov, nv) {
                    patch.insert(k.clone(), d);
                }
            }
        }
    }
    for (k, nv) in n {
        if !o.contains_key(k) {
            patch.insert(k.clone(), nv.clone());
        }
    }
    Some(Value::Object(patch))
}

/// The create body for `text`: its JSON form with empty values (as a
/// template leaves them), `status` and `metadata.managedFields` dropped.
pub fn create_body(text: &str) -> Result<Value, YamlError> {
    let mut obj = parse_object(text)?;
    strip_server_fields(&mut obj);
    crate::backend::template::prune_empty(&mut obj);
    let got = ObjectRef::from_value(&obj);
    for (what, have) in [("apiVersion", &got.api_version), ("kind", &got.kind)] {
        if have.is_empty() {
            return Err(YamlError::Mismatch(format!("{what} is missing")));
        }
    }
    let meta = obj.get("metadata");
    let named = |k| {
        meta.and_then(|m| m.get(k))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    if !named("name") && !named("generateName") {
        return Err(YamlError::Mismatch("metadata.name is missing".into()));
    }
    Ok(obj)
}

/// Drop what apply and create reject or ignore: `status` (a subresource)
/// and `metadata.managedFields`.
fn strip_server_fields(obj: &mut Value) {
    if let Some(m) = obj.as_object_mut() {
        m.shift_remove("status");
        if let Some(meta) = m.get_mut("metadata").and_then(Value::as_object_mut) {
            meta.shift_remove("managedFields");
        }
    }
}

/// `text` parsed as a single YAML object.
fn parse_object(text: &str) -> Result<Value, YamlError> {
    let obj: Value = serde_yaml_ng::from_str(text).map_err(|e| {
        let (line, col) = e.location().map_or((0, 0), |l| {
            let z = |n: usize| u32::try_from(n.saturating_sub(1)).unwrap_or(u32::MAX);
            (z(l.line()), z(l.column()))
        });
        YamlError::Parse {
            line,
            col,
            msg: e.to_string(),
        }
    })?;
    if !obj.is_object() {
        return Err(YamlError::Mismatch(
            "The YAML must be a single object".into(),
        ));
    }
    Ok(obj)
}

/// Create `body` (an object of resource `ar`) in `namespace` (ignored
/// unless `namespaced`) as [`FIELD_MANAGER`], with strict field
/// validation; `dry_run` only validates it and returns the result.
///
/// # Errors
/// What the API server refuses, sorted by [`classify`]; an object that
/// exists already is [`ApplyError::Other`] saying so.
pub async fn create(
    client: kube::Client,
    ar: &kube::api::ApiResource,
    namespaced: bool,
    namespace: &str,
    body: &Value,
    dry_run: bool,
) -> Result<Value, ApplyError> {
    use kube::Resource as _;
    use kube::api::{DynamicObject, PostParams};
    let path = DynamicObject::url_path(ar, namespaced.then_some(namespace));
    let pp = PostParams {
        dry_run,
        field_manager: Some(FIELD_MANAGER.to_owned()),
    };
    let data = k8s_openapi::serde_json::to_vec(body).map_err(|e| ApplyError::Other(e.into()))?;
    let mut req = kube::core::Request::new(path)
        .create(&pp, data)
        .map_err(|e| ApplyError::Other(e.into()))?;
    // `PostParams` cannot ask for strict validation; append it.
    let uri = req.uri().to_string();
    let sep = if uri.contains('?') { '&' } else { '?' };
    *req.uri_mut() = format!("{uri}{sep}fieldValidation=Strict")
        .parse()
        .map_err(|e: http::uri::InvalidUri| ApplyError::Other(e.into()))?;
    match client.request::<Value>(req).await {
        Ok(v) => Ok(v),
        Err(kube::Error::Api(s)) if s.reason == "AlreadyExists" => {
            Err(ApplyError::Other(anyhow::anyhow!("{}", s.message)))
        }
        Err(e) => Err(classify(e)),
    }
}

/// How to send an edit or create.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApplyOpts {
    /// Validate and compute the result without persisting it.
    pub dry_run: bool,
}

/// Why the API server refused an edit or create.
#[derive(Debug)]
pub enum ApplyError {
    /// The object changed since the edit started.
    Stale(String),
    /// The object is invalid: the overall message and the causes, each with
    /// the field it is about, if known.
    Invalid {
        message: String,
        causes: Vec<(Option<String>, String)>,
    },
    Other(anyhow::Error),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stale(m) | Self::Invalid { message: m, .. } => f.write_str(m),
            Self::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl From<anyhow::Error> for ApplyError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<kube::Error>() {
            Ok(k) => classify(k),
            Err(e) => Self::Other(e),
        }
    }
}

impl From<kube::Error> for ApplyError {
    fn from(e: kube::Error) -> Self {
        classify(e)
    }
}

/// Sort a failed edit or create into what the editor can act on.
pub fn classify(e: kube::Error) -> ApplyError {
    let kube::Error::Api(s) = e else {
        return ApplyError::Other(e.into());
    };
    let causes = s.details.as_ref().map_or_default(|d| d.causes.as_slice());
    if s.is_conflict() {
        return ApplyError::Stale(s.message.clone());
    }
    if s.is_invalid() || s.code == 400 {
        return ApplyError::Invalid {
            causes: causes
                .iter()
                .map(|c| {
                    let field = Some(c.field.clone())
                        .filter(|f| !f.is_empty())
                        .or_else(|| field_in_message(&c.message));
                    (field, c.message.clone())
                })
                .collect(),
            message: s.message.clone(),
        };
    }
    ApplyError::Other(kube::Error::Api(s).into())
}

/// The field a validation message names when its cause has none, e.g.
/// `unknown field "spec.foo"` (strict decoding) or `.spec.foo: field not
/// declared in schema` (CRDs).
fn field_in_message(msg: &str) -> Option<String> {
    if let Some(rest) = msg.split("unknown field \"").nth(1) {
        return rest.split('"').next().map(str::to_owned);
    }
    let (head, _) = msg.split_once(": ")?;
    (head.starts_with('.') && !head.contains(' ')).then(|| head.to_owned())
}

/// One step of a field path.
#[derive(Debug, PartialEq, Eq)]
enum Seg<'a> {
    Key(&'a str),
    Index(usize),
}

/// `spec.containers[0].image` → `spec`, `containers`, `0`, `image`. A
/// non-numeric `[key]` is a map key (`metadata.labels[app]`).
fn segments(path: &str) -> Vec<Seg<'_>> {
    let mut out = Vec::new();
    for part in path.trim_start_matches('.').split('.') {
        let (key, mut rest) = part.split_once('[').map_or((part, ""), |(k, r)| (k, r));
        if !key.is_empty() {
            out.push(Seg::Key(key));
        }
        while let Some((inner, after)) = rest.split_once(']') {
            out.push(inner.parse().map_or(Seg::Key(inner), Seg::Index));
            rest = after.strip_prefix('[').unwrap_or(after);
        }
    }
    out
}

/// A key or list-item marker on a YAML line. `- name: x` is two entries:
/// the dash, and `name: x` two columns further right.
struct Entry<'a> {
    line: usize,
    indent: usize,
    dash: bool,
    text: &'a str,
}

fn entries(yaml: &str) -> Vec<Entry<'_>> {
    let mut out = Vec::new();
    for (line, l) in yaml.lines().enumerate() {
        let mut t = l.trim_start();
        let mut indent = l.len() - t.len();
        if t.is_empty() || t.starts_with('#') || t == "---" {
            continue;
        }
        while t == "-" || t.starts_with("- ") {
            out.push(Entry {
                line,
                indent,
                dash: true,
                text: "",
            });
            let rest = &t[1..];
            let trimmed = rest.trim_start();
            indent += 1 + rest.len() - trimmed.len();
            t = trimmed;
        }
        if !t.is_empty() {
            out.push(Entry {
                line,
                indent,
                dash: false,
                text: t,
            });
        }
    }
    out
}

/// The key of a `key: value` or `key:` entry, unquoted.
fn key_of(text: &str) -> Option<&str> {
    let k = text
        .strip_suffix(':')
        .or_else(|| text.split_once(": ").map(|(k, _)| k))?;
    Some(k.trim_matches(|c| c == '"' || c == '\''))
}

/// The 0-based line of the field at `path` (`spec.containers[0].image`) in
/// block-style `yaml`, or of its deepest ancestor found. Best effort: used
/// to put validation errors where they belong.
pub fn field_line(yaml: &str, path: &str) -> Option<u32> {
    let es = entries(yaml);
    let (mut lo, mut hi) = (0, es.len());
    let mut line = None;
    for seg in segments(path) {
        let Some(level) = es.get(lo..hi).and_then(|s| s.first()).map(|e| e.indent) else {
            break;
        };
        let at = |i: &usize| es[*i].indent == level;
        let found = match seg {
            Seg::Key(k) => {
                (lo..hi).find(|i| at(i) && !es[*i].dash && key_of(es[*i].text) == Some(k))
            }
            Seg::Index(n) => (lo..hi).filter(|i| at(i) && es[*i].dash).nth(n),
        };
        let Some(ix) = found else { break };
        let e = &es[ix];
        line = Some(e.line);
        // A key's value: deeper entries, and list items at its own indent
        // (`containers:` followed by `- name: …`). An item's: deeper entries.
        hi = (ix + 1..hi)
            .find(|&j| {
                let f = &es[j];
                if e.dash {
                    f.indent <= e.indent
                } else {
                    f.indent < e.indent || (f.indent == e.indent && !f.dash)
                }
            })
            .unwrap_or(hi);
        lo = ix + 1;
    }
    line.and_then(|l| u32::try_from(l).ok())
}

/// A unified diff of `old` into `new`, with every line as context (the diff
/// view collapses unchanged runs itself), for file `name` on both sides.
pub fn unified_diff(old: &str, new: &str, name: &str) -> String {
    let radius = old.lines().count().max(new.lines().count()) + 1;
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(radius)
        .header(&format!("a/{name}"), &format!("b/{name}"))
        .to_string()
}

#[cfg(test)]
mod tests {
    use k8s_openapi::serde_json::json;
    use kube::core::Status;
    use kube::core::response::{StatusCause, StatusDetails};

    use super::*;

    fn deploy_ref() -> ObjectRef {
        ObjectRef {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            namespace: "default".into(),
            name: "web".into(),
        }
    }

    const DEPLOY: &str = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
  namespace: default
  resourceVersion: '7'
  managedFields:
  - manager: kubectl
spec:
  replicas: 2
  template:
    spec:
      containers:
      - name: app
        image: nginx:1
        ports:
        - containerPort: 80
      - name: side
        image: envoy
status:
  replicas: 2
";

    #[test]
    fn body_strips_server_owned_parts() {
        let body = apply_body(DEPLOY, &deploy_ref()).unwrap();
        assert_eq!(body.get("status"), None);
        assert_eq!(body["metadata"].get("managedFields"), None);
        assert_eq!(body["metadata"]["resourceVersion"], json!("7"));
        assert_eq!(body["spec"]["replicas"], json!(2));
    }

    #[test]
    fn body_must_be_the_same_object() {
        for (from, to) in [
            ("name: web", "name: other"),
            ("namespace: default", "namespace: prod"),
            ("kind: Deployment", "kind: StatefulSet"),
            ("apps/v1", "apps/v1beta1"),
        ] {
            let e = apply_body(&DEPLOY.replace(from, to), &deploy_ref()).unwrap_err();
            assert!(matches!(e, YamlError::Mismatch(_)), "{to}: {e:?}");
        }
        let e = apply_body("- a\n- b\n", &deploy_ref()).unwrap_err();
        assert!(matches!(e, YamlError::Mismatch(_)));
    }

    #[test]
    fn patch_nulls_deleted_fields() {
        let original = DEPLOY.replace(
            "  resourceVersion: '7'\n",
            "  resourceVersion: '7'\n  finalizers:\n  - example.com/keep\n  labels:\n    app: web\n    tier: front\n",
        );
        let edited = DEPLOY.replace(
            "  resourceVersion: '7'\n",
            "  resourceVersion: '7'\n  labels:\n    app: web\n",
        );
        let p = edit_patch(&original, &edited, &deploy_ref()).unwrap();
        assert_eq!(
            p,
            json!({"metadata": {
                "finalizers": null,
                "labels": {"tier": null},
                "resourceVersion": "7",
            }})
        );
    }

    #[test]
    fn patch_sends_changed_leaves_and_whole_lists() {
        let edited = DEPLOY
            .replace("replicas: 2\n  template", "replicas: 3\n  template")
            .replace("      - name: side\n        image: envoy\n", "");
        let p = edit_patch(DEPLOY, &edited, &deploy_ref()).unwrap();
        assert_eq!(p["spec"]["replicas"], json!(3));
        let containers = &p["spec"]["template"]["spec"]["containers"];
        assert_eq!(containers.as_array().map(Vec::len), Some(1));
        assert_eq!(containers[0]["image"], json!("nginx:1"));
        // `status` and `managedFields` are not the edit's to change.
        assert_eq!(p.get("status"), None);
        assert_eq!(p["metadata"].get("managedFields"), None);
    }

    #[test]
    fn unchanged_patch_only_pins_the_version() {
        let p = edit_patch(DEPLOY, DEPLOY, &deploy_ref()).unwrap();
        assert_eq!(p, json!({"metadata": {"resourceVersion": "7"}}));
        let e = edit_patch(
            DEPLOY,
            &DEPLOY.replace("name: web", "name: x"),
            &deploy_ref(),
        );
        assert!(matches!(e, Err(YamlError::Mismatch(_))), "{e:?}");
    }

    #[test]
    fn parse_error_has_location() {
        let text = "kind: Deployment\nmetadata:\n  name: web\n   bad: indent\n";
        let Err(YamlError::Parse { line, .. }) = apply_body(text, &deploy_ref()) else {
            panic!("expected a parse error");
        };
        assert_eq!(line, 3);
    }

    #[test]
    fn field_lines() {
        let at = |p| field_line(DEPLOY, p);
        assert_eq!(at("spec.replicas"), Some(9));
        assert_eq!(at(".spec.replicas"), Some(9));
        assert_eq!(at("metadata.name"), Some(3));
        assert_eq!(at("spec.template.spec.containers[0].image"), Some(14));
        assert_eq!(at("spec.template.spec.containers[1].name"), Some(17));
        assert_eq!(at("spec.template.spec.containers[1].image"), Some(18));
        assert_eq!(
            at("spec.template.spec.containers[0].ports[0].containerPort"),
            Some(16)
        );
        // The deepest ancestor that exists.
        assert_eq!(at("spec.template.spec.containers[0].foo"), Some(13));
        assert_eq!(at("spec.foo"), Some(8));
        assert_eq!(at("nope"), None);
        // `status.replicas`, not `spec.replicas`.
        assert_eq!(at("status.replicas"), Some(20));
    }

    #[test]
    fn field_lines_with_indented_lists() {
        let y = "spec:\n  containers:\n    - name: a\n    - name: b\n      image: x\n";
        assert_eq!(field_line(y, "spec.containers[1].image"), Some(4));
    }

    #[test]
    fn fields_named_in_messages() {
        assert_eq!(
            field_in_message("unknown field \"spec.foo\"").as_deref(),
            Some("spec.foo")
        );
        assert_eq!(
            field_in_message(".spec.foo: field not declared in schema").as_deref(),
            Some(".spec.foo")
        );
        assert_eq!(field_in_message("something went wrong: badly"), None);
    }

    fn api_error(code: u16, reason: &str, causes: &[(&str, &str, &str)]) -> kube::Error {
        let details = StatusDetails {
            name: String::new(),
            group: String::new(),
            kind: String::new(),
            uid: String::new(),
            causes: causes
                .iter()
                .map(|(reason, field, message)| StatusCause {
                    reason: (*reason).into(),
                    field: (*field).into(),
                    message: (*message).into(),
                })
                .collect(),
            retry_after_seconds: 0,
        };
        kube::Error::Api(
            Status::failure("failed", reason)
                .with_code(code)
                .with_details(details)
                .boxed(),
        )
    }

    #[test]
    fn classifies_api_errors() {
        let e = classify(api_error(409, "Conflict", &[]));
        assert!(matches!(e, ApplyError::Stale(_)), "{e:?}");

        let e = classify(api_error(
            422,
            "Invalid",
            &[
                ("FieldValueInvalid", "spec.replicas", "must be >= 0"),
                ("FieldValueInvalid", "", "unknown field \"spec.foo\""),
            ],
        ));
        let ApplyError::Invalid { causes, .. } = e else {
            panic!("{e:?}")
        };
        assert_eq!(
            causes,
            [
                (Some("spec.replicas".into()), "must be >= 0".into()),
                (Some("spec.foo".into()), "unknown field \"spec.foo\"".into()),
            ]
        );

        let e = classify(api_error(400, "BadRequest", &[]));
        assert!(matches!(e, ApplyError::Invalid { .. }), "{e:?}");
        let e = classify(api_error(403, "Forbidden", &[]));
        assert!(matches!(e, ApplyError::Other(_)), "{e:?}");
    }

    #[test]
    fn diff_has_changed_lines_and_full_context() {
        let d = unified_diff("a: 1\nb: 2\nc: 3\n", "a: 1\nb: 5\nc: 3\n", "x.yaml");
        assert!(d.starts_with("--- a/x.yaml\n+++ b/x.yaml\n"), "{d}");
        assert!(d.contains("\n-b: 2\n+b: 5\n"), "{d}");
        assert!(d.contains("\n a: 1\n") && d.contains("\n c: 3\n"), "{d}");
    }

    #[test]
    fn diff_view_parses_the_patch() {
        use gpui_kit::component::diff::DiffFile;
        let d = unified_diff("a: 1\nb: 2\nc: 3\n", "a: 1\nb: 5\nc: 3\nd: 4\n", "x.yaml");
        let files = DiffFile::parse(&d).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].additions(), files[0].deletions()), (2, 1));
    }
}
