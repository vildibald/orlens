//! Custom filters: the `[[filters]]` of settings.toml compiled into object
//! filters (label and field selectors, namespaces, a name pattern) over the
//! kinds their matchers pick, and the probe that finds which of those kinds
//! hold matching objects.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use futures::{StreamExt as _, stream};
use kube::Client;

use crate::backend::discovery::ApiResourceInfo;
use crate::backend::sections::{CompiledMatcher, Pattern, first_line};
use crate::backend::store::Selectors;
use crate::backend::store::watch::dynamic_api;
use crate::settings::FilterSection;

/// Kinds probed at once.
pub const PROBE_CONCURRENCY: usize = 8;
/// How long one kind's list may take before it counts as failed.
pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// API groups a filter that names no kinds leaves out: their objects are
/// live readings of other objects (e.g. a pod's metrics, which copy its
/// labels), not objects of their own. Naming them still looks in them.
const DERIVED_GROUPS: &[&str] = &["metrics.k8s.io"];

/// What objects a filter keeps: the selectors go to the API server; the
/// namespace set (when more than one) and the name pattern are applied as
/// rows arrive.
#[derive(Clone, Debug)]
pub struct ObjectFilter {
    /// Selectors as sent to the server (an exact name included).
    pub selectors: Selectors,
    /// Namespaces objects must be in; empty = no restriction.
    pub namespaces: Vec<String>,
    name_src: Option<String>,
    name: Option<Pattern>,
}

impl PartialEq for ObjectFilter {
    fn eq(&self, other: &Self) -> bool {
        self.selectors == other.selectors
            && self.namespaces == other.namespaces
            && self.name_src == other.name_src
    }
}

impl Eq for ObjectFilter {}

impl Hash for ObjectFilter {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.selectors.hash(state);
        self.namespaces.hash(state);
        self.name_src.hash(state);
    }
}

impl ObjectFilter {
    /// Compile the object part of `f`; errors name the field.
    ///
    /// # Errors
    /// If a selector or the name pattern is invalid.
    pub fn compile(f: &FilterSection) -> Result<Self, String> {
        let labels = f.label_selector.trim();
        if !labels.is_empty() {
            validate_label_selector(labels).map_err(|e| format!("label selector: {e}"))?;
        }
        let fields = f.field_selector.trim();
        if !fields.is_empty() {
            validate_field_selector(fields).map_err(|e| format!("field selector: {e}"))?;
        }
        let name_src = Some(f.object_name.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let name = name_src
            .as_deref()
            .map(Pattern::compile)
            .transpose()
            .map_err(|e| format!("name: {}", first_line(&e.to_string())))?;
        // A plain name (no wildcard, no regex) narrows server-side too.
        let exact = name_src
            .as_deref()
            .filter(|n| !(n.contains(['*', '?']) || n.len() > 1 && n.starts_with('/')))
            .map(|n| format!("metadata.name={n}"));
        let fields = [Some(fields.to_owned()).filter(|s| !s.is_empty()), exact]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(",");
        let mut namespaces: Vec<String> = f
            .namespaces
            .iter()
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .collect();
        namespaces.dedup();
        Ok(Self {
            selectors: Selectors {
                labels: (!labels.is_empty()).then(|| labels.into()),
                fields: (!fields.is_empty()).then(|| fields.as_str().into()),
            },
            namespaces,
            name_src,
            name,
        })
    }

    /// A filter of only label selector `labels` (e.g. a custom namespace's).
    pub fn labels_only(labels: &str) -> Self {
        Self {
            selectors: Selectors {
                labels: Some(labels.into()),
                fields: None,
            },
            namespaces: Vec::new(),
            name_src: None,
            name: None,
        }
    }

    /// This filter also requiring label selector `extra`.
    #[must_use]
    pub fn with_extra_labels(&self, extra: &str) -> Self {
        let labels = self
            .selectors
            .labels
            .as_ref()
            .map_or_else(|| extra.to_owned(), |l| format!("{l},{extra}"));
        let mut out = self.clone();
        out.selectors.labels = Some(labels.into());
        out
    }

    /// The namespace to watch: the filter's only namespace, all of them
    /// when it has several (they are picked out as rows arrive), else the
    /// one `picked` in the namespace selector.
    pub fn watch_namespace(&self, picked: Option<&str>) -> Option<String> {
        match self.namespaces.as_slice() {
            [] => picked.map(str::to_owned),
            [one] => Some(one.clone()),
            _ => None,
        }
    }

    /// Whether rows need picking out as they arrive.
    pub const fn filters_rows(&self) -> bool {
        self.namespaces.len() > 1 || self.name.is_some()
    }

    /// Whether an object `name` in `namespace` (empty when cluster-scoped)
    /// passes the parts of the filter the server doesn't apply.
    pub fn keeps(&self, namespace: &str, name: &str) -> bool {
        (namespace.is_empty()
            || self.namespaces.len() <= 1
            || self.namespaces.iter().any(|n| n == namespace))
            && self.name.as_ref().is_none_or(|p| p.is_match(name))
    }

    /// One line describing the filter, for tooltips.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(l) = &self.selectors.labels {
            parts.push(format!("labels: {l}"));
        }
        if let Some(f) = &self.selectors.fields {
            parts.push(format!("fields: {f}"));
        }
        if !self.namespaces.is_empty() {
            parts.push(format!("namespaces: {}", self.namespaces.join(", ")));
        }
        if let Some(n) = &self.name_src {
            parts.push(format!("name: {n}"));
        }
        if parts.is_empty() {
            "Every object".to_owned()
        } else {
            parts.join(" · ")
        }
    }
}

