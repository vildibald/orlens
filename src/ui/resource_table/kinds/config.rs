use std::cmp::Ordering;

use gpui_kit::component::table::Column;
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::{ConfigMap, Secret};

use super::super::model::contains_ci;
use super::super::{
    CellStyle, Data, TableRow, TypedRow, age, age_col, by_age, col, name_col, ns_col, or_dash,
};
use crate::backend::store::{ConfigMapRow, HpaRow, ResourceQuotaRow, SecretRow};
use crate::ui::theme::Tokens;

/// UTF-8 text, or `<N bytes>` for binary values.
fn bytes(b: &ByteString) -> String {
    std::str::from_utf8(&b.0).map_or_else(|_| format!("<{} bytes>", b.0.len()), str::to_owned)
}

impl TypedRow for ConfigMapRow {
    fn columns() -> Vec<Column> {
        vec![name_col(), ns_col(), col("Keys", 60.), age_col()]
    }

    fn data(cm: &ConfigMap) -> Option<Data> {
        let text = cm
            .data
            .iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.clone()));
        let binary = cm
            .binary_data
            .iter()
            .flatten()
            .map(|(k, v)| (k.clone(), format!("<{} bytes>", v.0.len())));
        let mut entries: Vec<_> = text.chain(binary).collect();
        entries.sort();
        Some(Data {
            secret: false,
            entries,
        })
    }
}

impl TableRow for ConfigMapRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 3 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.keys.to_string(),
            3 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.keys.cmp(&o.keys),
            3 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }
}

impl TypedRow for SecretRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Type", 220.),
            col("Keys", 60.),
            age_col(),
        ]
    }

    fn data(s: &Secret) -> Option<Data> {
        Some(Data {
            secret: true,
            entries: s
                .data
                .iter()
                .flatten()
                .map(|(k, v)| (k.clone(), bytes(v)))
                .collect(),
        })
    }
}

impl TableRow for SecretRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 4 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.kind.to_string(),
            3 => self.keys.to_string(),
            4 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.kind.cmp(&o.kind),
            3 => self.keys.cmp(&o.keys),
            4 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q) || contains_ci(&self.namespace, q) || contains_ci(&self.kind, q)
    }
}

impl TypedRow for ResourceQuotaRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Request", 280.),
            col("Limit", 220.),
            age_col(),
        ]
    }
}

impl TableRow for ResourceQuotaRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 4 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => or_dash(self.request.as_deref()),
            3 => or_dash(self.limit.as_deref()),
            4 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.request.cmp(&o.request),
            3 => self.limit.cmp(&o.limit),
            4 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }
}

impl TypedRow for HpaRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Reference", 180.),
            col("Targets", 180.),
            col("Min", 50.),
            col("Max", 50.),
            col("Replicas", 70.),
            age_col(),
        ]
    }
}

impl TableRow for HpaRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 7 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.reference.to_string(),
            3 => or_dash(self.targets.as_deref()),
            4 => self.min.to_string(),
            5 => self.max.to_string(),
            6 => self.replicas.to_string(),
            7 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.reference.cmp(&o.reference),
            3 => self.targets.cmp(&o.targets),
            4 => self.min.cmp(&o.min),
            5 => self.max.cmp(&o.max),
            6 => self.replicas.cmp(&o.replicas),
            7 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || contains_ci(&self.reference, q)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn secret_data_is_decoded_and_marked_secret() {
        let s = Secret {
            data: Some(BTreeMap::from([
                ("password".to_owned(), ByteString(b"hunter2".to_vec())),
                ("blob".to_owned(), ByteString(vec![0xff, 0xfe])),
            ])),
            ..Default::default()
        };
        let d = SecretRow::data(&s).unwrap();
        assert!(d.secret);
        assert_eq!(
            d.entries,
            [
                ("blob".to_owned(), "<2 bytes>".to_owned()),
                ("password".to_owned(), "hunter2".to_owned()),
            ]
        );
    }

    #[test]
    fn config_map_data_is_not_secret() {
        let cm = ConfigMap {
            data: Some(BTreeMap::from([("a".to_owned(), "1".to_owned())])),
            binary_data: Some(BTreeMap::from([(
                "b".to_owned(),
                ByteString(vec![1, 2, 3]),
            )])),
            ..Default::default()
        };
        let d = ConfigMapRow::data(&cm).unwrap();
        assert!(!d.secret);
        assert_eq!(
            d.entries,
            [
                ("a".to_owned(), "1".to_owned()),
                ("b".to_owned(), "<3 bytes>".to_owned()),
            ]
        );
    }
}
