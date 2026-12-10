use std::cmp::Ordering;

use gpui_kit::SharedString;

use super::super::metrics::{Capacity, UsageSpec};
use super::super::model::contains_ci;
use super::super::{
    CellStyle, TableRow, TypedRow, ViewSpec, age, age_col, by_age, col, duration, name_col, ns_col,
    or_dash,
};
use crate::backend::metrics::{MetricsTarget, Usage};
use crate::backend::store::{
    CronJobRow, DaemonSetRow, DeploymentRow, JobRow, PodRow, ReplicaSetRow, StatefulSetRow,
};
use crate::ui::theme::Tokens;
use gpui_kit::component::table::Column;

/// Warning color when fewer than `want` are ready.
const fn ready_style(ready: u32, want: u32, t: &Tokens) -> CellStyle {
    if ready < want {
        CellStyle::Color(t.warning)
    } else {
        CellStyle::Plain
    }
}

impl TypedRow for PodRow {
    const USAGE: Option<UsageSpec> = Some(UsageSpec {
        target: MetricsTarget::Pods,
        cpu_col: 5,
        mem_col: 6,
    });

    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Ready", 60.),
            col("Status", 150.),
            col("Restarts", 80.),
            col("CPU", 100.),
            col("Memory", 120.),
            age_col(),
            col("Node", 140.),
            col("IP", 120.),
        ]
    }
}

impl TableRow for PodRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match col {
            1 | 7..=9 => CellStyle::Muted,
            2 => {
                let done = matches!(&*self.status, "Completed" | "Succeeded");
                if done {
                    CellStyle::Plain
                } else {
                    ready_style(self.ready.into(), self.containers.into(), t)
                }
            }
            3 => CellStyle::Status,
            4 if self.restarts > 0 => CellStyle::Color(t.warning),
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => format!("{}/{}", self.ready, self.containers),
            3 => self.status.to_string(),
            4 => self.restarts.to_string(),
            // 5, 6: CPU and memory, filled by the table from metrics.
            7 => age(now, self.created),
            8 => or_dash(self.node.as_deref()),
            9 => self.ip.map_or_else(|| "-".to_owned(), |ip| ip.to_string()),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => (self.ready, self.containers).cmp(&(o.ready, o.containers)),
            3 => self.status.cmp(&o.status),
            4 => self.restarts.cmp(&o.restarts),
            7 => by_age(self.created, o.created),
            8 => self.node.cmp(&o.node),
            9 => self.ip.cmp(&o.ip),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || contains_ci(&self.status, q)
            || self.node.as_deref().is_some_and(|n| contains_ci(n, q))
    }

    fn allocatable(&self, caps: &Capacity) -> Option<Usage> {
        caps.pod_max(&self.uid, self.node.as_deref())
    }

    fn details(&self, _: &ViewSpec, now: i64) -> Vec<(SharedString, SharedString)> {
        vec![
            ("Kind".into(), "Pod".into()),
            ("Namespace".into(), self.namespace.to_string().into()),
            ("Status".into(), self.status.to_string().into()),
            ("Ready".into(), self.cell_text(2, now).into()),
            ("Restarts".into(), self.restarts.to_string().into()),
            ("Node".into(), self.cell_text(8, now).into()),
            ("Pod IP".into(), self.cell_text(9, now).into()),
            (
                "Controlled by".into(),
                or_dash(self.owner_kind.as_deref()).into(),
            ),
            ("Age".into(), age(now, self.created).into()),
        ]
    }
}

impl TypedRow for DeploymentRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Ready", 70.),
            col("Up-to-date", 90.),
            col("Available", 80.),
            age_col(),
        ]
    }
}

impl TableRow for DeploymentRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match col {
            1 | 5 => CellStyle::Muted,
            2 => ready_style(self.ready, self.desired, t),
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => format!("{}/{}", self.ready, self.desired),
            3 => self.updated.to_string(),
            4 => self.available.to_string(),
            5 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => (self.ready, self.desired).cmp(&(o.ready, o.desired)),
            3 => self.updated.cmp(&o.updated),
            4 => self.available.cmp(&o.available),
            5 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }
}

impl TypedRow for StatefulSetRow {
    fn columns() -> Vec<Column> {
        vec![name_col(), ns_col(), col("Ready", 70.), age_col()]
    }
}

impl TableRow for StatefulSetRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match col {
            1 | 3 => CellStyle::Muted,
            2 => ready_style(self.ready, self.desired, t),
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => format!("{}/{}", self.ready, self.desired),
            3 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => (self.ready, self.desired).cmp(&(o.ready, o.desired)),
            3 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }
}

impl TypedRow for DaemonSetRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Desired", 70.),
            col("Current", 70.),
            col("Ready", 70.),
            col("Up-to-date", 90.),
            col("Available", 80.),
            age_col(),
        ]
    }
}

impl TableRow for DaemonSetRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match col {
            1 | 7 => CellStyle::Muted,
            4 => ready_style(self.ready, self.desired, t),
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.desired.to_string(),
            3 => self.current.to_string(),
            4 => self.ready.to_string(),
            5 => self.updated.to_string(),
            6 => self.available.to_string(),
            7 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.desired.cmp(&o.desired),
            3 => self.current.cmp(&o.current),
            4 => self.ready.cmp(&o.ready),
            5 => self.updated.cmp(&o.updated),
            6 => self.available.cmp(&o.available),
            7 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }
}