/// A custom filter, compiled.
#[derive(Clone, Debug)]
pub struct CompiledFilter {
    pub name: String,
    /// Kinds to look in; empty = every kind.
    matchers: Vec<CompiledMatcher>,
    pub filter: Arc<ObjectFilter>,
}

impl CompiledFilter {
    /// Whether the filter looks in kind `r`.
    pub fn looks_in(&self, r: &ApiResourceInfo) -> bool {
        if self.matchers.is_empty() {
            !DERIVED_GROUPS.contains(&r.group.as_str())
        } else {
            self.matchers.iter().any(|m| m.matches(r))
        }
    }

    /// Whether the filter names no kinds, so looks in every kind.
    pub const fn all_kinds(&self) -> bool {
        self.matchers.is_empty()
    }

    /// The kinds of `list` the filter looks in.
    pub fn kinds<'a>(&self, list: &'a [ApiResourceInfo]) -> Vec<&'a ApiResourceInfo> {
        list.iter().filter(|r| self.looks_in(r)).collect()
    }
}

/// Compile `filters`, in order, plus a message per problem. A filter with
/// any problem is skipped whole: dropping a part would widen it.
pub fn compile(filters: &[FilterSection]) -> (Vec<CompiledFilter>, Vec<String>) {
    let mut out: Vec<CompiledFilter> = Vec::new();
    let mut errors = Vec::new();
    for (i, f) in filters.iter().enumerate() {
        match compile_one(f, &out) {
            Ok(c) => out.push(c),
            Err(e) if f.name.trim().is_empty() => errors.push(format!("filter {}: {e}", i + 1)),
            Err(e) => errors.push(format!("filter \"{}\": {e}", f.name.trim())),
        }
    }
    (out, errors)
}

