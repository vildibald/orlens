use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::select::Select;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::theme::ICON_BUTTON;

use super::{island::island, theme::tokens};
use crate::app::{ApiResources, AppShell, Contexts};
use crate::backend::discovery::{ApiResourceInfo, group_label};
use crate::backend::filters::{self, CompiledFilter};
use crate::backend::gateway;
use crate::backend::sections::{self, CompiledSection};
use crate::settings::{AppSettings, ResourceMatcher, SidebarTab};
use crate::ui::filters_editor::{self, FilterHits};
use crate::ui::resource_table::builtin_nav;
use crate::ui::sections_editor::{Scope, Start};
use crate::ui::{guard, port_forwards};

/// (group, children). Empty children = leaf item.
const NAV: &[(&str, &[&str])] = &[
    ("Cluster", &[]),
    ("Nodes", &[]),
    (
        "Workloads",
        &[
            "Overview",
            "Pods",
            "Deployments",
            "DaemonSets",
            "StatefulSets",
            "ReplicaSets",
            "Jobs",
            "CronJobs",
        ],
    ),
    (
        "Config",
        &["ConfigMaps", "Secrets", "Resource Quotas", "HPA"],
    ),
    (
        "Network",
        &[
            "Services",
            "Endpoint Slices",
            "Ingresses",
            "Network Policies",
        ],
    ),
    (
        "Storage",
        &[
            "Persistent Volume Claims",
            "Persistent Volumes",
            "Storage Classes",
        ],
    ),
    ("Namespaces", &[]),
    ("Events", &[]),
];

/// The nav id of the CRD list, under Custom Resources.
const CRD_DEFINITIONS: &str = "Definitions";

/// Every static nav item as (id, title), in sidebar order: the built-in
/// views, port forwards, then the CRD list.
pub fn nav_items() -> Vec<(&'static str, &'static str)> {
    NAV.iter()
        .flat_map(|&(group, children)| {
            if children.is_empty() {
                vec![group]
            } else {
                children.to_vec()
            }
        })
        .map(|id| (id, id))
        .chain([
            (port_forwards::NAV_ID, port_forwards::NAV_ID),
            (CRD_DEFINITIONS, "Custom Resource Definitions"),
        ])
        .collect()
}

/// Every static nav id (group leaves and children).
#[cfg(test)]
pub fn nav_ids() -> Vec<&'static str> {
    NAV.iter()
        .flat_map(|&(group, children)| {
            if children.is_empty() {
                vec![group]
            } else {
                children.to_vec()
            }
        })
        .chain([CRD_DEFINITIONS])
        .collect()
}

fn item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    depth: u8,
    selected: bool,
    chevron: Option<bool>,
    cx: &Context<AppShell>,
) -> Stateful<Div> {
    let t = tokens(cx);
    h_flex()
        .id(id)
        .h(px(26.))
        .px_2()
        .mx_1()
        .gap_1()
        .rounded(px(6.))
        .cursor_pointer()
        .when(depth > 0, |d| {
            d.pl(px(18.0f32.mul_add(f32::from(depth), 8.)))
        })
        .when(selected, |d| d.bg(t.accent_bg))
        .when(!selected, |d| d.hover(|d| d.bg(t.island_bg_hover)))
        .when_some(chevron, |d, open| {
            d.child(div().w(px(12.)).text_color(t.text_muted).child(if open {
                "▾"
            } else {
                "▸"
            }))
        })
        .when(chevron.is_none() && depth == 0, |d| {
            d.child(div().w(px(12.)))
        })
        .child(div().truncate().child(label.into()))
}

