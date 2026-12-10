//! Filtering, sorting and multi-selection over a [`RowStore`], with no gpui
//! state, so it can be unit-tested.
//!
//! Selection is keyed by [`Uid`], not by row index: re-sorts, upserts and
//! removals never move it onto a different object.

use std::cmp::Ordering;

use gpui_kit::component::table::ColumnSort;
use indexmap::IndexSet;

use super::TableRow;
use super::metrics::{self, Capacity, MetricsState, UsageCol, UsageSpec};
use crate::backend::store::{RowStore, Uid};

/// Modifiers of a row click.
#[derive(Clone, Copy, Default)]
pub struct ClickMods {
    /// Ctrl (Cmd on macOS): add or remove the row.
    pub toggle: bool,
    /// Shift: select from the anchor to the row.
    pub range: bool,
}

pub struct TableModel<R> {
    pub store: RowStore<R>,
    /// Usage history, for tables with usage columns.
    pub metrics: Option<MetricsState>,
    /// The maximum usage is shown against, for pods.
    pub caps: Capacity,
    /// The usage columns, if the table has them.
    usage: Option<UsageSpec>,
    /// Store indices of the visible rows, in display order.
    order: Vec<usize>,
    query: String,
    sort: Option<(usize, ColumnSort)>,
    /// Store and metrics generations `order` was computed for; `None`
    /// forces a recompute.
    order_for: Option<(u64, u64)>,
    /// In selection order; the last one is the most recent.
    selected: IndexSet<Uid>,
    /// Where a shift-click range starts.
    anchor: Option<Uid>,
    /// The focused row: shown in the details drawer, moved by the keyboard.
    cursor: Option<Uid>,
}

impl<R> Default for TableModel<R> {
    fn default() -> Self {
        Self {
            store: RowStore::default(),
            metrics: None,
            caps: Capacity::default(),
            usage: None,
            order: Vec::new(),
            query: String::new(),
            sort: None,
            order_for: None,
            selected: IndexSet::new(),
            anchor: None,
            cursor: None,
        }
    }
}

