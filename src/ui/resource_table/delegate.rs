//! [`TableDelegate`] over a [`TableModel`], fed live by a watch stream.
//!
//! `TableState` tracks a single selected row by index. We use it as the
//! keyboard cursor only and keep the real multi-selection, keyed by uid, in the
//! model. After every change that can move rows, [`sync`] points the table's
//! cursor back at the cursor uid's new index, without scrolling.

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableEvent, TableState};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc;

use super::model::{ClickMods, TableModel};
use super::{TableRow, ViewSpec, now};
use crate::backend::metrics::MetricsEvent;
use crate::backend::store::table::RowEvent;
use crate::backend::store::{NodeRow, PodLimitsRow};
use crate::backend::{StreamGuard, bridge};
use crate::ui::guard;
use crate::ui::node_shells::{self, NodeShellChoice};
use crate::ui::theme::tokens;

// The `actions!` macro derives `PartialEq` only.
#[allow(clippy::derive_partial_eq_without_eq)]
mod actions {
    gpui_kit::actions!(
        resource_table,
        [
            CopyName,
            CopyQualifiedName,
            Cordon,
            DeleteSelected,
            Drain,
            OpenShell,
            PortForward,
            Restart,
            Scale,
            SelectAll,
            ShowDetails,
            ShowLogs,
            Uncordon
        ]
    );
}
pub use actions::{
    CopyName, CopyQualifiedName, Cordon, DeleteSelected, Drain, OpenShell, PortForward, Restart,
    Scale, SelectAll, ShowDetails, ShowLogs, Uncordon,
};

/// Open a shell on the cursor's node in the custom pod `pod`, or in the
/// built-in one for `None`.
#[allow(clippy::unsafe_derive_deserialize)]
#[derive(Action, Clone, PartialEq, Eq, serde::Deserialize)]
#[action(namespace = resource_table, no_json)]
pub struct OpenNodeShellWith {
    pub pod: Option<String>,
}

/// Key context gpui-component gives `DataTable`.
const TABLE_CONTEXT: &str = "DataTable";

// The platform's primary modifier; this gpui rejects `secondary-` keystrokes.
#[cfg(target_os = "macos")]
const SELECT_ALL: &str = "cmd-a";
#[cfg(target_os = "macos")]
const COPY: &str = "cmd-c";
#[cfg(not(target_os = "macos"))]
const SELECT_ALL: &str = "ctrl-a";
#[cfg(not(target_os = "macos"))]
const COPY: &str = "ctrl-c";
// Mac keyboards label backspace "delete"; Finder uses cmd-backspace.
#[cfg(target_os = "macos")]
const DELETE: &str = "cmd-backspace";
#[cfg(not(target_os = "macos"))]
const DELETE: &str = "delete";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(SELECT_ALL, SelectAll, Some(TABLE_CONTEXT)),
        KeyBinding::new(COPY, CopyName, Some(TABLE_CONTEXT)),
        KeyBinding::new("enter", ShowDetails, Some(TABLE_CONTEXT)),
        KeyBinding::new(DELETE, DeleteSelected, Some(TABLE_CONTEXT)),
    ]);
}

pub type ResourceTable<R> = Entity<TableState<ResourceTableDelegate<R>>>;

pub struct ResourceTableDelegate<R> {
    pub model: TableModel<R>,
    pub spec: ViewSpec,
    /// The context the rows come from; its read-only setting decides
    /// which actions the context menu offers.
    context: String,
    /// The table's focus handle, so context-menu actions dispatch from it.
    focus: Option<FocusHandle>,
    _task: Task<()>,
    _guard: StreamGuard,
    /// The metrics poller, for kinds with usage columns.
    _metrics: Option<(Task<()>, StreamGuard)>,
    /// The pod limits and node watches, for pods.
    _caps: Vec<(Task<()>, StreamGuard)>,
    _events: Subscription,
}

/// The watches that tell a pods table the maximum its usage is shown against.
pub struct CapacityStreams {
    pub limits: (mpsc::Receiver<RowEvent<PodLimitsRow>>, StreamGuard),
    pub nodes: (mpsc::Receiver<RowEvent<NodeRow>>, StreamGuard),
}

/// What feeds a table's usage columns: the metrics poller and the
/// maximums their usage is shown against.
#[derive(Default)]
pub struct UsageStreams {
    pub metrics: Option<(mpsc::Receiver<MetricsEvent>, StreamGuard)>,
    pub caps: Option<CapacityStreams>,
}

