use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Editor;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
#[allow(unused_imports)]
use gpui_kit::component::{Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::theme::ICON_BUTTON;

use super::dock_layout::Pane;
use super::{island::island, theme::tokens};
use crate::app::{AppShell, DockTab, FullObject};
use crate::backend::store::demo;
use crate::settings::AppSettings;
use crate::ui::guard;

/// Room the YAML tab and the dock's buttons take from a tab bar.
const FIXED_WIDTH: Pixels = px(180.);
/// Widest and narrowest an object tab gets while sharing the bar.
const OBJECT_TAB_MAX: Pixels = px(320.);
const OBJECT_TAB_MIN: Pixels = px(130.);
/// Rough width of a tab label character, and of a tab's padding and close
/// button, to tell whether a label fits.
const CHAR_WIDTH: Pixels = px(7.5);
const TAB_CHROME: Pixels = px(44.);

/// The dock: one pane, or two side by side once a tab is moved right.
pub fn render(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let all = shell.dock_tabs(cx);
    if !shell.dock.is_split() {
        return pane(shell, Pane::Left, &all, cx);
    }
    let t = tokens(cx);
    let left = pane(shell, Pane::Left, &all, cx);
    let right = pane(shell, Pane::Right, &all, cx);
    if !shell.dock_open {
        return h_flex()
            .w_full()
            .gap(t.gap)
            .child(left.flex_1().min_w_0())
            .child(right.flex_1().min_w_0());
    }
    let mut right_panel = resizable_panel().size_range(px(200.)..Pixels::MAX);
    if let Some(w) = AppSettings::get(cx).layout.dock_right_width {
        right_panel = right_panel.size(px(w));
    }
    div().size_full().child(
        h_resizable("dock-panes")
            .with_state(&shell.dock_panes)
            .on_resize(|state, _, cx| {
                if let Some(&w) = state.read(cx).sizes().get(1) {
                    AppSettings::update(cx, |s| s.layout.dock_right_width = Some(w.into()));
                }
            })
            .child(
                resizable_panel()
                    .size_range(px(200.)..Pixels::MAX)
                    .child(div().size_full().pr(t.gap / 2.).child(left.size_full())),
            )
            .child(right_panel.child(div().size_full().pl(t.gap / 2.).child(right.size_full()))),
    )
}

/// One dock pane: its tab bar and, while the dock is open, the shown tab.
/// The new-terminal button and the open/close toggle sit in the right-most
/// pane.
fn pane(shell: &AppShell, pane: Pane, all: &[DockTab], cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let tabs = shell.dock.tabs(all, pane);
    let active = shell.dock.active(pane);
    let selected = tabs.iter().position(|d| *d == active).unwrap_or(0);
    let split = shell.dock.is_split();
    let with_toggle = !split || pane == Pane::Right;
    let entity = cx.entity().downgrade();

    let yaml_loaded =
        shell.selected_row.is_some() && matches!(shell.full_object, FullObject::Loaded(_));
    let ix = match pane {
        Pane::Left => 0,
        Pane::Right => 1,
    };
    let max_width = object_tab_width(shell, &tabs, ix);
    let tab_items: Vec<Tab> = tabs
        .iter()
        .map(|tab| dock_tab(shell, *tab, split, max_width, cx))
        .collect();
    let bar = h_flex()
        .relative()
        .border_b_1()
        .border_color(t.separator)
        .pr_2()
        // Measures the bar, so object tabs can share its width.
        .child(width_probe(shell.dock_bar_width[ix].clone()))
        .child(
            TabBar::new(("dock-tabs", ix))
                .underline()
                .small()
                .flex_1()
                .min_w_0()
                .max_width(max_width)
                .selected_index(selected)
                .children(tab_items)
                .on_click(move |i, window, cx| {
                    let Some(tab) = tabs.get(*i).copied() else {
                        return;
                    };
                    entity
                        .update(cx, |this, cx| this.show_dock_tab(tab, window, cx))
                        .ok();
                }),
        )
        .when(active == DockTab::Yaml && yaml_loaded, |d| {
            d.child(yaml_actions(shell, cx))
        })
        .when(with_toggle, |d| d.child(new_resource_button(shell, cx)))
        .when(with_toggle, |d| d.child(terminal_button(shell, cx)))
        .when(with_toggle, |d| {
            d.child(
                Button::new("toggle-dock")
                    .small()
                    .ghost()
                    .label(if shell.dock_open { "▾" } else { "▴" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dock_open = !this.dock_open;
                        this.persist_layout(cx);
                        cx.notify();
                    })),
            )
        });

    let root = island(cx)
        // Clicking anywhere in a pane makes it the one new tabs open in.
        .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
            if this.dock.focused() != pane {
                this.dock.focus(pane);
                cx.notify();
            }
        }))
        .child(bar);
    if !shell.dock_open {
        return root;
    }
    let body = |el: AnyView| div().flex_1().min_h_0().child(el);
    let content = match active {
        DockTab::Yaml => Some(yaml(shell, yaml_loaded, cx)),
        DockTab::YamlEdit(id) => shell
            .yaml_edits
            .iter()
            .find(|e| e.id == id)
            .map(|e| body(e.view.clone().into())),
        DockTab::Logs(id) => shell
            .logs
            .iter()
            .find(|l| l.id == id)
            .map(|l| body(l.view.clone().into())),
        DockTab::Shell(id) => shell
            .shells
            .iter()
            .find(|s| s.id == id)
            .map(|s| body(s.view.clone().into())),
    };
    // `None`: the shown tab was closed meanwhile.
    root.child(content.unwrap_or_else(|| div().flex_1()))
}

