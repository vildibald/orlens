//! The list of all kubeconfig contexts, opened by the hotbar's first
//! button: connect to any of them, or pin it to the hotbar. Tabs split it:
//! "Kubeconfigs" holds the loaded kubeconfigs' contexts, and each tab of
//! the user's holds a folder's, or those its commands list and fetch.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, WindowExt as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::theme::ICON_BUTTON;

use super::hotbar::{conn_color, context_menu_items, load_menu_items, tooltip_text};
use super::{
    island::island,
    theme::{avatar_look, tokens, zpx},
};
use crate::app::{AppShell, ConnState, Contexts};
use crate::backend::Backend;
use crate::backend::context_tabs::secret_request;
use crate::backend::kubeconfig::ContextInfo;
use crate::settings::{AppSettings, ContextTab, Settings};
use crate::ui::guard;
use crate::ui::secret_prompt::Retry;

/// Tooltip of the insecure-TLS warning, here and in the status bar.
pub const INSECURE_TLS_TIP: &str = "TLS verification is off (insecure-skip-tls-verify): \
                                    the API server's certificate is not checked.";

/// The first tab's name; no tab of the user's may take it.
pub const KUBECONFIGS_TAB: &str = "Kubeconfigs";

/// State of the contexts list.
pub struct ContextsList {
    /// The main pane shows the list instead of the selected view.
    pub open: bool,
    pub filter: Entity<InputState>,
    _filter_sub: Subscription,
    /// The tab shown: one of the user's by name; `None` is "Kubeconfigs".
    pub tab: Option<String>,
    /// Each command tab's items, by tab name.
    pub items: HashMap<String, TabItems>,
}

/// A command tab's items and what is being done with them.
#[derive(Default)]
pub struct TabItems {
    pub items: Vec<String>,
    /// The list command runs.
    pub listing: bool,
    /// The list command ran this session.
    pub listed: bool,
    /// Why the list command failed last.
    pub error: Option<String>,
    /// Items whose kubeconfig is being fetched.
    pub fetching: HashSet<String>,
    /// Every fetched item's kubeconfig is being fetched again.
    pub refetching: bool,
    /// Why an item's last fetch failed.
    pub fetch_errors: HashMap<String, String>,
}

impl ContextsList {
    /// Open, so the list shows until a context is picked, on the tab
    /// selected last.
    pub fn new(window: &mut Window, cx: &mut Context<AppShell>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter contexts…"));
        let filter_sub = cx.observe(&filter, |_, _, cx| cx.notify());
        Self {
            open: true,
            filter,
            _filter_sub: filter_sub,
            tab: selected_tab(AppSettings::get(cx)).map(|t| t.name.clone()),
            items: HashMap::new(),
        }
    }
}

/// The selected tab of the contexts window and the hotbar, if it is one
/// of the user's that still exists; `None` is "Kubeconfigs".
pub fn selected_tab(settings: &Settings) -> Option<&ContextTab> {
    let name = settings.context_tab.as_ref()?;
    settings.context_tabs.iter().find(|t| &t.name == name)
}

/// Whether `c` matches the filter `query` (name, cluster or server,
/// ignoring case); an empty query matches everything.
fn filter_matches(c: &ContextInfo, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty()
        || [Some(&c.name), Some(&c.cluster), c.server.as_ref()]
            .into_iter()
            .flatten()
            .any(|s| s.to_lowercase().contains(&q))
}

fn conn_label(conn: Option<&ConnState>) -> Option<String> {
    Some(match conn? {
        ConnState::Connecting => "Connecting…".to_owned(),
        ConnState::WaitingForLogin(_) => "Waiting for login".to_owned(),
        ConnState::NeedsTrust(_) => "Not trusted".to_owned(),
        ConnState::Connected(v) => format!("Connected · {v}"),
        ConnState::Error(_) => "Error".to_owned(),
    })
}