fn leaf(
    id: SharedString,
    label: SharedString,
    title: SharedString,
    depth: u8,
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> Stateful<Div> {
    keyed_leaf(id.clone().into(), id, label, title, depth, shell, cx)
}

/// A leaf whose element id differs from its nav id, for a view listed a
/// second time (in a custom section).
fn keyed_leaf(
    key: ElementId,
    id: SharedString,
    label: SharedString,
    title: SharedString,
    depth: u8,
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> Stateful<Div> {
    let selected = shell.nav_selected == id;
    item(key, label, depth, selected, None, cx).on_click(cx.listener(move |this, _, window, cx| {
        this.select_nav(id.clone(), title.clone(), window, cx);
    }))
}

/// Collapsible header of a group (open unless collapsed), keyed by `key`
/// for its element id and collapsed state. Its context menu edits the
/// custom sections; `custom` names the custom section it heads.
fn group_header(
    key: SharedString,
    label: SharedString,
    custom: Option<String>,
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> (AnyElement, bool) {
    let open = !shell.nav_collapsed.contains(&key);
    let weak = cx.entity().downgrade();
    let row = item(key.clone(), label, 0, false, Some(open), cx)
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(pos) = this.nav_collapsed.iter().position(|g| *g == key) {
                this.nav_collapsed.remove(pos);
            } else {
                this.nav_collapsed.push(key.clone());
            }
            this.persist_layout(cx);
            cx.notify();
        }))
        .context_menu(move |menu, _, _| {
            let menu = edit_sections_item(menu, &weak, Start::All);
            match &custom {
                Some(name) => {
                    let (weak, name) = (weak.clone(), name.clone());
                    menu.item(PopupMenuItem::new("Remove Section").on_click(
                        move |_, window, cx| {
                            weak.update(cx, |this, cx| this.remove_section(&name, window, cx))
                                .ok();
                        },
                    ))
                }
                None => menu,
            }
        });
    (row.into_any_element(), open)
}

/// "Edit Sidebar Sections…", opening the editor at `start`.
fn edit_sections_item(menu: PopupMenu, shell: &WeakEntity<AppShell>, start: Start) -> PopupMenu {
    let weak = shell.clone();
    menu.item(
        PopupMenuItem::new("Edit Sidebar Sections…").on_click(move |_, window, cx| {
            let start = start.clone();
            weak.update(cx, |this, cx| {
                this.open_sections_editor(start, window, cx);
            })
            .ok();
        }),
    )
}

/// "Add to Section ▸": the custom sections, then a new one, each adding an
/// exact matcher for the resource.
fn add_to_section_menu(
    menu: PopupMenu,
    shell: &WeakEntity<AppShell>,
    matcher: &ResourceMatcher,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (weak, matcher) = (shell.clone(), matcher.clone());
    menu.submenu("Add to Section", window, cx, move |menu, _, cx| {
        let mut menu = menu;
        let settings = AppSettings::get(cx).clone();
        let active = weak
            .upgrade()
            .and_then(|s| s.read(cx).active_context.clone());
        let own = active
            .as_deref()
            .and_then(|c| settings.context_sections.get(c))
            .map_or(&[][..], Vec::as_slice);
        let entries = settings
            .sections
            .iter()
            .enumerate()
            .map(|(i, s)| (Scope::Global, i, s))
            .chain(own.iter().enumerate().map(|(i, s)| (Scope::Cluster, i, s)));
        for (scope, i, s) in entries {
            if s.name.trim().is_empty() {
                continue;
            }
            let label = match scope {
                Scope::Global => s.name.clone(),
                Scope::Cluster => format!("{} (this cluster)", s.name),
            };
            let (weak, matcher) = (weak.clone(), matcher.clone());
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let matcher = matcher.clone();
                weak.update(cx, |this, cx| {
                    this.add_to_section(scope, i, matcher, window, cx);
                })
                .ok();
            }));
        }
        let (weak, matcher) = (weak.clone(), matcher.clone());
        menu.separator().item(
            PopupMenuItem::new("New Section…").on_click(move |_, window, cx| {
                let start = Start::New(matcher.clone());
                weak.update(cx, |this, cx| {
                    this.open_sections_editor(start, window, cx);
                })
                .ok();
            }),
        )
    })
}

/// "New Filter for This Kind…": the filters editor with a new filter
/// looking in the kind `matcher` picks.
fn new_filter_item(
    menu: PopupMenu,
    shell: &WeakEntity<AppShell>,
    matcher: &ResourceMatcher,
) -> PopupMenu {
    let (weak, matcher) = (shell.clone(), matcher.clone());
    menu.item(
        PopupMenuItem::new("New Filter for This Kind…").on_click(move |_, window, cx| {
            let start = filters_editor::Start::New(matcher.clone());
            weak.update(cx, |this, cx| this.open_filters_editor(start, window, cx))
                .ok();
        }),
    )
}