fn compile_one(f: &FilterSection, before: &[CompiledFilter]) -> Result<CompiledFilter, String> {
    let name = f.name.trim();
    if name.is_empty() {
        return Err("no name".to_owned());
    }
    if before.iter().any(|c| c.name == name) {
        return Err("another filter has the same name".to_owned());
    }
    let matchers = f
        .resources
        .iter()
        .enumerate()
        .map(|(j, m)| CompiledMatcher::compile(m).map_err(|e| format!("kind {}: {e}", j + 1)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CompiledFilter {
        name: name.to_owned(),
        matchers,
        filter: Arc::new(ObjectFilter::compile(f)?),
    })
}

/// Separator between a filter's name and the kind's nav id in nav ids.
const NAV_SEP: char = '\u{1f}';
/// Prefix of the nav ids of filtered views.
pub const FILTER_NAV_PREFIX: &str = "filter:";

/// The nav id of kind `base` (a nav id) seen through filter `filter`.
pub fn nav_id(filter: &str, base: &str) -> String {
    format!("{FILTER_NAV_PREFIX}{filter}{NAV_SEP}{base}")
}

/// (filter name, base nav id) of a filtered view's nav id.
pub fn split_nav(id: &str) -> Option<(&str, &str)> {
    id.strip_prefix(FILTER_NAV_PREFIX)?.split_once(NAV_SEP)
}

/// The nav ids of `kinds` that hold at least one object `filter` passes
/// server-side (one-item lists, a few at a time). A kind the selectors
/// don't apply to (e.g. a field it doesn't index) or that may not be
/// listed counts as empty.
///
/// # Errors
/// If nothing was found and some list failed otherwise (e.g. the cluster
/// is unreachable).
pub async fn probe(
    client: Client,
    kinds: Vec<ApiResourceInfo>,
    filter: Arc<ObjectFilter>,
) -> Result<Vec<String>, String> {
    let lists = kinds.into_iter().flat_map(|r| {
        let namespaces: Vec<Option<String>> = if !r.namespaced || filter.namespaces.is_empty() {
            vec![None]
        } else {
            filter.namespaces.iter().cloned().map(Some).collect()
        };
        namespaces.into_iter().map(move |ns| (r.clone(), ns))
    });
    let results: Vec<(String, Result<bool, String>)> = stream::iter(lists)
        .map(|(r, ns)| {
            let (client, filter) = (client.clone(), filter.clone());
            async move {
                let api = dynamic_api(client, &r.api_resource(), r.namespaced, ns.as_deref());
                let lp = filter.selectors.list_params().limit(1);
                // A slow API (e.g. an aggregated one not ready yet) must
                // not hold up the other kinds.
                let found = match tokio::time::timeout(PROBE_TIMEOUT, api.list_metadata(&lp)).await
                {
                    Ok(Ok(list)) => Ok(!list.items.is_empty()),
                    Ok(Err(kube::Error::Api(e))) if matches!(e.code, 400 | 403 | 404 | 405) => {
                        Ok(false)
                    }
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err(format!("listing {} timed out", r.kind)),
                };
                (r.nav_id(), found)
            }
        })
        .buffer_unordered(PROBE_CONCURRENCY)
        .collect()
        .await;
    let mut hits: Vec<String> = Vec::new();
    let mut error = None;
    for (id, found) in results {
        match found {
            Ok(true) if !hits.contains(&id) => hits.push(id),
            Ok(_) => {}
            Err(e) => error = error.or(Some(e)),
        }
    }
    match error {
        Some(e) if hits.is_empty() => Err(e),
        _ => Ok(hits),
    }
}

/// The operator of one label selector requirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelOp {
    /// `key`
    Exists,
    /// `!key`
    NotExists,
    /// `key=value`
    Eq,
    /// `key==value`
    DoubleEq,
    /// `key!=value`
    NotEq,
    /// `key in (v1,v2)`
    In,
    /// `key notin (v1,v2)`
    NotIn,
    /// `key>n`
    Gt,
    /// `key<n`
    Lt,
}

impl LabelOp {
    /// The operators a builder offers (`==` is kept when parsed, not offered).
    pub const MENU: [Self; 8] = [
        Self::Exists,
        Self::NotExists,
        Self::Eq,
        Self::NotEq,
        Self::In,
        Self::NotIn,
        Self::Gt,
        Self::Lt,
    ];

    /// How a builder names the operator.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Exists => "exists",
            Self::NotExists => "does not exist",
            Self::Eq => "=",
            Self::DoubleEq => "==",
            Self::NotEq => "!=",
            Self::In => "in",
            Self::NotIn => "not in",
            Self::Gt => ">",
            Self::Lt => "<",
        }
    }

    /// Whether the operator compares against values.
    #[must_use]
    pub const fn takes_values(self) -> bool {
        !matches!(self, Self::Exists | Self::NotExists)
    }

    /// Whether the operator takes a list of values.
    #[must_use]
    pub const fn takes_list(self) -> bool {
        matches!(self, Self::In | Self::NotIn)
    }

    /// Whether the operator takes a whole number.
    #[must_use]
    pub const fn takes_number(self) -> bool {
        matches!(self, Self::Gt | Self::Lt)
    }
}

/// One requirement of a label selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelReq {
    pub key: String,
    pub op: LabelOp,
    /// None for `Exists`/`NotExists`, one for a comparison, at least one
    /// for `In`/`NotIn`.
    pub values: Vec<String>,
}