/// ASCII case-insensitive substring test, without allocating. Kubernetes
/// names are DNS labels, so ASCII folding is enough.
pub fn contains_ci(hay: &str, needle: &str) -> bool {
    needle.is_empty()
        || hay
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

impl<R: TableRow> TableModel<R> {
    /// A model whose `usage` columns are filled from its metrics.
    pub fn with_usage(usage: Option<UsageSpec>) -> Self {
        Self {
            metrics: usage.map(|_| MetricsState::default()),
            usage,
            ..Self::default()
        }
    }

    /// The row's latest usage, if the table polls metrics.
    fn latest(&self, r: &R) -> Option<crate::backend::metrics::Usage> {
        self.metrics.as_ref()?.latest(r.uid())
    }

    /// Text of usage column `col` of `r`; `None` if `col` is not one.
    pub fn usage_text(&self, r: &R, col: usize) -> Option<String> {
        let which = self.usage?.col(col)?;
        Some(self.latest(r).map_or_else(
            || "-".to_owned(),
            |u| metrics::amount(u, which, r.allocatable(&self.caps)),
        ))
    }

    /// Order of `a` and `b` by column `col`, ascending; rows without usage
    /// sort first.
    fn compare(&self, a: &R, b: &R, col: usize) -> Ordering {
        self.usage.and_then(|u| u.col(col)).map_or_else(
            || a.compare(b, col),
            |which| {
                let key = |r: &R| {
                    self.latest(r).map(|u| match which {
                        UsageCol::Cpu => u.cpu_m,
                        UsageCol::Mem => u.mem_kib,
                    })
                };
                key(a).cmp(&key(b))
            },
        )
    }

    pub fn set_query(&mut self, query: &str) {
        if self.query != query {
            query.clone_into(&mut self.query);
            self.order_for = None;
        }
    }

    /// Sort by column `col`; [`ColumnSort::Default`] restores the kind's default order.
    pub fn set_sort(&mut self, col: usize, sort: ColumnSort) {
        self.sort = (sort != ColumnSort::Default).then_some((col, sort));
        self.order_for = None;
    }

    /// Recompute the visible order if the store, query or sort changed.
    /// Returns whether it was recomputed.
    pub fn refresh_order(&mut self) -> bool {
        let generation = (
            self.store.generation(),
            self.metrics.as_ref().map_or(0, MetricsState::generation),
        );
        if self.order_for == Some(generation) {
            return false;
        }
        let rows = self.store.rows();
        let q = self.query.as_str();
        self.order.clear();
        self.order.extend(
            rows.values()
                .enumerate()
                .filter(|(_, r)| r.matches(q))
                .map(|(i, _)| i),
        );
        let primary = self.sort.map(|(col, s)| (col, s == ColumnSort::Descending));
        let mut order = std::mem::take(&mut self.order);
        order.sort_unstable_by(|&a, &b| {
            let (a, b) = (&rows[a], &rows[b]);
            primary
                .map_or(Ordering::Equal, |(col, desc)| {
                    let o = self.compare(a, b, col);
                    if desc { o.reverse() } else { o }
                })
                .then_with(|| a.default_order(b))
        });
        self.order = order;
        self.order_for = Some(generation);
        true
    }

    pub const fn len(&self) -> usize {
        self.order.len()
    }

    pub fn row(&self, visible: usize) -> Option<&R> {
        self.order
            .get(visible)
            .and_then(|&i| self.store.rows().get_index(i))
            .map(|(_, r)| r)
    }

    fn uid_at(&self, visible: usize) -> Option<Uid> {
        self.row(visible).map(|r| r.uid().clone())
    }

    /// Current visible index of `uid`, if it exists and passes the filter.
    pub fn index_of(&self, uid: &Uid) -> Option<usize> {
        let i = self.store.rows().get_index_of(uid)?;
        self.order.iter().position(|&o| o == i)
    }

    pub const fn cursor(&self) -> Option<&Uid> {
        self.cursor.as_ref()
    }

    pub fn cursor_index(&self) -> Option<usize> {
        self.cursor.as_ref().and_then(|u| self.index_of(u))
    }

    pub fn is_selected(&self, visible: usize) -> bool {
        self.row(visible)
            .is_some_and(|r| self.selected.contains(r.uid()))
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    /// Selected rows in display order.
    pub fn selected_rows(&self) -> impl Iterator<Item = &R> {
        let rows = self.store.rows();
        self.order
            .iter()
            .filter_map(|&i| rows.get_index(i))
            .filter(|(uid, _)| self.selected.contains(*uid))
            .map(|(_, r)| r)
    }

    /// Select only the row at `visible` and make it the cursor and anchor.
    pub fn select_only(&mut self, visible: usize) {
        let Some(uid) = self.uid_at(visible) else {
            return;
        };
        self.selected.clear();
        self.selected.insert(uid.clone());
        self.anchor = Some(uid.clone());
        self.cursor = Some(uid);
    }

    pub fn click(&mut self, visible: usize, mods: ClickMods) {
        let Some(uid) = self.uid_at(visible) else {
            return;
        };
        let anchor = self.anchor.as_ref().and_then(|a| self.index_of(a));
        match (mods, anchor) {
            (ClickMods { range: true, .. }, Some(anchor)) => {
                if !mods.toggle {
                    self.selected.clear();
                }
                for i in anchor.min(visible)..=anchor.max(visible) {
                    if let Some(u) = self.uid_at(i) {
                        self.selected.insert(u);
                    }
                }
                self.cursor = Some(uid);
            }
            (ClickMods { toggle: true, .. }, _) => {
                if self.selected.shift_remove(&uid) {
                    self.cursor = self.selected.last().cloned();
                } else {
                    self.selected.insert(uid.clone());
                    self.cursor = Some(uid.clone());
                }
                self.anchor = Some(uid);
            }
            _ => self.select_only(visible),
        }
    }

    /// Select every visible row, keeping the cursor if it is visible.
    pub fn select_all(&mut self) {
        let rows = self.store.rows();
        self.selected.clear();
        self.selected.extend(
            self.order
                .iter()
                .filter_map(|&i| rows.get_index(i))
                .map(|(u, _)| u.clone()),
        );
        if self.cursor_index().is_none() {
            self.cursor = self.selected.first().cloned();
        }
        self.anchor.clone_from(&self.cursor);
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.cursor = None;
    }

    /// Forget selected rows that left the store. A removed cursor moves to
    /// the most recently selected remaining row.
    pub fn prune(&mut self) {
        let rows = self.store.rows();
        self.selected.retain(|u| rows.contains_key(u));
        if self.anchor.as_ref().is_some_and(|u| !rows.contains_key(u)) {
            self.anchor = None;
        }
        if self.cursor.as_ref().is_some_and(|u| !rows.contains_key(u)) {
            self.cursor = self.selected.last().cloned();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::rows::test_support::pod_row;
    use crate::backend::store::table::RowEvent;
    use crate::backend::store::{PodRow, RowKey};

    /// Pod column index of Restarts (see `PodRow::columns`).
    const RESTARTS: usize = 4;

    fn pod(n: u128, name: &str, restarts: u32) -> PodRow {
        PodRow {
            restarts,
            ..pod_row(n, name)
        }
    }

    fn model(rows: Vec<PodRow>) -> TableModel<PodRow> {
        let mut m = TableModel::default();
        m.store.apply([RowEvent::Reset(rows)]);
        m.refresh_order();
        m
    }

    fn names(m: &TableModel<PodRow>) -> Vec<&str> {
        (0..m.len()).map(|i| m.row(i).unwrap().name()).collect()
    }

    fn selected(m: &TableModel<PodRow>) -> Vec<&str> {
        m.selected_rows().map(RowKey::name).collect()
    }

    const TOGGLE: ClickMods = ClickMods {
        toggle: true,
        range: false,
    };
    const RANGE: ClickMods = ClickMods {
        toggle: false,
        range: true,
    };

    #[test]
    fn filter_is_case_insensitive() {
        let mut m = model(vec![
            pod(1, "api-7f", 0),
            pod(2, "web-1", 0),
            pod(3, "API-2", 0),
        ]);
        m.set_query("api");
        assert!(m.refresh_order());
        assert_eq!(names(&m), ["API-2", "api-7f"]);
        assert!(!m.refresh_order(), "unchanged inputs keep the cached order");
        assert!(contains_ci("anything", ""));
        assert!(!contains_ci("ab", "abc"));
    }

    #[test]
    fn sorts_by_column_with_name_tiebreak() {
        let mut m = model(vec![pod(1, "c", 2), pod(2, "a", 5), pod(3, "b", 2)]);
        assert_eq!(names(&m), ["a", "b", "c"]);
        m.set_sort(RESTARTS, ColumnSort::Ascending);
        m.refresh_order();
        assert_eq!(names(&m), ["b", "c", "a"]);
        m.set_sort(RESTARTS, ColumnSort::Descending);
        m.refresh_order();
        assert_eq!(names(&m), ["a", "b", "c"]);
        m.set_sort(RESTARTS, ColumnSort::Default);
        m.refresh_order();
        assert_eq!(names(&m), ["a", "b", "c"]);
    }

    #[test]
    fn click_toggle_and_range() {
        let mut m = model((0..6).map(|i| pod(i, &format!("p{i}"), 0)).collect());
        m.click(1, ClickMods::default());
        assert_eq!(selected(&m), ["p1"]);
        m.click(3, RANGE);
        assert_eq!(selected(&m), ["p1", "p2", "p3"]);
        assert_eq!(m.cursor_index(), Some(3));
        m.click(5, TOGGLE);
        assert_eq!(selected(&m), ["p1", "p2", "p3", "p5"]);
        m.click(2, TOGGLE);
        assert_eq!(selected(&m), ["p1", "p3", "p5"]);
        assert_eq!(m.cursor_index(), Some(5), "cursor falls back to latest");
        // Anchor is now p2: shift-click p4 replaces the selection with p2..=p4.
        m.click(4, RANGE);
        assert_eq!(selected(&m), ["p2", "p3", "p4"]);
        m.select_all();
        assert_eq!(m.selected_count(), 6);
        m.clear();
        assert_eq!(m.selected_count(), 0);
        assert_eq!(m.cursor(), None);
    }

    #[test]
    fn selection_follows_uid_across_updates() {
        let mut m = model(vec![pod(1, "a", 0), pod(2, "b", 0), pod(3, "c", 0)]);
        m.click(1, ClickMods::default());
        m.click(2, TOGGLE);
        assert_eq!(m.cursor_index(), Some(2));

        // A new row sorts first and shifts every index; the selection stays on b and c.
        m.store.apply([RowEvent::Upsert(pod(9, "0-new", 0))]);
        m.refresh_order();
        assert_eq!(selected(&m), ["b", "c"]);
        assert_eq!(m.cursor_index(), Some(3));

        // Re-sort, and an update of a selected row.
        m.set_sort(RESTARTS, ColumnSort::Descending);
        m.store.apply([RowEvent::Upsert(pod(2, "b", 7))]);
        m.refresh_order();
        assert_eq!(names(&m), ["b", "0-new", "a", "c"]);
        assert_eq!(selected(&m), ["b", "c"]);
        assert_eq!(m.cursor_index(), Some(3));
    }

    #[test]
    fn prune_drops_removed_rows_and_moves_cursor() {
        let mut m = model(vec![pod(1, "a", 0), pod(2, "b", 0), pod(3, "c", 0)]);
        m.click(0, ClickMods::default());
        m.click(2, TOGGLE);
        m.store.apply([RowEvent::Remove(Uid::Uuid(3))]);
        m.prune();
        m.refresh_order();
        assert_eq!(selected(&m), ["a"]);
        assert_eq!(m.cursor_index(), Some(0));
        m.store.apply([RowEvent::Remove(Uid::Uuid(1))]);
        m.prune();
        assert_eq!(m.cursor(), None);
    }

    #[test]
    fn sorts_by_usage_and_resorts_on_new_samples() {
        use crate::backend::metrics::{MetricsEvent, Usage};
        use crate::ui::resource_table::TypedRow;
        use std::sync::Arc;

        let usage = <PodRow as TypedRow>::USAGE.unwrap();
        let mut m = TableModel::with_usage(Some(usage));
        m.store.apply([RowEvent::Reset(vec![
            pod(1, "a", 0),
            pod(2, "b", 0),
            pod(3, "c", 0),
        ])]);
        let sample = |cpu: [u32; 2]| MetricsEvent::Sample {
            at: 0,
            usage: [("a", cpu[0]), ("b", cpu[1])]
                .into_iter()
                .map(|(n, cpu_m)| {
                    let u = Usage { cpu_m, mem_kib: 1 };
                    (Arc::from("default"), n.into(), u)
                })
                .collect(),
        };
        m.metrics
            .as_mut()
            .unwrap()
            .apply(sample([300, 100]), m.store.rows());
        m.set_sort(usage.cpu_col, ColumnSort::Descending);
        m.refresh_order();
        assert_eq!(names(&m), ["a", "b", "c"], "no usage sorts last descending");
        let a = m.row(0).unwrap();
        assert_eq!(m.usage_text(a, usage.cpu_col).as_deref(), Some("300m"));
        assert_eq!(m.usage_text(a, usage.mem_col).as_deref(), Some("1Ki"));
        assert_eq!(m.usage_text(a, RESTARTS), None);

        m.metrics
            .as_mut()
            .unwrap()
            .apply(sample([100, 300]), m.store.rows());
        assert!(m.refresh_order(), "a new sample invalidates the order");
        assert_eq!(names(&m), ["b", "a", "c"]);
    }

    #[test]
    fn filtered_out_cursor_has_no_index_but_stays_selected() {
        let mut m = model(vec![pod(1, "api", 0), pod(2, "web", 0)]);
        m.click(1, ClickMods::default());
        m.set_query("api");
        m.refresh_order();
        assert_eq!(m.cursor_index(), None);
        assert!(m.cursor().is_some());
        m.set_query("");
        m.refresh_order();
        assert_eq!(m.cursor_index(), Some(1));
    }
}