/// The tab for `tab`, with its context menu.
fn dock_tab(
    shell: &AppShell,
    tab: DockTab,
    split: bool,
    max_width: Pixels,
    cx: &Context<AppShell>,
) -> Tab {
    let menu = tab_menu(tab, shell.dock.pane_of(tab), split, cx);
    let close = move |tooltip: &'static str| {
        (
            tooltip,
            cx.listener(move |this: &mut AppShell, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.close_dock_tab(tab, window, cx);
            }),
        )
    };
    match tab {
        DockTab::Yaml => Tab::new()
            .aria_label("YAML")
            .child(div().id(tab_id(tab)).context_menu(menu).child("YAML")),
        DockTab::YamlEdit(id) => {
            let Some(e) = shell.yaml_edits.iter().find(|e| e.id == id) else {
                return Tab::new();
            };
            let v = e.view.read(cx);
            let label = v.target().map_or_else(
                || TabLabel {
                    long: "New",
                    short: "N",
                    kind: None,
                    ns: "",
                    name: v.create_kind().unwrap_or("resource"),
                },
                |t| TabLabel {
                    long: "YAML",
                    short: "Y",
                    kind: Some(&t.kind),
                    ns: &t.namespace,
                    name: &t.name,
                },
            );
            object_tab(tab, &label, max_width, close("Close the editor"), menu)
        }
        DockTab::Logs(id) => {
            let (ns, pod) = shell
                .logs
                .iter()
                .find(|l| l.id == id)
                .and_then(|l| {
                    l.view
                        .read(cx)
                        .target()
                        .map(|t| (t.namespace.clone(), t.pod.clone()))
                })
                .unwrap_or_default();
            object_tab(
                tab,
                &TabLabel {
                    long: "Logs",
                    short: "L",
                    kind: None,
                    ns: &ns,
                    name: &pod,
                },
                max_width,
                close("Close and stop streaming"),
                menu,
            )
        }
        DockTab::Shell(id) => {
            let Some(s) = shell.shells.iter().find(|s| s.id == id) else {
                return Tab::new();
            };
            let (long, short, ns, name) = s.view.read(cx).label();
            object_tab(
                tab,
                &TabLabel {
                    long,
                    short,
                    kind: None,
                    ns,
                    name,
                },
                max_width,
                close("Close the shell"),
                menu,
            )
        }
    }
}