impl LabelReq {
    /// Check the requirement as a builder holds it.
    ///
    /// # Errors
    /// What is wrong with it.
    pub fn check(&self) -> Result<(), String> {
        label_key(&self.key)?;
        match self.op {
            LabelOp::Exists | LabelOp::NotExists => Ok(()),
            LabelOp::In | LabelOp::NotIn => {
                if self.values.iter().all(String::is_empty) {
                    return Err(format!("\"{}\" needs at least one value", self.op.label()));
                }
                self.values.iter().try_for_each(|v| label_value(v))
            }
            LabelOp::Gt | LabelOp::Lt => {
                let [n] = self.values.as_slice() else {
                    return Err(format!("\"{}\" needs one whole number", self.op.label()));
                };
                n.parse::<i64>()
                    .map(drop)
                    .map_err(|_| format!("\"{}\" needs a whole number", self.op.label()))
            }
            LabelOp::Eq | LabelOp::DoubleEq | LabelOp::NotEq => match self.values.as_slice() {
                [v] => label_value(v),
                _ => Err(format!("\"{}\" needs one value", self.op.label())),
            },
        }
    }
}

impl std::fmt::Display for LabelReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (key, values) = (&self.key, self.values.join(","));
        match self.op {
            LabelOp::Exists => write!(f, "{key}"),
            LabelOp::NotExists => write!(f, "!{key}"),
            LabelOp::Eq => write!(f, "{key}={values}"),
            LabelOp::DoubleEq => write!(f, "{key}=={values}"),
            LabelOp::NotEq => write!(f, "{key}!={values}"),
            LabelOp::In => write!(f, "{key} in ({values})"),
            LabelOp::NotIn => write!(f, "{key} notin ({values})"),
            LabelOp::Gt => write!(f, "{key}>{values}"),
            LabelOp::Lt => write!(f, "{key}<{values}"),
        }
    }
}

/// Check `src` as a Kubernetes label selector: comma-separated `key`,
/// `!key`, `key=value`, `key==value`, `key!=value`, `key in (v1,v2)`,
/// `key notin (v1,v2)`, `key>n` or `key<n`.
///
/// # Errors
/// What is wrong with the first bad term.
pub fn validate_label_selector(src: &str) -> Result<(), String> {
    parse_label_selector(src).map(drop)
}

/// Parse `src` as a Kubernetes label selector (see
/// [`validate_label_selector`]); blank parses to no requirements.
///
/// # Errors
/// What is wrong with the first bad term.
pub fn parse_label_selector(src: &str) -> Result<Vec<LabelReq>, String> {
    if src.trim().is_empty() {
        return Ok(Vec::new());
    }
    split_terms(src)?
        .into_iter()
        .map(|term| {
            let term = term.trim();
            if term.is_empty() {
                return Err("empty term".to_owned());
            }
            label_term(term).map_err(|e| format!("\"{term}\": {e}"))
        })
        .collect()
}

