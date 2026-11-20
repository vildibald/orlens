//! Rows of any API resource: name, namespace and age, plus the cells of the
//! CRD's `additionalPrinterColumns` (read from `DynamicObject`s) or of the
//! API server's Table rendering (for everything else).

use std::sync::Arc;

use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::{
    CustomResourceColumnDefinition, CustomResourceDefinition,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::serde_json::{self, Value};
use kube::api::DynamicObject;

use super::{Uid, created, name, namespace, secs};
use crate::backend::store::intern::Interner;

/// The value type of a printer column, as the CRD declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColType {
    String,
    Integer,
    Number,
    Boolean,
    Date,
    /// A condition-like status (`True`, `False`, `1/2`), shown colored.
    Status,
}

impl ColType {
    fn parse(s: &str) -> Self {
        match s {
            "integer" => Self::Integer,
            "number" => Self::Number,
            "boolean" => Self::Boolean,
            "date" => Self::Date,
            _ => Self::String,
        }
    }
}

/// Where a column's values come from.
#[derive(Clone, Debug)]
enum Source {
    /// A CRD printer column's `JSONPath` into the object, pre-parsed; `None`
    /// if it uses syntax we don't support, so the cell stays empty.
    Path {
        path: Option<Vec<Step>>,
        /// Evaluated against the object's metadata rather than its body.
        on_metadata: bool,
    },
    /// Cell `n` of a row of the API server's Table rendering.
    TableCell(usize),
    /// Computed from the object's body by code, for what a `JSONPath`
    /// can't express (sums, formatted references).
    Derived(fn(&Value) -> Option<String>),
}

/// One column beyond name, namespace and age: a CRD printer column, or a
/// column of the server-side Table rendering (what kubectl shows).
#[derive(Clone, Debug)]
pub struct PrinterColumn {
    pub name: String,
    pub ty: ColType,
    source: Source,
}

impl PrinterColumn {
    pub fn new(name: &str, json_path: &str, ty: ColType) -> Self {
        let path = parse_path(json_path);
        let on_metadata = matches!(path.as_deref(), Some([Step::Field(f), ..]) if f == "metadata");
        Self {
            name: name.to_owned(),
            ty,
            source: Source::Path { path, on_metadata },
        }
    }

    /// Column `index` of a server-side Table.
    pub fn table_cell(name: &str, index: usize, ty: ColType) -> Self {
        Self {
            name: name.to_owned(),
            ty,
            source: Source::TableCell(index),
        }
    }

    /// A column computed from the object's body by `f`.
    pub fn derived(name: &str, ty: ColType, f: fn(&Value) -> Option<String>) -> Self {
        Self {
            name: name.to_owned(),
            ty,
            source: Source::Derived(f),
        }
    }

    /// Whether the values come from the server-side Table rendering.
    pub const fn is_table_cell(&self) -> bool {
        matches!(self.source, Source::TableCell(_))
    }

    fn from_def(d: &CustomResourceColumnDefinition) -> Self {
        Self::new(&d.name, &d.json_path, ColType::parse(&d.type_))
    }

    /// The object's creation time, which the table always shows as Age.
    fn is_creation_timestamp(&self) -> bool {
        matches!(
            &self.source,
            Source::Path { path: Some(p), .. }
                if matches!(p.as_slice(), [Step::Field(m), Step::Field(c)] if m == "metadata" && c == "creationTimestamp")
        )
    }

    /// The cell of this column for `obj`; `meta` is the object's metadata as
    /// JSON (under a `metadata` key), built only for columns that need it.
    fn eval(&self, obj: &DynamicObject, meta: &mut Option<Value>, strings: &mut Interner) -> Cell {
        let (path, on_metadata) = match &self.source {
            Source::Path {
                path: Some(path),
                on_metadata,
            } => (path, on_metadata),
            Source::Derived(f) => {
                let v = f(&obj.data).map(Value::String);
                return Cell::from_values(v.as_ref().as_slice(), self.ty, strings);
            }
            Source::Path { path: None, .. } | Source::TableCell(_) => return Cell::Empty,
        };
        let root = if *on_metadata {
            meta.get_or_insert_with(|| {
                let m = serde_json::to_value(&obj.metadata).unwrap_or_default();
                Value::Object(std::iter::once(("metadata".to_owned(), m)).collect())
            })
        } else {
            &obj.data
        };
        Cell::from_values(&select(root, path), self.ty, strings)
    }
}

