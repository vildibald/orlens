use std::cmp::Ordering;

use gpui_kit::component::table::Column;

use super::super::model::contains_ci;
use super::super::{
    CellStyle, TableRow, TypedRow, age, age_col, by_age, col, name_col, ns_col, or_dash,
};
use crate::backend::store::{PvRow, PvcRow, StorageClassRow};
use crate::ui::theme::Tokens;

impl TypedRow for PvcRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Status", 100.),
            col("Volume", 200.),
            col("Capacity", 80.),
            col("Access modes", 100.),
            col("Storage class", 120.),
            age_col(),
        ]
    }
}

impl TableRow for PvcRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 7 => CellStyle::Muted,
            2 => CellStyle::Status,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.status.to_string(),
            3 => or_dash(self.volume.as_deref()),
            4 => or_dash(self.capacity.as_deref()),
            5 => or_dash(Some(&self.access_modes)),
            6 => or_dash(self.storage_class.as_deref()),
            7 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.status.cmp(&o.status),
            3 => self.volume.cmp(&o.volume),
            // Quantities as strings: good enough to group equal sizes.
            4 => self.capacity.cmp(&o.capacity),
            5 => self.access_modes.cmp(&o.access_modes),
            6 => self.storage_class.cmp(&o.storage_class),
            7 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || contains_ci(&self.status, q)
            || self
                .storage_class
                .as_deref()
                .is_some_and(|c| contains_ci(c, q))
    }
}

impl TypedRow for PvRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            col("Capacity", 80.),
            col("Access modes", 100.),
            col("Reclaim policy", 110.),
            col("Status", 100.),
            col("Claim", 220.),
            col("Storage class", 120.),
            age_col(),
        ]
    }
}

impl TableRow for PvRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            7 => CellStyle::Muted,
            4 => CellStyle::Status,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => or_dash(self.capacity.as_deref()),
            2 => or_dash(Some(&self.access_modes)),
            3 => or_dash(self.reclaim_policy.as_deref()),
            4 => self.status.to_string(),
            5 => or_dash(self.claim.as_deref()),
            6 => or_dash(self.storage_class.as_deref()),
            7 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.capacity.cmp(&o.capacity),
            2 => self.access_modes.cmp(&o.access_modes),
            3 => self.reclaim_policy.cmp(&o.reclaim_policy),
            4 => self.status.cmp(&o.status),
            5 => self.claim.cmp(&o.claim),
            6 => self.storage_class.cmp(&o.storage_class),
            7 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.status, q)
            || self.claim.as_deref().is_some_and(|c| contains_ci(c, q))
            || self
                .storage_class
                .as_deref()
                .is_some_and(|c| contains_ci(c, q))
    }
}

impl TypedRow for StorageClassRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            col("Provisioner", 220.),
            col("Reclaim policy", 110.),
            col("Binding mode", 160.),
            col("Allow expansion", 110.),
            col("Default", 70.),
            age_col(),
        ]
    }
}

impl TableRow for StorageClassRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            6 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        let yes_no = |b: bool| if b { "Yes" } else { "No" }.to_owned();
        match col {
            0 => self.name.to_string(),
            1 => self.provisioner.to_string(),
            2 => self.reclaim_policy.to_string(),
            3 => self.binding_mode.to_string(),
            4 => yes_no(self.allow_expansion),
            5 => yes_no(self.default),
            6 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.provisioner.cmp(&o.provisioner),
            2 => self.reclaim_policy.cmp(&o.reclaim_policy),
            3 => self.binding_mode.cmp(&o.binding_mode),
            4 => self.allow_expansion.cmp(&o.allow_expansion),
            5 => self.default.cmp(&o.default),
            6 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q) || contains_ci(&self.provisioner, q)
    }
}