/// Split `src` at the commas outside parentheses.
fn split_terms(src: &str) -> Result<Vec<&str>, String> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0_u32, 0);
    for (i, c) in src.char_indices() {
        match c {
            '(' if depth > 0 => return Err("nested parentheses".to_owned()),
            '(' => depth = 1,
            ')' if depth == 0 => return Err("unbalanced \")\"".to_owned()),
            ')' => depth = 0,
            ',' if depth == 0 => {
                out.push(&src[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth > 0 {
        return Err("unclosed \"(\"".to_owned());
    }
    out.push(&src[start..]);
    Ok(out)
}

fn label_term(term: &str) -> Result<LabelReq, String> {
    let req = |key: &str, op, values: Vec<String>| LabelReq {
        key: key.trim().to_owned(),
        op,
        values,
    };
    if let Some(key) = term.strip_prefix('!') {
        let r = req(key, LabelOp::NotExists, Vec::new());
        return r.check().map(|()| r);
    }
    if let Some(open) = term.find('(') {
        let head = term[..open].trim_end();
        let (key, op) = head
            .rsplit_once(char::is_whitespace)
            .ok_or("expected \"key in (…)\" or \"key notin (…)\"")?;
        let op = match op {
            "in" => LabelOp::In,
            "notin" => LabelOp::NotIn,
            _ => return Err(format!("unknown operator \"{op}\"")),
        };
        label_key(key.trim())?;
        let inner = term[open + 1..]
            .strip_suffix(')')
            .ok_or("text after \")\"")?;
        let values = inner.split(',').map(|v| v.trim().to_owned()).collect();
        let r = req(key, op, values);
        return r.check().map(|()| r);
    }
    for (src, op) in [
        ("==", LabelOp::DoubleEq),
        ("!=", LabelOp::NotEq),
        ("=", LabelOp::Eq),
        (">", LabelOp::Gt),
        ("<", LabelOp::Lt),
    ] {
        if let Some((key, value)) = term.split_once(src) {
            let r = req(key, op, vec![value.trim().to_owned()]);
            return r.check().map(|()| r);
        }
    }
    if term.contains(char::is_whitespace) {
        return Err("unexpected space; did you mean \"in (…)\"?".to_owned());
    }
    let r = req(term, LabelOp::Exists, Vec::new());
    r.check().map(|()| r)
}

/// A label key: an optional DNS subdomain prefix and `/`, then a name.
pub fn label_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("missing key".to_owned());
    }
    let (prefix, name) = match key.split_once('/') {
        Some((p, n)) => (Some(p), n),
        None => (None, key),
    };
    if let Some(p) = prefix {
        let ok = !p.is_empty()
            && p.len() <= 253
            && p.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    && !part.starts_with('-')
                    && !part.ends_with('-')
            });
        if !ok {
            return Err(format!("bad key prefix \"{p}\""));
        }
    }
    if name.is_empty() || !label_name(name) {
        return Err(format!("bad key \"{key}\""));
    }
    Ok(())
}

/// A label value: empty, or a name.
fn label_value(value: &str) -> Result<(), String> {
    if value.is_empty() || label_name(value) {
        Ok(())
    } else {
        Err(format!("bad value \"{value}\""))
    }
}

/// At most 63 alphanumerics, `-`, `_` and `.`, starting and ending with
/// an alphanumeric.
fn label_name(s: &str) -> bool {
    s.len() <= 63
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.ends_with(|c: char| c.is_ascii_alphanumeric())
}

/// The operator of one field selector requirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldOp {
    /// `field=value`
    Eq,
    /// `field==value`
    DoubleEq,
    /// `field!=value`
    NotEq,
}

impl FieldOp {
    /// The operators a builder offers (`==` is kept when parsed, not offered).
    pub const MENU: [Self; 2] = [Self::Eq, Self::NotEq];

    /// How the operator is written.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::DoubleEq => "==",
            Self::NotEq => "!=",
        }
    }
}

/// One requirement of a field selector; `value` is unescaped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldReq {
    pub field: String,
    pub op: FieldOp,
    pub value: String,
}

impl FieldReq {
    /// Check the requirement as a builder holds it.
    ///
    /// # Errors
    /// What is wrong with it.
    pub fn check(&self) -> Result<(), String> {
        let field = &self.field;
        if field.is_empty() {
            return Err("missing field".to_owned());
        }
        if !field
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
        {
            return Err(format!("bad field \"{field}\""));
        }
        Ok(())
    }
}

impl std::fmt::Display for FieldReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.field, self.op.label())?;
        for c in self.value.chars() {
            if matches!(c, '\\' | ',' | '=') {
                f.write_str("\\")?;
            }
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

/// Check `src` as a Kubernetes field selector: comma-separated
/// `field=value`, `field==value` or `field!=value`, with `\,`, `\=` and
/// `\\` escaping those characters in values.
///
/// # Errors
/// What is wrong with the first bad term.
pub fn validate_field_selector(src: &str) -> Result<(), String> {
    parse_field_selector(src).map(drop)
}

/// Parse `src` as a Kubernetes field selector (see
/// [`validate_field_selector`]); blank parses to no requirements.
///
/// # Errors
/// What is wrong with the first bad term.
pub fn parse_field_selector(src: &str) -> Result<Vec<FieldReq>, String> {
    if src.trim().is_empty() {
        return Ok(Vec::new());
    }
    split_escaped(src)
        .into_iter()
        .map(|term| {
            let term = term.trim();
            if term.is_empty() {
                return Err("empty term".to_owned());
            }
            field_term(term).map_err(|e| format!("\"{term}\": {e}"))
        })
        .collect()
}

/// Split `src` at the commas not escaped with `\`.
fn split_escaped(src: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut escaped) = (0, false);
    for (i, c) in src.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            ',' => {
                out.push(&src[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&src[start..]);
    out
}

fn field_term(term: &str) -> Result<FieldReq, String> {
    let mut escaped = false;
    let mut found = None;
    for (i, c) in term.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '!' if term[i + 1..].starts_with('=') => {
                found = Some((i, FieldOp::NotEq, 2));
                break;
            }
            '=' if term[i + 1..].starts_with('=') => {
                found = Some((i, FieldOp::DoubleEq, 2));
                break;
            }
            '=' => {
                found = Some((i, FieldOp::Eq, 1));
                break;
            }
            _ => {}
        }
    }
    let (at, op, len) = found.ok_or("expected field=value or field!=value")?;
    let req = FieldReq {
        field: term[..at].trim().to_owned(),
        op,
        value: unescape_field_value(term[at + len..].trim())?,
    };
    req.check().map(|()| req)
}