/// The printer columns of `version` of `crd` that kubectl shows by default
/// (priority 0), minus the creation timestamp: the table always has Age.
pub fn printer_columns(crd: &CustomResourceDefinition, version: &str) -> Vec<PrinterColumn> {
    crd.spec
        .versions
        .iter()
        .find(|v| v.name == version)
        .and_then(|v| v.additional_printer_columns.as_deref())
        .unwrap_or_default()
        .iter()
        .filter(|d| d.priority.unwrap_or(0) == 0)
        .map(PrinterColumn::from_def)
        .filter(|c| !c.is_creation_timestamp())
        .collect()
}

/// The columns of a server-side `Table` (`meta.k8s.io/v1`) that kubectl
/// shows by default, minus Name and Age: the table has its own, and the
/// server's Age is text frozen at request time. `None` if `table` is not a
/// Table (the server ignored the request for one).
pub fn table_columns(table: &Value) -> Option<Vec<PrinterColumn>> {
    if table.get("kind")?.as_str()? != "Table" {
        return None;
    }
    let defs = table.get("columnDefinitions")?.as_array()?;
    Some(
        defs.iter()
            .enumerate()
            .filter(|(_, d)| d.get("priority").and_then(Value::as_i64).unwrap_or(0) == 0)
            .filter_map(|(i, d)| {
                let name = d.get("name")?.as_str()?;
                let ty = d.get("type").and_then(Value::as_str).unwrap_or_default();
                // Date cells are server-humanized (`5d`): sort them as text.
                let ty = match ColType::parse(ty) {
                    ColType::Date => ColType::String,
                    t => t,
                };
                (name != "Name" && name != "Age").then(|| PrinterColumn::table_cell(name, i, ty))
            })
            .collect(),
    )
}

/// One printer-column value, typed so columns sort by value, not text.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Empty,
    Text(Arc<str>),
    Int(i64),
    Num(f64),
    Bool(bool),
    /// Unix seconds; shown as an age.
    Date(i64),
    /// A [`ColType::Status`] value.
    Status(Arc<str>),
}

impl Cell {
    fn from_values(values: &[&Value], ty: ColType, strings: &mut Interner) -> Self {
        match values {
            [] | [Value::Null] => Self::Empty,
            [v] => Self::typed(v, ty, strings)
                .unwrap_or_else(|| Self::Text(strings.intern(&scalar(v)))),
            many => {
                let joined: Vec<String> = many.iter().map(|v| scalar(v)).collect();
                Self::Text(strings.intern(&joined.join(",")))
            }
        }
    }

    /// `v` as `ty`, if it is one.
    fn typed(v: &Value, ty: ColType, strings: &mut Interner) -> Option<Self> {
        match ty {
            ColType::Integer => v
                .as_i64()
                .or_else(|| v.as_str()?.parse().ok())
                .map(Self::Int),
            ColType::Number => v
                .as_f64()
                .or_else(|| v.as_str()?.parse().ok())
                .map(Self::Num),
            ColType::Boolean => v
                .as_bool()
                .or_else(|| v.as_str()?.parse().ok())
                .map(Self::Bool),
            ColType::Date => serde_json::from_value::<Time>(v.clone())
                .ok()
                .map(|t| Self::Date(secs(Some(&t)))),
            ColType::Status => Some(Self::Status(strings.intern(&scalar(v)))),
            ColType::String => None,
        }
    }
}

/// Text of a JSON value: strings unquoted, anything else as compact JSON.
fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A row of any resource kind.
#[derive(Clone, Debug)]
pub struct DynamicRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub created: i64,
    /// One per printer column, in order.
    pub cells: Box<[Cell]>,
}

