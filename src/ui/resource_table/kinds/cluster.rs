use std::cmp::Ordering;

use gpui_kit::SharedString;
use gpui_kit::component::table::Column;
use gpui_kit::px;

use super::super::metrics::{Capacity, UsageSpec};
use super::super::model::contains_ci;
use super::super::{
    CellStyle, TableRow, TypedRow, ViewSpec, age, age_col, by_age, col, name_col, ns_col, or_dash,
};
use crate::backend::metrics::{MetricsTarget, Usage};
use crate::backend::store::{CrdRow, EventRow, NamespaceRow, NodeRow};
use crate::ui::theme::Tokens;

impl TypedRow for NodeRow {
    const USAGE: Option<UsageSpec> = Some(UsageSpec {
        target: MetricsTarget::Nodes,
        cpu_col: 3,
        mem_col: 4,
    });

    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            col("Status", 170.),
            col("Roles", 140.),
            col("CPU", 100.),
            col("Memory", 110.),
            col("Version", 100.),
            col("Internal IP", 120.),
            age_col(),
        ]
    }
}

impl TableRow for NodeRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 => CellStyle::Status,
            5..=7 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.status.to_string(),
            2 => or_dash(Some(&self.roles)),
            // 3, 4: CPU and memory, filled by the table from metrics.
            5 => or_dash(Some(&self.version)),
            6 => or_dash(self.internal_ip.as_deref()),
            7 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.status.cmp(&o.status),
            2 => self.roles.cmp(&o.roles),
            5 => self.version.cmp(&o.version),
            6 => self.internal_ip.cmp(&o.internal_ip),
            7 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.status, q)
            || contains_ci(&self.roles, q)
            || self
                .internal_ip
                .as_deref()
                .is_some_and(|ip| contains_ci(ip, q))
    }

    fn allocatable(&self, _: &Capacity) -> Option<Usage> {
        Some(self.allocatable)
    }
}

impl TypedRow for NamespaceRow {
    fn columns() -> Vec<Column> {
        vec![name_col(), col("Status", 110.), age_col()]
    }
}

impl TableRow for NamespaceRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 => CellStyle::Status,
            2 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.status.to_string(),
            2 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.status.cmp(&o.status),
            2 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q) || contains_ci(&self.status, q)
    }
}

impl TypedRow for CrdRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            col("Group", 180.),
            col("Kind", 160.),
            col("Versions", 120.),
            col("Scope", 100.),
            age_col(),
        ]
    }
}

impl TableRow for CrdRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            3..=5 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.group.to_string(),
            2 => self.kind.to_string(),
            3 => self.versions.to_string(),
            4 => self.scope.to_string(),
            5 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.group.cmp(&o.group),
            2 => self.kind.cmp(&o.kind),
            3 => self.versions.cmp(&o.versions),
            4 => self.scope.cmp(&o.scope),
            5 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q) || contains_ci(&self.kind, q)
    }
}

/// Events lead with the message: their names are generated and uninformative.
impl TypedRow for EventRow {
    fn columns() -> Vec<Column> {
        vec![
            col("Message", 480.).min_width(px(160.)).fixed_left(),
            ns_col(),
            col("Type", 80.),
            col("Reason", 140.),
            col("Object", 220.),
            col("Count", 60.),
            col("Last seen", 80.),
        ]
    }
}

impl TableRow for EventRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match col {
            0 if &*self.kind == "Warning" => CellStyle::Color(t.warning),
            1 | 6 => CellStyle::Muted,
            2 => CellStyle::Status,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.message.to_string(),
            1 => self.namespace.to_string(),
            2 => self.kind.to_string(),
            3 => self.reason.to_string(),
            4 => self.object.to_string(),
            5 => self.count.to_string(),
            6 => age(now, self.last_seen),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.message.cmp(&o.message),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.kind.cmp(&o.kind),
            3 => self.reason.cmp(&o.reason),
            4 => self.object.cmp(&o.object),
            5 => self.count.cmp(&o.count),
            6 => by_age(self.last_seen, o.last_seen),
            _ => Ordering::Equal,
        }
    }

    /// Newest first.
    fn default_order(&self, o: &Self) -> Ordering {
        by_age(self.last_seen, o.last_seen).then_with(|| self.name.cmp(&o.name))
    }

    fn details(&self, _: &ViewSpec, now: i64) -> Vec<(SharedString, SharedString)> {
        let mut d: Vec<(SharedString, SharedString)> = Self::columns()
            .into_iter()
            .enumerate()
            .map(|(i, c)| (c.name, self.cell_text(i, now).into()))
            .collect();
        d.insert(0, ("Kind".into(), "Event".into()));
        d.push(("First seen".into(), age(now, self.created).into()));
        d
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.message, q)
            || contains_ci(&self.namespace, q)
            || contains_ci(&self.reason, q)
            || contains_ci(&self.object, q)
            || contains_ci(&self.kind, q)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::Uid;

    fn event(n: u128, last_seen: i64) -> EventRow {
        EventRow {
            uid: Uid::Uuid(n),
            name: format!("e{n}").into(),
            namespace: "default".into(),
            kind: "Normal".into(),
            reason: "Pulled".into(),
            object: "Pod/a".into(),
            message: "ok".into(),
            count: 1,
            last_seen,
            created: 0,
        }
    }

    #[test]
    fn events_default_to_newest_first() {
        let (old, new) = (event(1, 100), event(2, 200));
        assert_eq!(new.default_order(&old), Ordering::Less);
        assert!(event(3, 0).matches("pod/a"));
    }

    #[test]
    fn cluster_kinds_have_no_namespace_column() {
        for names in [
            NodeRow::columns(),
            NamespaceRow::columns(),
            crate::backend::store::PvRow::columns(),
        ]
        .map(|c| c.iter().map(|c| c.name.to_string()).collect::<Vec<_>>())
        {
            assert!(!names.iter().any(|n| n == "Namespace"), "{names:?}");
        }
    }
}