/// Build a table of `context`'s objects that applies `rx` (a watch
/// stream) in frame-sized batches, and `usage` to its usage columns.
/// Dropping the entity stops all streams.
pub fn create<R: TableRow>(
    rx: mpsc::Receiver<RowEvent<R>>,
    guard: StreamGuard,
    usage: UsageStreams,
    spec: ViewSpec,
    context: &str,
    window: &mut Window,
    cx: &mut App,
) -> ResourceTable<R> {
    cx.new(|cx: &mut Context<TableState<ResourceTableDelegate<R>>>| {
        let task = bridge::spawn_batched(cx, rx, |table: &mut TableState<_>, batch, cx| {
            let m = &mut table.delegate_mut().model;
            m.store.apply(batch);
            m.prune();
            sync(table, cx);
        });
        let UsageStreams { metrics, caps } = usage;
        let metrics = metrics.filter(|_| spec.usage.is_some()).map(|(rx, guard)| {
            let task = bridge::spawn_batched(cx, rx, |table: &mut TableState<_>, batch, cx| {
                let m = &mut table.delegate_mut().model;
                if let Some(metrics) = m.metrics.as_mut() {
                    for ev in batch {
                        metrics.apply(ev, m.store.rows());
                    }
                }
                sync(table, cx);
            });
            (task, guard)
        });
        let mut capacity = Vec::new();
        if let Some(CapacityStreams {
            limits: (limits, limits_guard),
            nodes: (nodes, nodes_guard),
        }) = caps
        {
            let task = bridge::spawn_batched(cx, limits, |table: &mut TableState<_>, batch, cx| {
                table.delegate_mut().model.caps.apply_limits(batch);
                cx.notify();
            });
            capacity.push((task, limits_guard));
            let task = bridge::spawn_batched(cx, nodes, |table: &mut TableState<_>, batch, cx| {
                table.delegate_mut().model.caps.apply_nodes(batch);
                cx.notify();
            });
            capacity.push((task, nodes_guard));
        }
        let events = cx.subscribe_self(on_table_event::<R>);
        let delegate = ResourceTableDelegate {
            model: TableModel::with_usage(spec.usage),
            spec,
            context: context.to_owned(),
            focus: None,
            _task: task,
            _guard: guard,
            _metrics: metrics,
            _caps: capacity,
            _events: events,
        };
        let mut state = TableState::new(delegate, window, cx)
            .sortable(true)
            .col_resizable(true)
            .col_movable(false)
            .col_selectable(false)
            .row_selectable(true)
            .loop_selection(false)
            .select_on_modifier_click(false);
        state.delegate_mut().focus = Some(state.focus_handle(cx));
        state
    })
}

/// Recompute the order and move the table's cursor to the cursor uid's index.
pub fn sync<R: TableRow>(
    table: &mut TableState<ResourceTableDelegate<R>>,
    cx: &mut Context<TableState<ResourceTableDelegate<R>>>,
) {
    let m = &mut table.delegate_mut().model;
    m.refresh_order();
    match m.cursor_index() {
        Some(ix) if table.selected_row() != Some(ix) => {
            table.set_selected_row(ix, cx);
            // `set_selected_row` always scrolls to the row; a live update must not.
            table
                .vertical_scroll_handle
                .0
                .borrow_mut()
                .deferred_scroll_to_item = None;
        }
        // Cursor gone or filtered out: drop the table's stale index.
        None if table.selected_row().is_some() => table.clear_selection(cx),
        _ => {}
    }
    cx.notify();
}

fn on_table_event<R: TableRow>(
    table: &mut TableState<ResourceTableDelegate<R>>,
    ev: &TableEvent,
    cx: &mut Context<TableState<ResourceTableDelegate<R>>>,
) {
    let m = &mut table.delegate_mut().model;
    match ev {
        // Keyboard navigation or a plain click. Our own `sync` also lands
        // here, with the cursor already on `ix`: leave the selection alone.
        TableEvent::SelectRow(ix) if m.cursor_index() != Some(*ix) => {
            m.select_only(*ix);
            cx.notify();
        }
        // Escape. `sync` also clears the table when the cursor is filtered
        // out, which must not drop the user's selection.
        TableEvent::ClearSelection if m.cursor().is_none() || m.cursor_index().is_some() => {
            m.clear();
            cx.notify();
        }
        _ => {}
    }
}

/// Apply a user selection change, then [`sync`].
pub fn update_selection<R: TableRow>(
    table: &mut TableState<ResourceTableDelegate<R>>,
    cx: &mut Context<TableState<ResourceTableDelegate<R>>>,
    f: impl FnOnce(&mut TableModel<R>),
) {
    f(&mut table.delegate_mut().model);
    sync(table, cx);
}