/// The context menu of a resource's leaf: add it to a section, or filter it.
fn resource_menu(
    menu: PopupMenu,
    shell: &WeakEntity<AppShell>,
    matcher: &ResourceMatcher,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let menu = add_to_section_menu(menu, shell, matcher, window, cx);
    new_filter_item(menu, shell, matcher)
}

fn muted(label: impl Into<SharedString>, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    div()
        .h(px(26.))
        .pl(px(26.))
        .pr_2()
        .mx_1()
        .flex()
        .items_center()
        .text_color(t.text_muted)
        .child(div().truncate().child(label.into()))
}

/// Discovered resources, one collapsible (closed by default) sub-group per API group.
fn api_groups<'a>(
    section: &'static str,
    resources: impl Iterator<Item = &'a ApiResourceInfo>,
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    let mut current: Option<&str> = None;
    let mut open = false;
    for r in resources {
        if current != Some(r.group.as_str()) {
            current = Some(r.group.as_str());
            let key: SharedString = format!("{section}/{}", r.group).into();
            open = shell.nav_expanded.contains(&key);
            rows.push(
                item(
                    key.clone(),
                    group_label(&r.group).to_owned(),
                    1,
                    false,
                    Some(open),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(pos) = this.nav_expanded.iter().position(|g| *g == key) {
                        this.nav_expanded.remove(pos);
                    } else {
                        this.nav_expanded.push(key.clone());
                    }
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        if open {
            let (weak, matcher) = (cx.entity().downgrade(), sections::exact_matcher(r));
            rows.push(
                leaf(
                    r.nav_id().into(),
                    r.kind.clone().into(),
                    api_title(r).into(),
                    2,
                    shell,
                    cx,
                )
                .context_menu(move |menu, window, cx| {
                    resource_menu(menu, &weak, &matcher, window, cx)
                })
                .into_any_element(),
            );
        }
    }
    rows
}

/// Tab title of a discovered resource without a built-in view.
pub fn api_title(r: &ApiResourceInfo) -> String {
    if r.group.is_empty() {
        r.kind.clone()
    } else {
        format!("{} ({})", r.kind, r.group)
    }
}

/// Whether `r` belongs in the CRD section (`want_crd`) or the API resources
/// one. Resources with a built-in view, Gateway API ones and those a custom
/// section lists are left out: they have their own entries.
fn listed(r: &ApiResourceInfo, want_crd: bool, custom: &[CompiledSection]) -> bool {
    r.is_crd == want_crd
        && builtin_nav(&r.group, &r.plural).is_none()
        && !gateway::is_gateway(&r.group)
        && sections::section_of(r, custom).is_none()
}

/// The built-in group a custom section named `name` adds to, if any:
/// one with children, named the same ignoring case.
fn builtin_group(name: &str) -> Option<&'static str> {
    NAV.iter()
        .find(|(g, children)| !children.is_empty() && g.eq_ignore_ascii_case(name))
        .map(|(g, _)| *g)
}

/// A custom section's entry: (nav id, label, tab title).
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    id: String,
    label: String,
    title: String,
}

/// The entries of a custom section's resources. A resource with a built-in
/// view opens that view; a Gateway API kind keeps its Network title. A kind
/// listed twice gets its group added.
fn section_entries(items: &[&ApiResourceInfo]) -> Vec<Entry> {
    let mut out: Vec<Entry> = items
        .iter()
        .map(|r| {
            if let Some(nav) = builtin_nav(&r.group, &r.plural) {
                return Entry {
                    id: nav.to_owned(),
                    label: nav.to_owned(),
                    title: nav.to_owned(),
                };
            }
            if gateway::is_gateway(&r.group) {
                let title = gateway::title(&r.kind);
                Entry {
                    id: r.nav_id(),
                    label: title.clone(),
                    title,
                }
            } else {
                Entry {
                    id: r.nav_id(),
                    label: r.kind.clone(),
                    title: api_title(r),
                }
            }
        })
        .collect();
    let labels: Vec<String> = out.iter().map(|e| e.label.clone()).collect();
    for (e, r) in out.iter_mut().zip(items) {
        if labels.iter().filter(|l| **l == e.label).count() > 1 {
            e.label = format!("{} ({})", e.label, group_label(&r.group));
        }
    }
    out
}