/// A stable element id per tab.
fn tab_id(tab: DockTab) -> ElementId {
    let (key, id) = match tab {
        DockTab::Yaml => ("dock-tab-yaml", 0),
        DockTab::YamlEdit(id) => ("dock-tab-edit", id),
        DockTab::Logs(id) => ("dock-tab-logs", id),
        DockTab::Shell(id) => ("dock-tab-shell", id),
    };
    (key, usize::try_from(id).unwrap_or(usize::MAX)).into()
}

/// A tab's right-click menu: move it to the other pane, close it.
fn tab_menu(
    tab: DockTab,
    pane: Pane,
    split: bool,
    cx: &Context<AppShell>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let entity = cx.entity().downgrade();
    let move_label = match (pane, split) {
        (Pane::Left, false) => "Split and move right",
        (Pane::Left, true) => "Move to right pane",
        (Pane::Right, _) => "Move to left pane",
    };
    move |menu, _, _| {
        let (on_move, on_close) = (entity.clone(), entity.clone());
        menu.item(
            PopupMenuItem::new(move_label).on_click(move |_, window, cx| {
                on_move
                    .update(cx, |this, cx| this.move_dock_tab(tab, window, cx))
                    .ok();
            }),
        )
        .when(tab != DockTab::Yaml, |m| {
            m.item(PopupMenuItem::new("Close").on_click(move |_, window, cx| {
                on_close
                    .update(cx, |this, cx| this.close_dock_tab(tab, window, cx))
                    .ok();
            }))
        })
    }
}

/// Fills its parent and stores its width in `cell`, redrawing when it
/// changes.
fn width_probe(cell: std::rc::Rc<std::cell::Cell<Pixels>>) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            if cell.get() != bounds.size.width {
                cell.set(bounds.size.width);
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .size_full()
}

/// Widest a tab of a pane holding `tabs` may be: the object tabs share
/// what the YAML tab and the buttons leave of bar `ix`.
fn object_tab_width(shell: &AppShell, tabs: &[DockTab], ix: usize) -> Pixels {
    let bar = shell.dock_bar_width[ix].get();
    let n = tabs.iter().filter(|t| **t != DockTab::Yaml).count();
    if n == 0 || bar <= px(0.) {
        return OBJECT_TAB_MAX;
    }
    #[allow(clippy::cast_precision_loss)]
    let share = (bar - FIXED_WIDTH) / n as f32;
    share.clamp(OBJECT_TAB_MIN, OBJECT_TAB_MAX)
}

/// What an object tab says.
struct TabLabel<'a> {
    /// Prefix, and the prefix when short of room.
    long: &'a str,
    short: &'a str,
    kind: Option<&'a str>,
    /// Empty for cluster-scoped objects.
    ns: &'a str,
    name: &'a str,
}