impl DynamicRow {
    /// Project `obj` onto name, namespace, age and the `cols` cells.
    /// `None` if it has no uid.
    pub fn from_dynamic(
        obj: &DynamicObject,
        cols: &[PrinterColumn],
        strings: &mut Interner,
    ) -> Option<Self> {
        let meta = &obj.metadata;
        let uid = Uid::from_meta(meta)?;
        let mut meta_json = None;
        let cells = cols
            .iter()
            .map(|c| c.eval(obj, &mut meta_json, strings))
            .collect();
        Some(Self {
            uid,
            name: name(meta),
            namespace: namespace(meta, strings),
            created: created(meta),
            cells,
        })
    }

    /// Project a row of a server-side Table (with `includeObject=Metadata`,
    /// the default) onto name, namespace, age and the `cols` cells. `None`
    /// if it has no uid.
    pub fn from_table_row(
        row: &Value,
        cols: &[PrinterColumn],
        strings: &mut Interner,
    ) -> Option<Self> {
        let meta = row.get("object")?.get("metadata")?;
        let text = |k: &str| meta.get(k).and_then(Value::as_str).unwrap_or_default();
        let uid = Uid::parse(meta.get("uid")?.as_str()?);
        let created = meta
            .get("creationTimestamp")
            .and_then(|t| serde_json::from_value::<Time>(t.clone()).ok());
        let row_cells = row.get("cells").and_then(Value::as_array);
        let cells = cols
            .iter()
            .map(|c| match c.source {
                Source::TableCell(i) => {
                    let v = row_cells.and_then(|cs| cs.get(i));
                    Cell::from_values(v.as_slice(), c.ty, strings)
                }
                Source::Path { .. } | Source::Derived(_) => Cell::Empty,
            })
            .collect();
        Some(Self {
            uid,
            name: text("name").into(),
            namespace: strings.intern(text("namespace")),
            created: secs(created.as_ref()),
            cells,
        })
    }
}

/// The uid and resource version of a server-side Table row.
pub fn table_row_ids(row: &Value) -> (Option<Uid>, Option<&str>) {
    let meta = row.get("object").and_then(|o| o.get("metadata"));
    let field = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_str);
    (field("uid").map(Uid::parse), field("resourceVersion"))
}

row_ids!(DynamicRow);

/// One step of a parsed `JSONPath`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// `.name` or `['name']`.
    Field(String),
    /// `[2]`.
    Index(usize),
    /// `[*]`: every element of an array or value of an object.
    All,
    /// `[?(@.a.b=="v")]`: array elements whose `a.b` equals `v`.
    Filter(Vec<String>, String),
}

/// Parse the `JSONPath` subset CRD printer columns use in practice: `.a.b`,
/// `.a[0]`, `.a[*].b`, `.a['k.with.dots']` and `.a[?(@.k=="v")].b`, with or
/// without a leading `$` and surrounding `{}`.
fn parse_path(path: &str) -> Option<Vec<Step>> {
    let p = path.trim();
    let p = p
        .strip_prefix('{')
        .and_then(|p| p.strip_suffix('}'))
        .unwrap_or(p);
    let mut rest = p.strip_prefix('$').unwrap_or(p);
    let mut steps = Vec::new();
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('.') {
            let end = r.find(['.', '[']).unwrap_or(r.len());
            if end == 0 {
                return None;
            }
            steps.push(Step::Field(r[..end].to_owned()));
            rest = &r[end..];
        } else if let Some(r) = rest.strip_prefix("[?(") {
            let end = r.find(")]")?;
            steps.push(parse_filter(&r[..end])?);
            rest = &r[end + 2..];
        } else {
            let r = rest.strip_prefix('[')?;
            let end = r.find(']')?;
            let inner = r[..end].trim();
            steps.push(match inner {
                "*" => Step::All,
                _ => match unquote(inner) {
                    Some(key) => Step::Field(key.to_owned()),
                    None => Step::Index(inner.parse().ok()?),
                },
            });
            rest = &r[end + 1..];
        }
    }
    Some(steps)
}

/// `@.a.b=="v"` (or `'v'`).
fn parse_filter(expr: &str) -> Option<Step> {
    let (lhs, rhs) = expr.split_once("==")?;
    let key = lhs.trim().strip_prefix("@.")?;
    let value = unquote(rhs.trim())?;
    Some(Step::Filter(
        key.split('.').map(str::to_owned).collect(),
        value.to_owned(),
    ))
}