/// Leaves of custom section `index`, `name` (whose resources are `items`), minus
/// the nav ids in `skip`: those the group already lists.
fn section_leaves(
    index: usize,
    name: &str,
    items: &[&ApiResourceInfo],
    skip: &[String],
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> Vec<AnyElement> {
    section_entries(items)
        .into_iter()
        .filter(|e| !skip.contains(&e.id))
        .map(|e| {
            let key = ElementId::Name(format!("section-{index}:{}", e.id).into());
            let weak = cx.entity().downgrade();
            keyed_leaf(
                key,
                e.id.into(),
                e.label.into(),
                e.title.into(),
                1,
                shell,
                cx,
            )
            .context_menu({
                let start = Start::Section(name.to_owned());
                move |menu, _, _| edit_sections_item(menu, &weak, start.clone())
            })
            .into_any_element()
        })
        .collect()
}

/// Gateway API resources the cluster serves, listed under Network.
fn gateway_leaves(shell: &AppShell, cx: &Context<AppShell>) -> Vec<AnyElement> {
    let ApiResources::Loaded(list) = &shell.api_resources else {
        return Vec::new();
    };
    gateway::network_items(list)
        .into_iter()
        .map(|(r, title)| {
            let title: SharedString = title.into();
            leaf(r.nav_id().into(), title.clone(), title, 1, shell, cx).into_any_element()
        })
        .collect()
}

/// Rows below a dynamic section header: loading/error state or the groups.
fn discovered(
    section: &'static str,
    want_crd: bool,
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> Vec<AnyElement> {
    match &shell.api_resources {
        ApiResources::Idle => vec![muted("No context selected", cx).into_any_element()],
        ApiResources::Loading => vec![muted("Discovering…", cx).into_any_element()],
        ApiResources::Error(e) => {
            vec![muted(format!("Discovery failed: {e}"), cx).into_any_element()]
        }
        ApiResources::Loaded(list) => {
            let rows = api_groups(
                section,
                list.iter()
                    .filter(|r| listed(r, want_crd, &shell.custom_sections)),
                shell,
                cx,
            );
            if rows.is_empty() && !want_crd {
                vec![muted("None", cx).into_any_element()]
            } else {
                rows
            }
        }
    }
}

/// Custom sections not named like a built-in group, each under its own
/// header; `placed` holds each section's resources. Empty ones are hidden.
fn own_sections(
    placed: &[Vec<&ApiResourceInfo>],
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    for (i, (section, items)) in shell.custom_sections.iter().zip(placed).enumerate() {
        if items.is_empty() || builtin_group(&section.name).is_some() {
            continue;
        }
        let (header, open) = group_header(
            format!("section:{}", section.name).into(),
            section.name.clone().into(),
            Some(section.name.clone()),
            shell,
            cx,
        );
        rows.push(header);
        if open {
            rows.extend(section_leaves(i, &section.name, items, &[], shell, cx));
        }
    }
    rows
}

pub fn render(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let list = v_flex()
        .id("nav")
        .flex_1()
        .overflow_y_scroll()
        .py_1()
        .gap(px(1.));
    let list = match shell.sidebar_tab {
        SidebarTab::Resources => resources(list, shell, cx),
        SidebarTab::Filters => list.children(filter_rows(shell, cx)),
    };
    island(cx)
        .child(context_header(shell, cx))
        .child(tabs(shell, cx))
        .child(list)
}

/// The tab bar: Resources and Custom Filters.
fn tabs(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let tab = |id: &'static str, label: SharedString, which: SidebarTab| {
        let selected = shell.sidebar_tab == which;
        h_flex()
            .id(id)
            .flex_1()
            .min_w_0()
            .h(px(24.))
            .justify_center()
            .gap_1()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |d| {
                d.bg(t.accent_bg).font_weight(FontWeight::MEDIUM)
            })
            .when(!selected, |d| {
                d.text_color(t.text_muted)
                    .hover(|d| d.bg(t.island_bg_hover))
            })
            .child(
                Icon::new(match which {
                    SidebarTab::Resources => IconName::Boxes,
                    SidebarTab::Filters => IconName::Funnel,
                })
                .xsmall(),
            )
            .child(div().truncate().child(label))
            .on_click(cx.listener(move |this, _, _, cx| this.set_sidebar_tab(which, cx)))
    };
    let filters = match shell.custom_filters.len() {
        0 => "Custom Filters".to_owned(),
        n => format!("Custom Filters ({n})"),
    };
    h_flex()
        .flex_shrink_0()
        .p_1()
        .gap_1()
        .border_b_1()
        .border_color(t.separator)
        .child(tab(
            "tab-resources",
            "Resources".into(),
            SidebarTab::Resources,
        ))
        .child(tab("tab-filters", filters.into(), SidebarTab::Filters))
}