impl<R: TableRow> TableDelegate for ResourceTableDelegate<R> {
    fn columns_count(&self, _: &App) -> usize {
        self.spec.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.model.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.spec.columns[col_ix].clone()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.model.set_sort(col_ix, sort);
        // The table is mid-update here; re-sync its cursor right after.
        let table = cx.entity();
        cx.defer(move |cx| table.update(cx, sync));
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        div()
            .id(("row", row_ix))
            .when(self.model.is_selected(row_ix), |d| d.bg(t.accent_bg))
            // Runs before the table's own click handler, which selects the
            // row on a plain click only (`select_on_modifier_click(false)`).
            .on_click(cx.listener(move |table, ev: &ClickEvent, _, cx| {
                let m = ev.modifiers();
                let mods = ClickMods {
                    toggle: m.secondary(cx),
                    range: m.shift,
                };
                update_selection(table, cx, |model| model.click(row_ix, mods));
            }))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        self.model.row(row_ix).map_or_else(
            || Empty.into_any_element(),
            |r| {
                let cell = match self.model.usage_text(r, col_ix) {
                    Some(s) if s == "-" => div().text_color(t.text_muted).child(s),
                    Some(s) => div().child(s),
                    None => div().child(r.cell(col_ix, now(), &t)),
                };
                cell.w_full().truncate().into_any_element()
            },
        )
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        if !self.model.is_selected(row_ix) {
            self.model.select_only(row_ix);
            let table = cx.entity();
            cx.defer(move |cx| table.update(cx, sync));
        }
        let n = self.model.selected_count().max(1);
        let plural = if n > 1 {
            format!(" ({n})")
        } else {
            String::new()
        };
        let kind = self.spec.kind.as_str();
        // Read-only contexts get no action that changes the cluster or runs
        // code in it; the handlers refuse them too.
        let writable = !guard::is_read_only(Some(&self.context), cx);
        menu.when_some(self.focus.clone(), PopupMenu::action_context)
            .menu("Show details", Box::new(ShowDetails))
            .when(kind == "Pod" && n == 1, |m| {
                m.menu("Show logs", Box::new(ShowLogs))
            })
            .when(writable && kind == "Pod" && n == 1, |m| {
                m.menu("Open shell", Box::new(OpenShell))
            })
            .when(writable && kind == "Node" && n == 1, |m| {
                let pods = PopupMenu::build(window, cx, |mut menu, _, cx| {
                    for (choice, label, default) in node_shells::choices(cx) {
                        let pod = match choice {
                            NodeShellChoice::Builtin => None,
                            NodeShellChoice::Custom(name) => Some(name),
                        };
                        menu = menu.menu_with_check(
                            label,
                            default,
                            Box::new(OpenNodeShellWith { pod }),
                        );
                    }
                    menu
                });
                m.menu("Open node shell", Box::new(OpenShell))
                    .item(PopupMenuItem::submenu("Open node shell with", pods))
            })
            .when(
                writable && matches!(kind, "Pod" | "Service") && n == 1,
                |m| m.menu("Port forward…", Box::new(PortForward)),
            )
            .when(
                writable && matches!(kind, "Deployment" | "StatefulSet" | "DaemonSet"),
                |m| {
                    m.separator()
                        .when(kind != "DaemonSet", |m| {
                            m.menu(format!("Scale{plural}…"), Box::new(Scale))
                        })
                        .menu(format!("Restart{plural}…"), Box::new(Restart))
                },
            )
            .when(writable && kind == "Node", |m| {
                m.separator()
                    .menu(format!("Cordon{plural}…"), Box::new(Cordon))
                    .menu(format!("Uncordon{plural}…"), Box::new(Uncordon))
                    .menu(format!("Drain{plural}…"), Box::new(Drain))
            })
            .separator()
            .menu(format!("Copy name{plural}"), Box::new(CopyName))
            .menu(
                format!("Copy namespace/name{plural}"),
                Box::new(CopyQualifiedName),
            )
            .separator()
            .menu("Select all", Box::new(SelectAll))
            .when(writable, |m| {
                m.separator()
                    .menu(format!("Delete{plural}…"), Box::new(DeleteSelected))
            })
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let msg = self.model.store.error().map_or_else(
            || "No matching resources".to_owned(),
            |e| format!("Watch failed: {e}"),
        );
        h_flex()
            .size_full()
            .justify_center()
            .text_color(t.text_muted)
            .child(msg)
    }

    fn loading(&self, _: &App) -> bool {
        // Before the first sync an error shows through `render_empty` instead; early pages show as rows.
        !self.model.store.synced()
            && self.model.store.error().is_none()
            && self.model.store.rows().is_empty()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, cx: &App) -> Option<SharedString> {
        self.model
            .row(row_ix)
            .map(|_| self.cell_text(row_ix, col_ix, cx).into())
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        self.model.row(row_ix).map_or_default(|r| {
            self.model
                .usage_text(r, col_ix)
                .unwrap_or_else(|| r.cell_text(col_ix, now()))
        })
    }
}