#[allow(clippy::too_many_lines)]
pub fn view(shell: &AppShell, list: &[ContextInfo], cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let tabs = AppSettings::get(cx).context_tabs.clone();
    // A tab that was deleted shows "Kubeconfigs".
    let selected = shell
        .contexts_list
        .tab
        .as_ref()
        .and_then(|name| tabs.iter().find(|t| &t.name == name));
    let in_tab: Vec<&ContextInfo> = list
        .iter()
        .filter(|c| c.tab.as_ref().map(|o| &o.tab) == selected.map(|t| &t.name))
        .collect();
    let query = shell.contexts_list.filter.read(cx).value().to_string();
    let shown: Vec<&ContextInfo> = in_tab
        .iter()
        .copied()
        .filter(|c| filter_matches(c, &query))
        .collect();
    // A command tab's items not fetched yet (no context of theirs loaded).
    let state = selected.and_then(|t| shell.contexts_list.items.get(&t.name));
    let unfetched: Vec<&String> = match (selected, state) {
        (Some(tab), Some(state)) if tab.is_command() => state
            .items
            .iter()
            .filter(|item| {
                !in_tab
                    .iter()
                    .any(|c| c.tab.as_ref().and_then(|o| o.item.as_ref()) == Some(*item))
            })
            .filter(|item| {
                let q = query.trim().to_lowercase();
                q.is_empty() || item.to_lowercase().contains(&q)
            })
            .collect(),
        _ => Vec::new(),
    };
    let total = in_tab.len() + unfetched.len();
    let count = if shown.len() == in_tab.len() {
        total.to_string()
    } else {
        format!("{} of {}", shown.len() + unfetched.len(), total)
    };
    let entity = cx.entity();
    let mut top_bar = h_flex()
        .h(px(40.))
        .flex_shrink_0()
        .px_2()
        .gap_2()
        .border_b_1()
        .border_color(t.separator)
        .child(
            div()
                .px_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Contexts"),
        )
        .child(div().text_color(t.text_muted).child(count))
        .child(div().flex_1())
        .child(
            div()
                .w(px(240.))
                .child(Input::new(&shell.contexts_list.filter).small()),
        );
    match selected {
        None => {
            top_bar = top_bar.child(
                Button::new("contexts-load")
                    .small()
                    .outline()
                    .label("Load kubeconfig")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                        load_menu_items(&entity, window, menu)
                    }),
            );
        }
        Some(tab) => {
            if tab.is_command() {
                let name = tab.name.clone();
                let refetching = state.is_some_and(|s| s.refetching);
                let fetched = in_tab
                    .iter()
                    .any(|c| c.tab.as_ref().is_some_and(|o| o.item.is_some()));
                top_bar = top_bar.child(
                    Button::new("contexts-tab-refetch")
                        .small()
                        .outline()
                        .icon(IconName::Redo2)
                        .label(if refetching {
                            "Fetching…"
                        } else {
                            "Fetch all again"
                        })
                        .disabled(refetching || !fetched)
                        .tooltip("Run the tab's fetch command again for every fetched kubeconfig, to renew expired credentials")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.refetch_tab(name.clone(), window, cx);
                        })),
                );
                let name = tab.name.clone();
                let listing = state.is_some_and(|s| s.listing);
                top_bar = top_bar.child(
                    Button::new("contexts-tab-refresh")
                        .small()
                        .outline()
                        .icon(IconName::Redo)
                        .label(if listing {
                            "Listing…"
                        } else {
                            "Refresh list"
                        })
                        .disabled(listing)
                        .tooltip("Run the tab's list command again")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.list_tab_items(name.clone(), true, window, cx);
                        })),
                );
            }
            let ix = tabs.iter().position(|t| t.name == tab.name);
            top_bar = top_bar.child(
                Button::new("contexts-tab-edit")
                    .small()
                    .outline()
                    .icon(IconName::Settings)
                    .tooltip("Edit this tab")
                    .on_click(cx.listener(move |_, _, window, cx| {
                        AppShell::open_context_tab_editor(ix, window, cx);
                    })),
            );
        }
    }
    let tab_bar = tab_bar(&tabs, selected.map(|t| t.name.as_str()), cx);

    let busy_or_error = state.and_then(|s| {
        s.error.as_ref().map_or_else(
            || (s.listing && s.items.is_empty()).then(|| ("Listing…".to_owned(), t.text_muted)),
            |e| Some((format!("The list command failed: {e}"), t.danger)),
        )
    });
    let body = if shown.is_empty() && unfetched.is_empty() {
        let empty = match selected {
            _ if !query.trim().is_empty() => "No context matches the filter.",
            None => "No contexts loaded.",
            Some(tab) if tab.is_command() => "The list command printed no items yet.",
            Some(_) => "No kubeconfig with contexts in the tab's folder or paths.",
        };
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(t.text_muted)
            .when_some(busy_or_error.clone(), |d, (msg, color)| {
                d.child(div().text_color(color).child(msg))
            })
            .when(busy_or_error.is_none(), |d| d.child(empty))
            .into_any_element()
    } else {
        let tab_name = selected.map_or_default(|t| t.name.clone());
        v_flex()
            .id("contexts-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_1()
            .when_some(busy_or_error, |d, (msg, color)| {
                d.child(
                    div()
                        .px_2()
                        .text_size(zpx(12.))
                        .text_color(color)
                        .child(msg),
                )
            })
            .children(
                shown
                    .into_iter()
                    .enumerate()
                    .map(|(i, c)| row(i, c, shell, cx).into_any_element()),
            )
            .children(
                unfetched
                    .into_iter()
                    .enumerate()
                    .map(|(i, item)| item_row(i, &tab_name, item, state, cx).into_any_element()),
            )
            .into_any_element()
    };
    island(cx).child(top_bar).child(tab_bar).child(body)
}