/// The Resources tab: built-in views, custom sections, port forwards and
/// discovered resources.
fn resources(mut list: Stateful<Div>, shell: &AppShell, cx: &Context<AppShell>) -> Stateful<Div> {
    list = list.child(tab_button(
        "add-section",
        IconName::Plus,
        "Add Custom Section…",
        |this, window, cx| {
            let start = Start::New(ResourceMatcher::default());
            this.open_sections_editor(start, window, cx);
        },
        cx,
    ));
    // Resources of each custom section; none until discovery is done.
    let placed = match &shell.api_resources {
        ApiResources::Loaded(resources) => sections::assign(resources, &shell.custom_sections),
        _ => Vec::new(),
    };
    let custom = shell.custom_sections.iter().zip(&placed).enumerate();
    for &(group, children) in NAV {
        if children.is_empty() {
            list = list.child(leaf(group.into(), group.into(), group.into(), 0, shell, cx));
            continue;
        }
        let (header, open) = group_header(group.into(), group.into(), None, shell, cx);
        list = list.child(header);
        if open {
            for &child in children {
                let row = leaf(child.into(), child.into(), child.into(), 1, shell, cx);
                list = list.child(match builtin_matcher(child, shell) {
                    Some(matcher) => {
                        let weak = cx.entity().downgrade();
                        row.context_menu(move |menu, window, cx| {
                            resource_menu(menu, &weak, &matcher, window, cx)
                        })
                        .into_any_element()
                    }
                    None => row.into_any_element(),
                });
            }
            // Entries the group already lists aren't repeated.
            let mut skip: Vec<String> = children.iter().map(|c| (*c).to_owned()).collect();
            if group == "Network" {
                list = list.children(gateway_leaves(shell, cx));
                if let ApiResources::Loaded(l) = &shell.api_resources {
                    skip.extend(
                        l.iter()
                            .filter(|r| gateway::is_gateway(&r.group))
                            .map(ApiResourceInfo::nav_id),
                    );
                }
            }
            for (i, (section, items)) in custom.clone() {
                if builtin_group(&section.name) == Some(group) {
                    list = list.children(section_leaves(i, &section.name, items, &skip, shell, cx));
                }
            }
        }
    }

    list = list.children(own_sections(&placed, shell, cx));

    let forwards = match shell.port_forwards.len() {
        0 => port_forwards::NAV_ID.to_owned(),
        n => format!("{} ({n})", port_forwards::NAV_ID),
    };
    list = list.child(leaf(
        port_forwards::NAV_ID.into(),
        forwards.into(),
        port_forwards::NAV_ID.into(),
        0,
        shell,
        cx,
    ));

    let (header, open) = group_header(
        "Custom Resources".into(),
        "Custom Resources".into(),
        None,
        shell,
        cx,
    );
    list = list.child(header);
    if open {
        list = list
            .child(leaf(
                CRD_DEFINITIONS.into(),
                CRD_DEFINITIONS.into(),
                "Custom Resource Definitions".into(),
                1,
                shell,
                cx,
            ))
            .children(discovered("crd", true, shell, cx));
    }

    let (header, open) = group_header(
        "API Resources".into(),
        "API Resources".into(),
        None,
        shell,
        cx,
    );
    list = list.child(header);
    if open {
        list = list.children(discovered("api", false, shell, cx));
    }
    list
}