/// `{long}: [{kind} ]{namespace}/{name}` (just the name for cluster-scoped
/// objects) and a close button. When the label does not fit `max_width` the
/// prefix becomes `{short}:`, and the namespace gives way first
/// (ellipsized), then the kind, then the name.
fn object_tab(
    tab: DockTab,
    label: &TabLabel,
    max_width: Pixels,
    (close_tooltip, on_close): (
        &'static str,
        impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ),
    menu: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> Tab {
    let TabLabel {
        long,
        short,
        kind,
        ns,
        name,
    } = *label;
    let path = if ns.is_empty() {
        name.to_owned()
    } else {
        format!("{ns}/{name}")
    };
    let full = kind.map_or_else(
        || format!("{long}: {path}"),
        |kind| format!("{long}: {kind} {path}"),
    );
    #[allow(clippy::cast_precision_loss)]
    let fits = CHAR_WIDTH * full.chars().count() as f32 + TAB_CHROME <= max_width;
    let shrinking = |text: String, shrink: f32, min: Pixels| {
        div()
            .min_w(min)
            .flex_shrink(shrink)
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .child(text)
    };
    Tab::new()
        .aria_label(full)
        .child(
            h_flex()
                .id(tab_id(tab))
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .child(format!("{}: ", if fits { long } else { short })),
                )
                .when_some(kind, |r, kind| {
                    r.child(shrinking(kind.to_owned(), 100., px(14.)).mr(px(4.)))
                })
                .when(!ns.is_empty(), |r| {
                    r.child(shrinking(ns.to_owned(), 1000., px(14.)))
                        .child(shrinking(format!("/{name}"), 1., px(0.)))
                })
                .when(ns.is_empty(), |r| {
                    r.child(shrinking(name.to_owned(), 1., px(0.)))
                })
                .context_menu(menu),
        )
        .suffix(
            Button::new(match tab_id(tab) {
                ElementId::NamedInteger(key, id) => {
                    ElementId::NamedInteger(format!("close-{key}").into(), id)
                }
                other => other,
            })
            .xsmall()
            .ghost()
            .label("✕")
            .tooltip(close_tooltip)
            .on_click(on_close),
        )
}

/// Opens a local terminal whose `kubectl` uses the active context.
fn terminal_button(shell: &AppShell, cx: &Context<AppShell>) -> Button {
    let tooltip: SharedString = shell.active_context.as_ref().map_or_else(
        || "Open a terminal (no context selected)".into(),
        |ctx| format!("Open a terminal with kubectl on {ctx}").into(),
    );
    Button::new("open-terminal")
        .with_size(ICON_BUTTON)
        .ghost()
        .icon(Icon::new(IconName::SquareTerminal))
        .tooltip(tooltip)
        .disabled(shell.active_context.is_none())
        .on_click(cx.listener(|this, _, window, cx| this.open_terminal(window, cx)))
}

/// Opens an editor tab that creates an object of any kind from YAML.
fn new_resource_button(shell: &AppShell, cx: &Context<AppShell>) -> Button {
    let blocked = shell
        .active_context
        .as_deref()
        .and_then(|ctx| guard::mutation_blocked(ctx, cx));
    let tooltip: SharedString = match (&shell.active_context, blocked) {
        (None, _) => "Create a resource from YAML (no context selected)".into(),
        (Some(_), Some(why)) => format!("Create a resource from YAML: {why}").into(),
        (Some(ctx), None) => format!("Create a resource from YAML on {ctx}").into(),
    };
    Button::new("new-resource")
        .with_size(ICON_BUTTON)
        .ghost()
        .icon(Icon::new(IconName::FilePlus))
        .tooltip(tooltip)
        .disabled(shell.active_context.is_none() || blocked.is_some())
        .on_click(cx.listener(|this, _, window, cx| this.yaml_new(None, window, cx)))
}

/// The YAML tab's own control: the managedFields switch, once the object
/// is loaded. Actions on the object sit in the details drawer.
fn yaml_actions(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    h_flex().gap_1().items_center().child(
        Switch::new("managed-fields")
            .small()
            .label("managedFields")
            .checked(shell.yaml.show_managed_fields)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_managed_fields(window, cx);
            })),
    )
}

/// The YAML tab: the drawer object's YAML, read-only and foldable.
fn yaml(shell: &AppShell, loaded: bool, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    if loaded {
        return v_flex().flex_1().min_h_0().child(
            Editor::new(&shell.yaml.editor)
                .readonly(true)
                .bordered(false)
                .h_full()
                .aria_label("Resource YAML"),
        );
    }
    let (msg, color) = match (&shell.selected_row, &shell.full_object) {
        (None, _) => ("Select a resource to see its YAML.".into(), t.text_muted),
        (_, FullObject::Error(e)) => (e.clone(), t.danger),
        _ if demo::demo_pods().is_some() => ("Not available in demo mode.".into(), t.text_muted),
        _ => ("Loading…".to_owned(), t.text_muted),
    };
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .text_color(color)
        .child(msg)
}