/// "Kubeconfigs", the user's tabs, and a button adding one.
fn tab_bar(
    tabs: &[crate::settings::ContextTab],
    selected: Option<&str>,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    let t = tokens(cx);
    let names: Vec<String> = tabs.iter().map(|t| t.name.clone()).collect();
    let ix = selected
        .and_then(|s| names.iter().position(|n| n == s))
        .map_or(0, |i| i + 1);
    let weak = cx.entity().downgrade();
    let pick = names.clone();
    h_flex()
        .flex_shrink_0()
        .px_2()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(t.separator)
        .child(
            TabBar::new("context-tabs")
                .underline()
                .small()
                .flex_1()
                .min_w_0()
                .selected_index(ix)
                .child(Tab::new().label(KUBECONFIGS_TAB))
                .children(names.into_iter().map(|n| Tab::new().label(n)))
                .on_click(move |ix, window, cx| {
                    let tab = ix.checked_sub(1).and_then(|i| pick.get(i).cloned());
                    weak.update(cx, |this, cx| this.select_context_tab(tab, window, cx))
                        .ok();
                }),
        )
        .child(
            Button::new("context-tab-add")
                .ghost()
                .small()
                .icon(IconName::Plus)
                .tooltip("New tab, filled from a folder or by commands")
                .on_click(cx.listener(|_, _, window, cx| {
                    AppShell::open_context_tab_editor(None, window, cx);
                })),
        )
}

/// A command tab's item whose kubeconfig was not fetched yet: clicking it
/// fetches it and opens its context.
fn item_row(
    i: usize,
    tab: &str,
    item: &str,
    state: Option<&TabItems>,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    let t = tokens(cx);
    let fetching = state.is_some_and(|s| s.fetching.contains(item));
    let error = state.and_then(|s| s.fetch_errors.get(item)).cloned();
    let (tab, name) = (tab.to_owned(), item.to_owned());
    h_flex()
        .id(("context-item", i))
        .flex_shrink_0()
        .px_2()
        .py_1p5()
        .gap_3()
        .rounded(px(6.))
        .hover(|d| d.bg(t.island_bg_hover))
        .cursor_pointer()
        .child(avatar_square(item, cx).opacity(0.5))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(item.to_owned()))
                .child(
                    div()
                        .truncate()
                        .text_size(zpx(12.))
                        .text_color(if error.is_some() {
                            t.danger
                        } else {
                            t.text_muted
                        })
                        .child(error.unwrap_or_else(|| {
                            "Not fetched yet: click to fetch its kubeconfig and connect".to_owned()
                        })),
                ),
        )
        .when(fetching, |d| {
            d.child(
                div()
                    .flex_shrink_0()
                    .text_size(zpx(12.))
                    .text_color(t.text_muted)
                    .child("Fetching…"),
            )
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            if !fetching {
                this.fetch_tab_item(tab.clone(), name.clone(), window, cx);
            }
        }))
}