/// The exact matcher of the kind built-in view `nav` lists, once
/// discovery has found it.
fn builtin_matcher(nav: &str, shell: &AppShell) -> Option<ResourceMatcher> {
    let ApiResources::Loaded(list) = &shell.api_resources else {
        return None;
    };
    list.iter()
        .find(|r| builtin_nav(&r.group, &r.plural) == Some(nav))
        .map(sections::exact_matcher)
}

/// The Custom Filters tab: each filter, with a leaf per kind that holds
/// objects it passes.
fn filter_rows(shell: &AppShell, cx: &Context<AppShell>) -> Vec<AnyElement> {
    let mut rows = vec![
        tab_button(
            "add-filter",
            IconName::Plus,
            "Add Filter…",
            |this, window, cx| {
                let start = filters_editor::Start::New(ResourceMatcher::default());
                this.open_filters_editor(start, window, cx);
            },
            cx,
        )
        .into_any_element(),
    ];
    if shell.custom_filters.is_empty() {
        let t = tokens(cx);
        rows.push(
            div()
                .px_3()
                .py_2()
                .text_color(t.text_muted)
                .child(
                    "No custom filters yet. A filter lists the objects that match label \
                     and field selectors, across the kinds you pick or all of them.",
                )
                .into_any_element(),
        );
        return rows;
    }
    for (i, f) in shell.custom_filters.iter().enumerate() {
        let (header, open) = filter_header(f, shell, cx);
        rows.push(header);
        if open {
            rows.extend(filter_leaves(i, f, shell, cx));
        }
    }
    rows.push(
        tab_button(
            "edit-filters",
            IconName::Settings,
            "Edit Filters…",
            |this, window, cx| {
                this.open_filters_editor(filters_editor::Start::All, window, cx);
            },
            cx,
        )
        .into_any_element(),
    );
    rows
}

/// A small ghost button in a sidebar tab, e.g. "+ Add Filter…".
fn tab_button(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    on_click: fn(&mut AppShell, &mut Window, &mut Context<AppShell>),
    cx: &Context<AppShell>,
) -> Div {
    h_flex().px_2().py(px(2.)).child(
        Button::new(id)
            .small()
            .ghost()
            .icon(icon)
            .label(label)
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx))),
    )
}

/// A filter's collapsible header; its tooltip says what the filter keeps.
fn filter_header(
    f: &CompiledFilter,
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> (AnyElement, bool) {
    let t = tokens(cx);
    let key: SharedString = format!("filter:{}", f.name).into();
    let open = !shell.nav_collapsed.contains(&key);
    let weak = cx.entity().downgrade();
    let name = f.name.clone();
    let mut tip = f.filter.summary();
    if f.all_kinds() {
        tip.push_str(" · every kind");
    }
    let row = h_flex()
        .id(key.clone())
        .h(px(26.))
        .px_2()
        .mx_1()
        .gap_1()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|d| d.bg(t.island_bg_hover))
        .child(
            div()
                .w(px(12.))
                .text_color(t.text_muted)
                .child(if open { "▾" } else { "▸" }),
        )
        .child(
            Icon::new(IconName::Funnel)
                .xsmall()
                .text_color(t.text_muted),
        )
        .child(div().truncate().child(f.name.clone()))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(pos) = this.nav_collapsed.iter().position(|g| *g == key) {
                this.nav_collapsed.remove(pos);
            } else {
                this.nav_collapsed.push(key.clone());
            }
            this.persist_layout(cx);
            cx.notify();
        }))
        .context_menu(move |menu, _, _| filter_menu(menu, &weak, &name));
    (row.into_any_element(), open)
}