/// The contents of a `'…'` or `"…"` literal.
fn unquote(s: &str) -> Option<&str> {
    ['\'', '"']
        .into_iter()
        .find_map(|q| s.strip_prefix(q)?.strip_suffix(q))
}

/// Every value `steps` reaches from `root`.
fn select<'a>(root: &'a Value, steps: &[Step]) -> Vec<&'a Value> {
    let mut cur = vec![root];
    for step in steps {
        cur = cur
            .into_iter()
            .flat_map(|v| -> Vec<&Value> {
                match (step, v) {
                    (Step::Field(f), Value::Object(m)) => m.get(f).into_iter().collect(),
                    (Step::Index(i), Value::Array(a)) => a.get(*i).into_iter().collect(),
                    (Step::All, Value::Array(a)) => a.iter().collect(),
                    (Step::All, Value::Object(m)) => m.values().collect(),
                    (Step::Filter(key, want), Value::Array(a)) => a
                        .iter()
                        .filter(|e| {
                            let mut f = Some(*e);
                            for k in key {
                                f = f.and_then(|f| f.get(k));
                            }
                            f.is_some_and(|f| scalar(f) == *want)
                        })
                        .collect(),
                    _ => Vec::new(),
                }
            })
            .collect();
    }
    cur
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::rows::RowKey;
    use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::{
        CustomResourceDefinitionSpec, CustomResourceDefinitionVersion,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
    use kube::api::{ApiResource, GroupVersionKind};
    use serde_json::json;

    fn obj(data: Value) -> DynamicObject {
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("example.com", "v1", "Widget"),
            "widgets",
        );
        let mut o = DynamicObject::new("w1", &ar).data(data);
        o.metadata = ObjectMeta {
            name: Some("w1".to_owned()),
            namespace: Some("ns".to_owned()),
            uid: Some("00000000-0000-0000-0000-000000000001".to_owned()),
            labels: Some([("app".to_owned(), "web".to_owned())].into()),
            ..Default::default()
        };
        o
    }

    fn cell(path: &str, ty: ColType, data: Value) -> Cell {
        let col = PrinterColumn::new("c", path, ty);
        let row = DynamicRow::from_dynamic(&obj(data), &[col], &mut Interner::default()).unwrap();
        row.cells[0].clone()
    }

    fn text(s: &str) -> Cell {
        Cell::Text(s.into())
    }

    #[test]
    fn parses_supported_paths() {
        assert_eq!(
            parse_path(".spec.replicas"),
            Some(vec![
                Step::Field("spec".into()),
                Step::Field("replicas".into())
            ])
        );
        assert_eq!(
            parse_path("{$.a[0]['b.c'][*]}"),
            Some(vec![
                Step::Field("a".into()),
                Step::Index(0),
                Step::Field("b.c".into()),
                Step::All
            ])
        );
        assert_eq!(
            parse_path(r#".c[?(@.type=="Ready")].status"#),
            Some(vec![
                Step::Field("c".into()),
                Step::Filter(vec!["type".into()], "Ready".into()),
                Step::Field("status".into()),
            ])
        );
        assert_eq!(parse_path(".a[x]"), None);
        assert_eq!(parse_path("a..b"), None);
    }

    #[test]
    fn evaluates_fields_indexes_wildcards_and_filters() {
        let data = json!({
            "spec": {"replicas": 3, "ratio": "0.5", "on": true, "hosts": ["a", "b"]},
            "status": {"conditions": [
                {"type": "Synced", "status": "False"},
                {"type": "Ready", "status": "True"},
            ]},
        });
        assert_eq!(
            cell(".spec.replicas", ColType::Integer, data.clone()),
            Cell::Int(3)
        );
        assert_eq!(
            cell(".spec.ratio", ColType::Number, data.clone()),
            Cell::Num(0.5)
        );
        assert_eq!(
            cell(".spec.on", ColType::Boolean, data.clone()),
            Cell::Bool(true)
        );
        assert_eq!(
            cell(".spec.hosts[1]", ColType::String, data.clone()),
            text("b")
        );
        assert_eq!(
            cell(".spec.hosts[*]", ColType::String, data.clone()),
            text("a,b")
        );
        assert_eq!(
            cell(
                r#".status.conditions[?(@.type=="Ready")].status"#,
                ColType::String,
                data.clone()
            ),
            text("True")
        );
        assert_eq!(
            cell(".spec.missing", ColType::String, data.clone()),
            Cell::Empty
        );
        // A value of the wrong type falls back to its text.
        assert_eq!(
            cell(".spec.hosts", ColType::Integer, data),
            text(r#"["a","b"]"#)
        );
    }

    #[test]
    fn reads_metadata_and_dates() {
        let data = json!({"status": {"at": "2024-01-01T00:00:00Z"}});
        assert_eq!(
            cell(".status.at", ColType::Date, data.clone()),
            Cell::Date(1_704_067_200)
        );
        assert_eq!(
            cell(".metadata.labels.app", ColType::String, data),
            text("web")
        );
    }

    #[test]
    fn row_keeps_identity() {
        let row = DynamicRow::from_dynamic(&obj(json!({})), &[], &mut Interner::default()).unwrap();
        assert_eq!(row.name(), "w1");
        assert_eq!(row.namespace(), "ns");
        assert_eq!(row.uid(), &Uid::Uuid(1));
        assert!(row.cells.is_empty());
    }

    #[test]
    fn printer_columns_of_the_version_at_priority_zero() {
        let def = |name: &str, path: &str, priority| CustomResourceColumnDefinition {
            name: name.to_owned(),
            json_path: path.to_owned(),
            type_: "string".to_owned(),
            priority,
            ..Default::default()
        };
        let version = |name: &str, cols| CustomResourceDefinitionVersion {
            name: name.to_owned(),
            additional_printer_columns: Some(cols),
            ..Default::default()
        };
        let crd = CustomResourceDefinition {
            spec: CustomResourceDefinitionSpec {
                versions: vec![
                    version("v1alpha1", vec![def("Old", ".a", None)]),
                    version(
                        "v1",
                        vec![
                            def("Ready", ".r", None),
                            def("Wide", ".w", Some(1)),
                            def("Age", ".metadata.creationTimestamp", Some(0)),
                        ],
                    ),
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        let names: Vec<String> = printer_columns(&crd, "v1")
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, ["Ready"]);
        assert!(printer_columns(&crd, "v2").is_empty());
    }

    fn lease_table() -> Value {
        json!({
            "kind": "Table",
            "apiVersion": "meta.k8s.io/v1",
            "metadata": {"resourceVersion": "42"},
            "columnDefinitions": [
                {"name": "Name", "type": "string", "priority": 0},
                {"name": "Holder", "type": "string", "priority": 0},
                {"name": "Renewals", "type": "integer", "priority": 0},
                {"name": "Detail", "type": "string", "priority": 1},
                {"name": "Age", "type": "date", "priority": 0},
            ],
            "rows": [{
                "cells": ["l1", "node-a", 7, "x", "5d"],
                "object": {"kind": "PartialObjectMetadata", "metadata": {
                    "name": "l1",
                    "namespace": "kube-system",
                    "uid": "00000000-0000-0000-0000-000000000002",
                    "resourceVersion": "41",
                    "creationTimestamp": "2024-01-01T00:00:00Z",
                }},
            }],
        })
    }

    #[test]
    fn table_columns_skip_name_age_and_wide_columns() {
        let cols = table_columns(&lease_table()).unwrap();
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Holder", "Renewals"]);
        assert!(cols.iter().all(PrinterColumn::is_table_cell));
        assert!(table_columns(&json!({"kind": "LeaseList", "items": []})).is_none());
    }

    #[test]
    fn table_rows_become_dynamic_rows() {
        let table = lease_table();
        let cols = table_columns(&table).unwrap();
        let row = &table["rows"][0];
        let r = DynamicRow::from_table_row(row, &cols, &mut Interner::default()).unwrap();
        assert_eq!(r.name(), "l1");
        assert_eq!(r.namespace(), "kube-system");
        assert_eq!(r.uid(), &Uid::Uuid(2));
        assert_eq!(r.created, 1_704_067_200);
        assert_eq!(&*r.cells, [text("node-a"), Cell::Int(7)]);
        assert_eq!(table_row_ids(row), (Some(Uid::Uuid(2)), Some("41")));
    }
}
