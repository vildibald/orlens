//! Discovered resources: Name, Namespace (if namespaced), the CRD's printer
//! columns, then Age.

use std::cmp::Ordering;

use gpui_kit::Hsla;
use gpui_kit::component::table::Column;

use super::super::model::contains_ci;
use super::super::{CellStyle, TableRow, age, age_col, by_age, col, name_col, ns_col};
use crate::backend::store::DynamicRow;
use crate::backend::store::rows::{Cell, ColType, PrinterColumn};
use crate::ui::theme::Tokens;

/// The columns of a dynamic view, in the order [`DynamicRow`] cells use.
pub fn dynamic_columns(cols: &[PrinterColumn], namespaced: bool) -> Vec<Column> {
    let printer = cols.iter().map(|c| {
        let width = match c.ty {
            ColType::String => 140.,
            ColType::Integer
            | ColType::Number
            | ColType::Boolean
            | ColType::Date
            | ColType::Status => 80.,
        };
        col(c.name.clone(), width)
    });
    std::iter::once(name_col())
        .chain(namespaced.then(ns_col))
        .chain(printer)
        .chain(std::iter::once(age_col()))
        .collect()
}

/// What column `col` of a row shows.
enum Slot<'a> {
    Name,
    Namespace,
    Cell(&'a Cell),
    Age,
    None,
}

impl DynamicRow {
    /// Objects of a namespaced resource always have a namespace and
    /// cluster-scoped ones never do, so the row knows whether its table has
    /// a Namespace column.
    fn slot(&self, col: usize) -> Slot<'_> {
        let ns = usize::from(!self.namespace.is_empty());
        match col {
            0 => Slot::Name,
            1 if ns == 1 => Slot::Namespace,
            c => match (c - 1 - ns).cmp(&self.cells.len()) {
                Ordering::Less => Slot::Cell(&self.cells[c - 1 - ns]),
                Ordering::Equal => Slot::Age,
                Ordering::Greater => Slot::None,
            },
        }
    }
}

fn cell_text(cell: &Cell, now: i64) -> String {
    match cell {
        Cell::Empty => String::new(),
        Cell::Text(s) | Cell::Status(s) => s.to_string(),
        Cell::Int(n) => n.to_string(),
        Cell::Num(n) => n.to_string(),
        Cell::Bool(b) => b.to_string(),
        Cell::Date(t) => age(now, *t),
    }
}

/// Order of two cells of one column; empty cells sort first.
fn compare_cells(a: &Cell, b: &Cell) -> Ordering {
    match (a, b) {
        (Cell::Text(a), Cell::Text(b)) | (Cell::Status(a), Cell::Status(b)) => a.cmp(b),
        (Cell::Int(a), Cell::Int(b)) => a.cmp(b),
        (Cell::Num(a), Cell::Num(b)) => a.total_cmp(b),
        (Cell::Bool(a), Cell::Bool(b)) => a.cmp(b),
        (Cell::Date(a), Cell::Date(b)) => by_age(*a, *b),
        // Mixed types (a value that didn't parse as the column's type):
        // group by variant.
        _ => rank(a).cmp(&rank(b)),
    }
}

/// `True` is healthy, `False` failed, anything else (`1/2`, `Unknown`)
/// partial.
fn status_cell_color(s: &str, t: &Tokens) -> Hsla {
    match s {
        "True" => t.success,
        "False" => t.danger,
        _ => t.warning,
    }
}

const fn rank(c: &Cell) -> u8 {
    match c {
        Cell::Empty => 0,
        Cell::Bool(_) => 1,
        Cell::Int(_) => 2,
        Cell::Num(_) => 3,
        Cell::Date(_) => 4,
        Cell::Text(_) => 5,
        Cell::Status(_) => 6,
    }
}

impl TableRow for DynamicRow {
    fn style(&self, col: usize, t: &Tokens) -> CellStyle {
        match self.slot(col) {
            Slot::Namespace | Slot::Age | Slot::Cell(Cell::Date(_)) => CellStyle::Muted,
            Slot::Cell(Cell::Status(s)) => CellStyle::Color(status_cell_color(s, t)),
            _ => CellStyle::Plain,
        }
    }

    fn cell_text(&self, col: usize, now: i64) -> String {
        match self.slot(col) {
            Slot::Name => self.name.to_string(),
            Slot::Namespace => self.namespace.to_string(),
            Slot::Cell(c) => cell_text(c, now),
            Slot::Age => age(now, self.created),
            Slot::None => String::new(),
        }
    }

    fn compare(&self, o: &Self, col: usize) -> Ordering {
        match (self.slot(col), o.slot(col)) {
            (Slot::Name, _) => self.name.cmp(&o.name),
            (Slot::Namespace, _) => self.namespace.cmp(&o.namespace),
            (Slot::Cell(a), Slot::Cell(b)) => compare_cells(a, b),
            (Slot::Age, _) => by_age(self.created, o.created),
            _ => Ordering::Equal,
        }
    }

    fn matches(&self, q: &str) -> bool {
        contains_ci(&self.name, q)
            || contains_ci(&self.namespace, q)
            || self
                .cells
                .iter()
                .any(|c| matches!(c, Cell::Text(s) | Cell::Status(s) if contains_ci(s, q)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::Uid;

    fn row(namespace: &str, cells: Vec<Cell>) -> DynamicRow {
        DynamicRow {
            uid: Uid::Uuid(1),
            name: "w".into(),
            namespace: namespace.into(),
            created: 100,
            cells: cells.into(),
        }
    }

    #[test]
    fn columns_frame_the_printer_columns() {
        let cols = [PrinterColumn::new("Ready", ".r", ColType::String)];
        let names = |ns| -> Vec<String> {
            dynamic_columns(&cols, ns)
                .into_iter()
                .map(|c| c.name.to_string())
                .collect()
        };
        assert_eq!(names(true), ["Name", "Namespace", "Ready", "Age"]);
        assert_eq!(names(false), ["Name", "Ready", "Age"]);
    }

    #[test]
    fn cells_follow_the_column_layout() {
        let namespaced = row("ns", vec![Cell::Text("True".into()), Cell::Int(3)]);
        let texts: Vec<String> = (0..6).map(|c| namespaced.cell_text(c, 160)).collect();
        assert_eq!(texts, ["w", "ns", "True", "3", "1m", ""]);
        let cluster = row("", vec![Cell::Date(40)]);
        let texts: Vec<String> = (0..3).map(|c| cluster.cell_text(c, 160)).collect();
        assert_eq!(texts, ["w", "2m", "1m"]);
    }

    #[test]
    fn sorts_by_typed_value() {
        let a = row("", vec![Cell::Int(9), Cell::Date(10)]);
        let b = row("", vec![Cell::Int(10), Cell::Date(20)]);
        assert_eq!(a.compare(&b, 1), Ordering::Less, "9 < 10 numerically");
        assert_eq!(
            a.compare(&b, 2),
            Ordering::Greater,
            "older sorts after newer"
        );
        assert_eq!(
            compare_cells(&Cell::Empty, &Cell::Text("a".into())),
            Ordering::Less
        );
    }

    #[test]
    fn filter_matches_text_cells() {
        let r = row("ns", vec![Cell::Text("Degraded".into())]);
        assert!(r.matches("degr"));
        assert!(!r.matches("healthy"));
    }
}