/// Edit, rescan or remove filter `name`.
fn filter_menu(menu: PopupMenu, shell: &WeakEntity<AppShell>, name: &str) -> PopupMenu {
    let item = |label: &'static str,
                f: fn(&mut AppShell, &str, &mut Window, &mut Context<AppShell>)| {
        let (weak, name) = (shell.clone(), name.to_owned());
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            weak.update(cx, |this, cx| f(this, &name, window, cx)).ok();
        })
    };
    menu.item(item("Edit Filter…", |this, name, window, cx| {
        this.open_filters_editor(filters_editor::Start::Filter(name.to_owned()), window, cx);
    }))
    .item(item("Rescan", |this, name, _, cx| {
        this.probe_filters(Some(name), cx);
    }))
    .separator()
    .item(item("Remove Filter", |this, name, window, cx| {
        this.remove_filter(name, window, cx);
    }))
}

/// The leaves of filter `index` (`f`): one per kind with objects it passes,
/// or why there are none.
fn filter_leaves(
    index: usize,
    f: &CompiledFilter,
    shell: &AppShell,
    cx: &Context<AppShell>,
) -> Vec<AnyElement> {
    let list = match &shell.api_resources {
        ApiResources::Loaded(list) => list,
        ApiResources::Idle => return vec![muted("No context selected", cx).into_any_element()],
        ApiResources::Loading => return vec![muted("Discovering…", cx).into_any_element()],
        ApiResources::Error(e) => {
            return vec![muted(format!("Discovery failed: {e}"), cx).into_any_element()];
        }
    };
    let kinds = match shell.filter_hits.get(&f.name) {
        None | Some(FilterHits::Scanning { .. }) => {
            return vec![muted("Searching…", cx).into_any_element()];
        }
        Some(FilterHits::Failed(e)) => {
            return vec![muted(format!("Search failed: {e}"), cx).into_any_element()];
        }
        Some(FilterHits::Done { kinds, checked }) if kinds.is_empty() => {
            let msg = match checked {
                1 => "No matching objects".to_owned(),
                n => format!("No matching objects in {n} kinds"),
            };
            return vec![muted(msg, cx).into_any_element()];
        }
        Some(FilterHits::Done { kinds, .. }) => kinds,
    };
    let mut items: Vec<&ApiResourceInfo> = list
        .iter()
        .filter(|r| kinds.contains(&r.nav_id()))
        .collect();
    items.sort_by(|a, b| (&a.kind, &a.group).cmp(&(&b.kind, &b.group)));
    let weak = cx.entity().downgrade();
    section_entries(&items)
        .into_iter()
        .map(|e| {
            let id = filters::nav_id(&f.name, &e.id);
            let key = ElementId::Name(format!("filter-{index}:{}", e.id).into());
            let title = format!("{} · {}", e.title, f.name);
            let (weak, name) = (weak.clone(), f.name.clone());
            keyed_leaf(key, id.into(), e.label.into(), title.into(), 1, shell, cx)
                .context_menu(move |menu, _, _| filter_menu(menu, &weak, &name))
                .into_any_element()
        })
        .collect()
}

