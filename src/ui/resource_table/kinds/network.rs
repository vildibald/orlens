use std::cmp::Ordering;

use gpui_kit::component::table::Column;

use super::super::model::contains_ci;
use super::super::{
    CellStyle, TableRow, TypedRow, age, age_col, by_age, col, name_col, ns_col, or_dash,
};
use crate::backend::store::{EndpointSliceRow, IngressRow, NetworkPolicyRow, ServiceRow};
use crate::ui::theme::Tokens;

impl TypedRow for ServiceRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Type", 100.),
            col("Cluster IP", 110.),
            col("External IP", 130.),
            col("Ports", 160.),
            age_col(),
        ]
    }
}

impl TableRow for ServiceRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 6 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.kind.to_string(),
            3 => self.cluster_ip.as_deref().unwrap_or("None").to_owned(),
            4 => or_dash(self.external.as_deref()),
            5 => or_dash(Some(&self.ports)),
            6 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.kind.cmp(&o.kind),
            3 => self.cluster_ip.cmp(&o.cluster_ip),
            4 => self.external.cmp(&o.external),
            5 => self.ports.cmp(&o.ports),
            6 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || contains_ci(&self.kind, q)
            || self
                .cluster_ip
                .as_deref()
                .is_some_and(|ip| contains_ci(ip, q))
            || self.external.as_deref().is_some_and(|e| contains_ci(e, q))
    }
}

impl TypedRow for IngressRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Class", 100.),
            col("Hosts", 220.),
            col("Address", 130.),
            col("Ports", 70.),
            age_col(),
        ]
    }
}

impl TableRow for IngressRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 6 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => or_dash(self.class.as_deref()),
            3 => or_dash(Some(&self.hosts)),
            4 => or_dash(self.address.as_deref()),
            5 => if self.tls { "80, 443" } else { "80" }.to_owned(),
            6 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.class.cmp(&o.class),
            3 => self.hosts.cmp(&o.hosts),
            4 => self.address.cmp(&o.address),
            5 => self.tls.cmp(&o.tls),
            6 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q) || contains_ci(&self.namespace, q) || contains_ci(&self.hosts, q)
    }
}

impl TypedRow for EndpointSliceRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Address type", 100.),
            col("Endpoints", 260.),
            col("Ports", 140.),
            age_col(),
        ]
    }
}

impl TableRow for EndpointSliceRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 5 => CellStyle::Muted,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.address_type.to_string(),
            3 => or_dash(self.endpoints.as_deref()),
            4 => or_dash(self.ports.as_deref()),
            5 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.address_type.cmp(&o.address_type),
            3 => self.endpoints.cmp(&o.endpoints),
            4 => self.ports.cmp(&o.ports),
            5 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || self.endpoints.as_deref().is_some_and(|e| contains_ci(e, q))
    }
}

impl TypedRow for NetworkPolicyRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Pod selector", 240.),
            col("Policy types", 120.),
            age_col(),
        ]
    }
}

impl TableRow for NetworkPolicyRow {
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
            2 => self.pod_selector.to_string(),
            3 => self.policy_types.to_string(),
            4 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.pod_selector.cmp(&o.pod_selector),
            3 => self.policy_types.cmp(&o.policy_types),
            4 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || contains_ci(&self.pod_selector, q)
    }
}