/// `value` with its `\,`, `\=` and `\\` escapes undone.
fn unescape_field_value(value: &str) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(e @ ('\\' | ',' | '=')) => out.push(e),
                Some(e) => return Err(format!("bad escape \"\\{e}\"")),
                None => return Err("\"\\\" at the end".to_owned()),
            }
        } else if matches!(c, ',' | '=') {
            return Err(format!("\"{c}\" in a value must be escaped as \"\\{c}\""));
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ResourceMatcher;

    fn render_label_selector(reqs: &[LabelReq]) -> String {
        reqs.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    fn render_field_selector(reqs: &[FieldReq]) -> String {
        reqs.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    fn res(group: &str, kind: &str) -> ApiResourceInfo {
        ApiResourceInfo {
            group: group.to_owned(),
            version: "v1".to_owned(),
            kind: kind.to_owned(),
            plural: format!("{}s", kind.to_lowercase()),
            namespaced: true,
            is_crd: !group.is_empty(),
        }
    }

    fn filter(name: &str) -> FilterSection {
        FilterSection {
            name: name.to_owned(),
            ..FilterSection::default()
        }
    }

    #[test]
    fn extra_labels_join_the_filter() {
        use std::collections::hash_map::DefaultHasher;
        let hash = |f: &ObjectFilter| {
            let mut h = DefaultHasher::new();
            f.hash(&mut h);
            h.finish()
        };
        let f = ObjectFilter::compile(&FilterSection {
            label_selector: "app=web".into(),
            ..filter("f")
        })
        .unwrap();
        let a = f.with_extra_labels("team=a");
        assert_eq!(a.selectors.labels.as_deref(), Some("app=web,team=a"));
        let b = f.with_extra_labels("team=b");
        assert_ne!(a, b);
        assert_ne!(hash(&a), hash(&b));
        let only = ObjectFilter::labels_only("team=a");
        assert_eq!(only.selectors.labels.as_deref(), Some("team=a"));
        assert_eq!(only.selectors.fields, None);
        assert!(!only.filters_rows());
        let none = ObjectFilter::compile(&filter("g")).unwrap();
        assert_eq!(none.with_extra_labels("team=a"), only);
    }

    #[test]
    fn label_selectors() {
        for ok in [
            "app",
            "!app",
            "app=web",
            "app==web",
            "app!=web",
            "app=",
            "tier in (a, b),env notin (prod)",
            "app.kubernetes.io/name=x, !canary",
            "replicas>2",
            "a in (x),b",
        ] {
            assert_eq!(validate_label_selector(ok), Ok(()), "{ok}");
        }
        for bad in [
            "app=web,",
            "a in ()",
            "a in (x",
            "a) ",
            "a among (x)",
            "a=b c",
            "-a=b",
            "Bad_Prefix/a=b",
            "a>x",
            "a b",
            "a in ((x))",
        ] {
            assert!(validate_label_selector(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn field_selectors() {
        for ok in [
            "status.phase=Running",
            "metadata.name!=x,spec.nodeName==n",
            "a=",
        ] {
            assert_eq!(validate_field_selector(ok), Ok(()), "{ok}");
        }
        for bad in [
            "status.phase",
            "=x",
            "a b=c",
            "a=b,",
            "a=b=c",
            "a=b\\q",
            "a=b\\",
        ] {
            assert!(validate_field_selector(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn label_selectors_round_trip() {
        assert_eq!(parse_label_selector("  "), Ok(Vec::new()));
        let reqs = parse_label_selector(
            "app, !canary,a=b,a==b,a!=,tier in (x, y),env notin (prod),n>2,n<-1",
        )
        .unwrap();
        let ops: Vec<LabelOp> = reqs.iter().map(|r| r.op).collect();
        assert_eq!(
            ops,
            [
                LabelOp::Exists,
                LabelOp::NotExists,
                LabelOp::Eq,
                LabelOp::DoubleEq,
                LabelOp::NotEq,
                LabelOp::In,
                LabelOp::NotIn,
                LabelOp::Gt,
                LabelOp::Lt,
            ]
        );
        assert_eq!(reqs[5].values, ["x", "y"]);
        assert_eq!(reqs[4].values, [""]);
        let text = render_label_selector(&reqs);
        assert_eq!(
            text,
            "app,!canary,a=b,a==b,a!=,tier in (x,y),env notin (prod),n>2,n<-1"
        );
        assert_eq!(parse_label_selector(&text), Ok(reqs));
    }

    #[test]
    fn label_requirements_check() {
        let req = |key: &str, op, values: &[&str]| LabelReq {
            key: key.to_owned(),
            op,
            values: values.iter().map(|v| (*v).to_owned()).collect(),
        };
        assert_eq!(req("app", LabelOp::Exists, &[]).check(), Ok(()));
        assert_eq!(req("a.io/x", LabelOp::In, &["a", "b"]).check(), Ok(()));
        assert!(req("", LabelOp::Exists, &[]).check().is_err());
        assert!(req("app", LabelOp::In, &[""]).check().is_err());
        assert!(req("app", LabelOp::Gt, &["x"]).check().is_err());
        assert!(req("app", LabelOp::Eq, &["a b"]).check().is_err());
        assert!(req("app", LabelOp::Eq, &[]).check().is_err());
    }

    #[test]
    fn field_selectors_round_trip() {
        assert_eq!(parse_field_selector(""), Ok(Vec::new()));
        let reqs = parse_field_selector("status.phase!=Succeeded, metadata.name==a\\,b\\=c\\\\,x=")
            .unwrap();
        assert_eq!(
            reqs,
            [
                FieldReq {
                    field: "status.phase".into(),
                    op: FieldOp::NotEq,
                    value: "Succeeded".into(),
                },
                FieldReq {
                    field: "metadata.name".into(),
                    op: FieldOp::DoubleEq,
                    value: "a,b=c\\".into(),
                },
                FieldReq {
                    field: "x".into(),
                    op: FieldOp::Eq,
                    value: String::new(),
                },
            ]
        );
        let text = render_field_selector(&reqs);
        assert_eq!(
            text,
            "status.phase!=Succeeded,metadata.name==a\\,b\\=c\\\\,x="
        );
        assert_eq!(parse_field_selector(&text), Ok(reqs));
        let bad = FieldReq {
            field: "a b".into(),
            op: FieldOp::Eq,
            value: String::new(),
        };
        assert!(bad.check().is_err());
    }

    #[test]
    fn compile_reports_and_skips() {
        let mut bad_labels = filter("Bad");
        bad_labels.label_selector = "a in (".into();
        let mut bad_name = filter("Name");
        bad_name.object_name = "/(/".into();
        let mut bad_kind = filter("Kind");
        bad_kind.resources = vec![ResourceMatcher::default()];
        let (out, errors) = compile(&[
            filter("A"),
            filter("A"),
            filter(" "),
            bad_labels,
            bad_name,
            bad_kind,
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(errors.len(), 5, "{errors:?}");
        assert!(errors[0].contains("same name"));
        assert_eq!(errors[1], "filter 3: no name");
        assert!(errors[2].starts_with("filter \"Bad\": label selector"));
        assert!(errors[3].starts_with("filter \"Name\": name: "));
        assert!(errors[4].starts_with("filter \"Kind\": kind 1: "));
    }

    #[test]
    fn kinds_with_and_without_matchers() {
        let list = [
            res("", "Pod"),
            res("apps", "Deployment"),
            res("metrics.k8s.io", "PodMetrics"),
        ];
        let (out, _) = compile(&[filter("All")]);
        assert!(out[0].all_kinds());
        // Metrics are left out of "every kind", but can be named.
        assert_eq!(out[0].kinds(&list).len(), 2);
        let mut metrics = filter("Metrics");
        metrics.resources = vec![ResourceMatcher {
            group: Some("metrics.k8s.io".into()),
            ..ResourceMatcher::default()
        }];
        let (out, _) = compile(&[metrics]);
        assert_eq!(out[0].kinds(&list).len(), 1);
        let mut f = filter("Apps");
        f.resources = vec![ResourceMatcher {
            group: Some("apps".into()),
            ..ResourceMatcher::default()
        }];
        let (out, _) = compile(&[f]);
        let kinds = out[0].kinds(&list);
        assert_eq!(kinds.len(), 1);
        assert_eq!(kinds[0].kind, "Deployment");
    }

    #[test]
    fn kinds_take_wildcards_and_regexes() {
        let list = [
            res("cert-manager.io", "Certificate"),
            res("acme.cert-manager.io", "Order"),
            res("gateway.networking.k8s.io", "HTTPRoute"),
            res("gateway.networking.k8s.io", "Gateway"),
            res("apps", "Deployment"),
        ];
        let kinds = |m: ResourceMatcher| -> Vec<String> {
            let mut f = filter("F");
            f.resources = vec![m];
            let (out, errors) = compile(&[f]);
            assert!(errors.is_empty(), "{errors:?}");
            out[0].kinds(&list).iter().map(|r| r.kind.clone()).collect()
        };
        let wildcard = ResourceMatcher {
            group: Some("*cert-manager.io".into()),
            ..ResourceMatcher::default()
        };
        assert_eq!(kinds(wildcard), ["Certificate", "Order"]);
        let regex = ResourceMatcher {
            kind: Some("/route$/".into()),
            ..ResourceMatcher::default()
        };
        assert_eq!(kinds(regex), ["HTTPRoute"]);
        let version = ResourceMatcher {
            group: Some("/^gateway\\./".into()),
            version: Some("v?".into()),
            ..ResourceMatcher::default()
        };
        assert_eq!(kinds(version), ["HTTPRoute", "Gateway"]);
    }

    #[test]
    fn object_filter_parts() {
        let mut f = filter("F");
        f.label_selector = " app=web ".into();
        f.namespaces = vec!["a".into(), " b ".into(), String::new()];
        f.object_name = "web-*".into();
        let o = ObjectFilter::compile(&f).unwrap();
        assert_eq!(o.selectors.labels.as_deref(), Some("app=web"));
        assert_eq!(o.selectors.fields, None);
        assert_eq!(o.namespaces, ["a", "b"]);
        assert_eq!(o.watch_namespace(Some("z")), None);
        assert!(o.filters_rows());
        assert!(o.keeps("a", "web-1"));
        assert!(!o.keeps("c", "web-1"));
        assert!(!o.keeps("b", "db-1"));
        // Cluster-scoped objects have no namespace to check.
        assert!(o.keeps("", "web-x"));

        // One namespace is watched directly; an exact name goes to the
        // server too.
        let mut f = filter("G");
        f.field_selector = "status.phase=Running".into();
        f.namespaces = vec!["a".into()];
        f.object_name = "web".into();
        let o = ObjectFilter::compile(&f).unwrap();
        assert_eq!(o.watch_namespace(Some("z")).as_deref(), Some("a"));
        assert_eq!(
            o.selectors.fields.as_deref(),
            Some("status.phase=Running,metadata.name=web")
        );
        let o = ObjectFilter::compile(&filter("H")).unwrap();
        assert_eq!(o.watch_namespace(Some("z")).as_deref(), Some("z"));
        assert!(!o.filters_rows());
        assert_eq!(o.summary(), "Every object");
    }

    #[test]
    fn nav_ids_round_trip() {
        let id = nav_id("My filter", "api:a.io/widgets");
        assert_eq!(split_nav(&id), Some(("My filter", "api:a.io/widgets")));
        assert_eq!(split_nav("Pods"), None);
        assert_eq!(split_nav("api:a.io/widgets"), None);
    }
}