/// Context picker plus kubeconfig reload button.
fn context_header(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let picker = match &shell.contexts {
        Contexts::Loaded(list) if !list.is_empty() => div().flex_1().min_w_0().child(
            Select::new(&shell.context_select)
                .small()
                .search_placeholder("Filter contexts…")
                .menu_width(px(320.))
                .menu_max_h(px(420.)),
        ),
        other => {
            let (label, color) = match other {
                Contexts::Loading => ("Loading kubeconfig…".to_owned(), t.text_muted),
                Contexts::Error(e) => (e.clone(), t.danger),
                Contexts::Loaded(_) => ("No contexts".to_owned(), t.text_muted),
            };
            div()
                .flex_1()
                .min_w_0()
                .px_1()
                .text_color(color)
                .child(div().truncate().child(label))
        }
    };
    h_flex()
        .h(px(40.))
        .flex_shrink_0()
        .px_2()
        .gap_1()
        .border_b_1()
        .border_color(t.separator)
        .child(picker)
        .when_some(shell.active_context.clone(), |r, context| {
            let on = guard::is_read_only(Some(&context), cx);
            r.child(
                Button::new("toggle-read-only")
                    .with_size(ICON_BUTTON)
                    .ghost()
                    .icon(Icon::new(IconName::Lock).text_color(if on {
                        t.warning
                    } else {
                        t.text_muted
                    }))
                    .tooltip(if on {
                        "Read-only: click to allow changes to this context"
                    } else {
                        "Make this context read-only"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_read_only(&context, window, cx);
                    })),
            )
        })
        .child(
            Button::new("reload-kubeconfig")
                .small()
                .ghost()
                .label("⟳")
                .tooltip("Reload kubeconfig")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.contexts = Contexts::Loading;
                    this.reload_kubeconfig(window, cx);
                    cx.notify();
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::{ApiResourceInfo, Entry, builtin_group, listed, section_entries};
    use crate::backend::sections;
    use crate::settings::{ResourceMatcher, SidebarSection};

    fn res(group: &str, plural: &str, is_crd: bool) -> ApiResourceInfo {
        ApiResourceInfo {
            group: group.to_owned(),
            version: "v1".to_owned(),
            kind: "K".to_owned(),
            plural: plural.to_owned(),
            namespaced: true,
            is_crd,
        }
    }

    #[test]
    fn built_in_views_are_not_listed_again() {
        assert!(!listed(&res("apps", "deployments", false), false, &[]));
        assert!(!listed(&res("", "pods", false), false, &[]));
        assert!(listed(
            &res("coordination.k8s.io", "leases", false),
            false,
            &[]
        ));
        assert!(listed(
            &res("cert-manager.io", "certificates", true),
            true,
            &[]
        ));
        assert!(!listed(
            &res("cert-manager.io", "certificates", true),
            false,
            &[]
        ));
        assert!(!listed(
            &res("gateway.networking.k8s.io", "httproutes", true),
            true,
            &[]
        ));
        assert!(!listed(
            &res("gateway.networking.x-k8s.io", "xlistenersets", true),
            true,
            &[]
        ));
    }

    #[test]
    fn custom_sections_take_resources_out() {
        let (custom, _) = sections::compile(&[SidebarSection {
            name: "Certs".into(),
            resources: vec![ResourceMatcher {
                group: Some("*.cert-manager.io".into()),
                ..ResourceMatcher::default()
            }],
        }]);
        assert!(!listed(
            &res("acme.cert-manager.io", "orders", true),
            true,
            &custom
        ));
        assert!(listed(
            &res("cert-manager.io", "certificates", true),
            true,
            &custom
        ));
    }

    #[test]
    fn sections_named_like_built_in_groups_add_to_them() {
        assert_eq!(builtin_group("network"), Some("Network"));
        assert_eq!(builtin_group("Storage"), Some("Storage"));
        // Leaf items and the dynamic sections have no children to add to.
        assert_eq!(builtin_group("Nodes"), None);
        assert_eq!(builtin_group("Custom Resources"), None);
        assert_eq!(builtin_group("Istio"), None);
    }

    #[test]
    fn section_entry_labels() {
        let mut deploy = res("apps", "deployments", false);
        deploy.kind = "Deployment".into();
        let mut a = res("a.io", "widgets", true);
        a.kind = "Widget".into();
        let mut b = res("b.io", "widgets", true);
        b.kind = "Widget".into();
        let mut route = res("gateway.networking.k8s.io", "httproutes", true);
        route.kind = "HTTPRoute".into();
        let entries = section_entries(&[&deploy, &a, &b, &route]);
        let entry = |id: &str, label: &str, title: &str| Entry {
            id: id.into(),
            label: label.into(),
            title: title.into(),
        };
        assert_eq!(
            entries,
            [
                entry("Deployments", "Deployments", "Deployments"),
                entry("api:a.io/widgets", "Widget (a.io)", "Widget (a.io)"),
                entry("api:b.io/widgets", "Widget (b.io)", "Widget (b.io)"),
                entry(
                    "api:gateway.networking.k8s.io/httproutes",
                    "HTTP Routes",
                    "HTTP Routes"
                ),
            ]
        );
    }
}