impl TypedRow for ReplicaSetRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Desired", 70.),
            col("Current", 70.),
            col("Ready", 70.),
            col("Controlled by", 120.),
            age_col(),
        ]
    }
}

impl TableRow for ReplicaSetRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match col {
            1 | 5 | 6 => CellStyle::Muted,
            4 => ready_style(self.ready, self.desired, t),
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.desired.to_string(),
            3 => self.current.to_string(),
            4 => self.ready.to_string(),
            5 => or_dash(self.owner_kind.as_deref()),
            6 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.desired.cmp(&o.desired),
            3 => self.current.cmp(&o.current),
            4 => self.ready.cmp(&o.ready),
            5 => self.owner_kind.cmp(&o.owner_kind),
            6 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }
}

impl TypedRow for JobRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Completions", 100.),
            col("Status", 120.),
            col("Duration", 80.),
            age_col(),
        ]
    }
}

impl TableRow for JobRow {
    fn style(&self, col: usize, _: &Tokens) -> CellStyle {
        match col {
            1 | 4 | 5 => CellStyle::Muted,
            3 => CellStyle::Status,
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => format!("{}/{}", self.succeeded, self.completions),
            3 => self.status.to_string(),
            4 => self.duration(now).map_or_else(|| "-".to_owned(), duration),
            5 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => (self.succeeded, self.completions).cmp(&(o.succeeded, o.completions)),
            3 => self.status.cmp(&o.status),
            // Finished jobs by run time, then running ones, earliest start
            // (longest running) last.
            4 => {
                let key = |j: &Self| {
                    if j.finish == 0 {
                        (1, -j.start)
                    } else {
                        (0, j.finish - j.start)
                    }
                };
                key(self).cmp(&key(o))
            }
            5 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || contains_ci(&self.status, q)
    }
}

impl TypedRow for CronJobRow {
    fn columns() -> Vec<Column> {
        vec![
            name_col(),
            ns_col(),
            col("Schedule", 120.),
            col("Suspend", 70.),
            col("Active", 60.),
            col("Last schedule", 100.),
            age_col(),
        ]
    }
}

impl TableRow for CronJobRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match col {
            1 | 5 | 6 => CellStyle::Muted,
            3 if self.suspend => CellStyle::Color(t.warning),
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match col {
            0 => self.name.to_string(),
            1 => self.namespace.to_string(),
            2 => self.schedule.to_string(),
            3 => self.suspend.to_string(),
            4 => self.active.to_string(),
            5 => age(now, self.last_schedule),
            6 => age(now, self.created),
            _ => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match col {
            0 => self.name.cmp(&o.name),
            1 => self.namespace.cmp(&o.namespace),
            2 => self.schedule.cmp(&o.schedule),
            3 => self.suspend.cmp(&o.suspend),
            4 => self.active.cmp(&o.active),
            5 => by_age(self.last_schedule, o.last_schedule),
            6 => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;
    use std::sync::Arc;

    use super::*;
    use crate::backend::store::Uid;
    use crate::backend::store::rows::test_support::pod_row;

    /// Pod column indices (see `PodRow::columns`).
    const AGE: usize = 7;
    const NODE: usize = 8;
    const IP: usize = 9;

    #[test]
    fn pod_columns_in_issue_order() {
        let names: Vec<_> = PodRow::columns()
            .iter()
            .map(|c| c.name.to_string())
            .collect();
        assert_eq!(
            names,
            [
                "Name",
                "Namespace",
                "Ready",
                "Status",
                "Restarts",
                "CPU",
                "Memory",
                "Age",
                "Node",
                "IP"
            ]
        );
        let p = PodRow {
            node: Some(Arc::from("node-1")),
            ip: Some("10.1.2.3".parse().unwrap()),
            created: 40,
            ..pod_row(1, "a")
        };
        assert_eq!(p.cell_text(AGE, 100), "1m");
        assert_eq!(p.cell_text(NODE, 100), "node-1");
        assert_eq!(p.cell_text(IP, 100), "10.1.2.3");
        let none = pod_row(2, "b");
        assert_eq!(none.cell_text(NODE, 100), "-");
        assert_eq!(none.cell_text(IP, 100), "-");
        assert_eq!(none.compare(&p, IP), Ordering::Less, "no IP sorts first");
    }

    #[test]
    fn pod_filter_matches_namespace_status_and_node() {
        let p = PodRow {
            node: Some(Arc::from("worker-7")),
            status: Arc::from("CrashLoopBackOff"),
            namespace: Arc::from("payments"),
            ..pod_row(1, "api-7f")
        };
        for q in ["API", "pay", "crash", "worker-7", ""] {
            assert!(p.matches(q), "{q}");
        }
        assert!(!p.matches("web"));
    }

    #[test]
    fn default_details_list_kind_and_columns() {
        let s = StatefulSetRow {
            uid: Uid::Uuid(1),
            name: "db".into(),
            namespace: "data".into(),
            desired: 3,
            ready: 2,
            created: 0,
        };
        let d: Vec<(String, String)> = s
            .details(&ViewSpec::typed::<StatefulSetRow>(), 100)
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert_eq!(
            d,
            [
                ("Kind".into(), "StatefulSet".into()),
                ("Namespace".into(), "data".into()),
                ("Ready".into(), "2/3".into()),
                ("Age".into(), "-".into()),
            ]
        );
    }
}