impl AppShell {
    /// Show tab `tab` of the contexts list (`None`: "Kubeconfigs"); a
    /// command tab lists its items the first time it is shown.
    pub fn select_context_tab(
        &mut self,
        tab: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.contexts_list.tab.clone_from(&tab);
        AppSettings::update(cx, |s| s.context_tab.clone_from(&tab));
        if let Some(name) = tab {
            let is_command = AppSettings::get(cx)
                .context_tabs
                .iter()
                .any(|t| t.name == name && t.is_command());
            let listed = self
                .contexts_list
                .items
                .get(&name)
                .is_some_and(|s| s.listed || s.listing);
            if is_command && !listed {
                self.list_tab_items(name.clone(), false, window, cx);
                self.list_tab_items(name, true, window, cx);
            }
        }
        cx.notify();
    }

    /// Show command tab `tab`'s items: as last listed, or (with `refresh`)
    /// from its list command.
    pub fn list_tab_items(
        &mut self,
        tab: String,
        refresh: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if refresh {
            let s = self.contexts_list.items.entry(tab.clone()).or_default();
            s.listing = true;
            s.error = None;
        }
        let name = tab.clone();
        let list =
            Backend::global(cx).request(async move |pool| pool.tab_items(name, refresh).await);
        cx.spawn_in(window, async move |this, cx| {
            let res = list.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let ask = res.as_ref().err().and_then(secret_request);
                let s = this.contexts_list.items.entry(tab.clone()).or_default();
                match res {
                    Ok(items) if refresh || !s.listed => s.items = items,
                    Err(e) if refresh => s.error = Some(format!("{e:#}")),
                    Ok(_) | Err(_) => {}
                }
                if refresh {
                    s.listing = false;
                    s.listed = true;
                }
                if let Some(req) = ask.filter(|_| refresh) {
                    let retry: Retry = Rc::new(move |this, window, cx| {
                        this.list_tab_items(tab.clone(), true, window, cx);
                    });
                    Self::ask_tab_secret(req, retry, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Fetch command tab `tab`'s kubeconfig for `item`, reload and open the
    /// context it hands out.
    pub fn fetch_tab_item(
        &mut self,
        tab: String,
        item: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let s = self.contexts_list.items.entry(tab.clone()).or_default();
        s.fetching.insert(item.clone());
        s.fetch_errors.remove(&item);
        let (t, i) = (tab.clone(), item.clone());
        let fetch = Backend::global(cx).request(async move |pool| pool.fetch_tab_item(t, i).await);
        cx.spawn_in(window, async move |this, cx| {
            let res = fetch.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let s = this.contexts_list.items.entry(tab.clone()).or_default();
                s.fetching.remove(&item);
                match res {
                    Ok((summary, open)) => {
                        this.on_kubeconfig_loaded(Ok(summary), window, cx);
                        if let Some(open) = open {
                            this.open_context(open.into(), window, cx);
                        }
                    }
                    Err(e) => {
                        if let Some(req) = secret_request(&e) {
                            let retry: Retry = Rc::new(move |this, window, cx| {
                                this.fetch_tab_item(tab.clone(), item.clone(), window, cx);
                            });
                            Self::ask_tab_secret(req, retry, window, cx);
                        } else {
                            let msg = format!("{e:#}");
                            s.fetch_errors.insert(item.clone(), msg.clone());
                            window.push_notification(
                                Notification::error(msg).title(format!("Cannot fetch {item}")),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Run command tab `tab`'s fetch command again for every item fetched
    /// before, then reload.
    pub fn refetch_tab(&mut self, tab: String, window: &Window, cx: &mut Context<Self>) {
        let s = self.contexts_list.items.entry(tab.clone()).or_default();
        if s.refetching {
            return;
        }
        s.refetching = true;
        let t = tab.clone();
        let fetch = Backend::global(cx).request(async move |pool| pool.refetch_tab(t).await);
        cx.spawn_in(window, async move |this, cx| {
            let res = fetch.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let s = this.contexts_list.items.entry(tab.clone()).or_default();
                s.refetching = false;
                match res {
                    Ok((summary, failed)) => {
                        for (item, why) in &failed {
                            s.fetch_errors.insert(item.clone(), why.clone());
                        }
                        this.on_kubeconfig_loaded(Ok(summary), window, cx);
                        if !failed.is_empty() {
                            let msg = failed
                                .iter()
                                .map(|(item, why)| format!("{item}: {why}"))
                                .collect::<Vec<_>>()
                                .join("\n");
                            window.push_notification(
                                Notification::error(msg)
                                    .title(format!("Cannot fetch {} of tab {tab}", failed.len())),
                                cx,
                            );
                        }
                    }
                    Err(e) => {
                        if let Some(req) = secret_request(&e) {
                            let retry: Retry = Rc::new(move |this, window, cx| {
                                this.refetch_tab(tab.clone(), window, cx);
                            });
                            Self::ask_tab_secret(req, retry, window, cx);
                        } else {
                            window.push_notification(
                                Notification::error(format!("{e:#}"))
                                    .title(format!("Cannot fetch the kubeconfigs of tab {tab}")),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Fetch context `name`'s kubeconfig again (it came from a command
    /// tab's item).
    pub fn refetch_context(&mut self, name: &str, window: &Window, cx: &mut Context<Self>) {
        let Contexts::Loaded(list) = &self.contexts else {
            return;
        };
        let Some(origin) = list
            .iter()
            .find(|c| c.name == name)
            .and_then(|c| c.tab.clone())
        else {
            return;
        };
        if let Some(item) = origin.item {
            self.fetch_tab_item(origin.tab, item, window, cx);
        }
    }
}

fn row(i: usize, c: &ContextInfo, shell: &AppShell, cx: &Context<AppShell>) -> impl IntoElement {
    let t = tokens(cx);
    let active = shell.active_context.as_deref() == Some(c.name.as_str());
    let conn = shell.conn.get(c.name.as_str());
    let read_only = guard::is_read_only(Some(&c.name), cx);
    let pinned = AppSettings::get(cx).is_pinned(&c.name);
    let tip: SharedString = tooltip_text(c, conn, read_only).into();
    let name: SharedString = c.name.clone().into();
    let menu_name = c.name.clone();
    let weak = cx.entity().downgrade();

    h_flex()
        .id(("context-row", i))
        .flex_shrink_0()
        .px_2()
        .py_1p5()
        .gap_3()
        .rounded(px(6.))
        .when(active, |d| d.bg(t.island_bg_hover))
        .hover(|d| d.bg(t.island_bg_hover))
        .cursor_pointer()
        .child(avatar_square(&c.name, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .truncate()
                                .when(active, |d| d.font_weight(FontWeight::SEMIBOLD))
                                .child(c.name.clone()),
                        )
                        .when(read_only, |d| {
                            d.child(
                                Icon::new(IconName::Lock)
                                    .size(px(12.))
                                    .text_color(t.warning),
                            )
                        })
                        .when(c.insecure_tls, |d| {
                            d.child(
                                div()
                                    .id(("context-insecure", i))
                                    .flex_shrink_0()
                                    .child(
                                        Icon::new(IconName::TriangleAlert)
                                            .size(px(12.))
                                            .text_color(t.warning),
                                    )
                                    .tooltip(|window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(INSECURE_TLS_TIP)
                                            .build(window, cx)
                                    }),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(zpx(12.))
                        .text_color(t.text_muted)
                        .child(details(c)),
                ),
        )
        .when_some(conn_label(conn), |d, label| {
            let dot = conn_color(&t, conn).unwrap_or(t.text_muted);
            d.child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .text_size(zpx(12.))
                    .text_color(t.text_muted)
                    .child(div().size(px(8.)).rounded_full().bg(dot))
                    .child(label),
            )
        })
        .when_some(custom_hotbar_state(&c.name, cx), |d, (hotbar, in_it)| {
            d.child(hotbar_button(i, &c.name, hotbar.as_deref(), in_it, cx))
        })
        .child(pin_button(i, &c.name, pinned, cx))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_context(name.clone(), window, cx);
        }))
        .context_menu(move |menu, _, cx| context_menu_items(menu, &weak, &menu_name, cx))
}

/// The context's initials on its colour, as in the hotbar.
fn avatar_square(name: &str, cx: &App) -> Div {
    let (initials, color) = avatar_look(name, cx);
    div()
        .flex_shrink_0()
        .size(px(32.))
        .rounded(px(8.))
        .bg(color)
        .flex()
        .items_center()
        .justify_center()
        .text_size(zpx(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(white())
        .child(initials)
}

/// Cluster, user, namespace and server of `c` on one line.
fn details(c: &ContextInfo) -> String {
    [
        Some(format!("cluster {}", c.cluster)),
        c.user.as_ref().map(|u| format!("user {u}")),
        c.namespace.as_ref().map(|n| format!("namespace {n}")),
        c.server.clone(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("  ·  ")
}

/// Star that pins `context` to the hotbar or unpins it, without opening
/// the row's context.
fn pin_button(i: usize, context: &str, pinned: bool, cx: &Context<AppShell>) -> Button {
    let t = tokens(cx);
    let context = context.to_owned();
    let (icon, tip) = if pinned {
        (IconName::StarFill, "Unpin from hotbar")
    } else {
        (IconName::Star, "Pin to hotbar")
    };
    Button::new(("context-pin", i))
        .ghost()
        .with_size(ICON_BUTTON)
        .flex_shrink_0()
        .icon(Icon::new(icon).size(px(16.)).text_color(t.warning))
        .tooltip(tip)
        .on_click(cx.listener(move |_, _, window, cx| {
            cx.stop_propagation();
            AppShell::toggle_pinned(&context, window, cx);
        }))
}

/// When custom hotbars exist: the selected one (if any) and whether
/// `context` is in it.
fn custom_hotbar_state(context: &str, cx: &App) -> Option<(Option<String>, bool)> {
    let s = AppSettings::get(cx);
    if s.custom_hotbars.is_empty() {
        return None;
    }
    let active = s.active_custom_hotbar().map(|h| h.name.clone());
    let in_it = active.as_deref().is_some_and(|h| s.in_hotbar(h, context));
    Some((active, in_it))
}

/// Silver star that adds `context` to the selected custom hotbar or
/// removes it, without opening the row's context.
fn hotbar_button(
    i: usize,
    context: &str,
    hotbar: Option<&str>,
    in_it: bool,
    cx: &Context<AppShell>,
) -> Button {
    let t = tokens(cx);
    let context = context.to_owned();
    let (icon, tip) = match (hotbar, in_it) {
        (Some(h), true) => (IconName::StarFill, format!("Remove from {h}")),
        (Some(h), false) => (IconName::Star, format!("Add to {h}")),
        (None, _) => (
            IconName::Star,
            "Select a custom hotbar to add to".to_owned(),
        ),
    };
    Button::new(("context-hotbar", i))
        .ghost()
        .with_size(ICON_BUTTON)
        .flex_shrink_0()
        .icon(Icon::new(icon).size(px(16.)).text_color(t.silver))
        .tooltip(tip)
        .on_click(cx.listener(move |_, _, window, cx| {
            cx.stop_propagation();
            AppShell::toggle_in_hotbar(&context, window, cx);
        }))
}

#[cfg(test)]
mod tests {
    use super::{ContextInfo, details, filter_matches};

    #[test]
    fn filter_matches_name_cluster_and_server() {
        let c = ContextInfo {
            name: "prod-eu".into(),
            cluster: "gke_eu".into(),
            server: Some("https://10.0.0.1".into()),
            ..ContextInfo::default()
        };
        assert!(filter_matches(&c, ""));
        assert!(filter_matches(&c, "  "));
        assert!(filter_matches(&c, "PROD"));
        assert!(filter_matches(&c, "gke"));
        assert!(filter_matches(&c, "10.0.0"));
        assert!(!filter_matches(&c, "staging"));
    }

    #[test]
    fn details_skip_missing_fields() {
        let c = ContextInfo {
            name: "dev".into(),
            cluster: "kind".into(),
            server: Some("https://127.0.0.1:6443".into()),
            ..ContextInfo::default()
        };
        assert_eq!(details(&c), "cluster kind  ·  https://127.0.0.1:6443");
    }
}
