use std::fmt::Write as _;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Selectable as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    island::island,
    theme::{Tokens, avatar_look, tokens, zpx},
};
use crate::app::{AppShell, ConnState, Contexts, KubeconfigUse};
use crate::backend::kubeconfig::ContextInfo;
use crate::settings::{AppSettings, Settings};
use crate::ui::clusters::{KUBECONFIGS_TAB, selected_tab};
use crate::ui::guard;

pub fn initials(name: &str) -> String {
    name.split(['-', '_', ' ', '.', '@', ':', '/'])
        .filter_map(|p| p.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

pub fn conn_color(t: &Tokens, conn: Option<&ConnState>) -> Option<Hsla> {
    match conn? {
        ConnState::Connecting => Some(t.text_muted),
        ConnState::WaitingForLogin(_) | ConnState::NeedsTrust(_) => Some(t.warning),
        ConnState::Connected(_) => Some(t.success),
        ConnState::Error(_) => Some(t.danger),
    }
}

pub fn tooltip_text(c: &ContextInfo, conn: Option<&ConnState>, read_only: bool) -> String {
    let mut s = c.name.clone();
    if let Some(server) = &c.server {
        s.push('\n');
        s.push_str(server);
    }
    if read_only {
        s.push_str("\nRead-only");
    }
    if c.insecure_tls {
        s.push_str("\nTLS verification off");
    }
    match conn {
        Some(ConnState::Connected(v)) => {
            let _ = write!(s, "\nConnected · {v}");
        }
        Some(ConnState::Error(e)) => {
            let _ = write!(s, "\nError: {e}");
        }
        Some(ConnState::Connecting) => s.push_str("\nConnecting…"),
        Some(ConnState::WaitingForLogin(_)) => s.push_str("\nWaiting for login in browser…"),
        Some(ConnState::NeedsTrust(_)) => s.push_str("\nAuth program not trusted yet"),
        None => {}
    }
    s
}

/// Drag payload of a hotbar avatar: the context being moved, with its
/// initials and colour.
#[derive(Clone)]
struct DraggedContext {
    name: String,
    initials: String,
    color: Rgba,
}

impl Render for DraggedContext {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size(px(32.))
            .rounded(px(8.))
            .bg(self.color)
            .opacity(0.85)
            .flex()
            .items_center()
            .justify_center()
            .text_size(zpx(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(white())
            .child(self.initials.clone())
    }
}

fn avatar(i: usize, c: &ContextInfo, shell: &AppShell, cx: &Context<AppShell>) -> impl IntoElement {
    let t = tokens(cx);
    let active = shell.active_context.as_deref() == Some(c.name.as_str());
    let conn = shell.conn.get(c.name.as_str());
    let dot = conn_color(&t, conn);
    let read_only = guard::is_read_only(Some(&c.name), cx);
    let tip: SharedString = tooltip_text(c, conn, read_only).into();
    let name: SharedString = c.name.clone().into();
    let menu_name = c.name.clone();
    let (initials, color) = avatar_look(&c.name, cx);
    let dragged = DraggedContext {
        name: c.name.clone(),
        initials: initials.clone(),
        color,
    };
    let drop_target = c.name.clone();
    let t_accent = t.accent;
    let weak = cx.entity().downgrade();
    h_flex()
        .id(("context", i))
        .w_full()
        .flex_shrink_0()
        .justify_center()
        .relative()
        .child(
            div()
                .when(active, |d| d.bg(t.accent))
                .absolute()
                .left_0()
                .top(px(6.))
                .w(px(3.))
                .h(px(20.))
                .rounded_r(px(2.)),
        )
        .child(
            div()
                .relative()
                .size(px(32.))
                .rounded(px(8.))
                .bg(color)
                .flex()
                .items_center()
                .justify_center()
                .text_size(zpx(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(white())
                .when(!active, |d| d.opacity(0.6))
                .hover(|d| d.opacity(1.))
                .child(initials)
                .when(read_only, |d| {
                    d.child(
                        div()
                            .absolute()
                            .right(px(-3.))
                            .top(px(-3.))
                            .size(px(13.))
                            .rounded_full()
                            .bg(t.island_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(IconName::Lock).size(px(9.)).text_color(t.warning)),
                    )
                })
                .when_some(dot, |d, color| {
                    d.child(
                        div()
                            .absolute()
                            .right(px(-3.))
                            .bottom(px(-3.))
                            .size(px(11.))
                            .rounded_full()
                            .border_2()
                            .border_color(t.island_bg)
                            .bg(color),
                    )
                }),
        )
        .cursor_pointer()
        .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
        .drag_over::<DraggedContext>(move |d, _, _, _| d.border_t_2().border_color(t_accent))
        .on_drop(cx.listener(move |_, d: &DraggedContext, window, cx| {
            AppShell::move_in_shown_hotbar(&d.name, &drop_target, window, cx);
        }))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_context(name.clone(), window, cx);
        }))
        .context_menu(move |menu, _, cx| context_menu_items(menu, &weak, &menu_name, cx))
}

/// Pin and read-only toggles, disconnect and delete for `context`, shared
/// by the hotbar and the contexts list.
/// "Add to <hotbar>" when a custom hotbar is selected.
fn custom_hotbar_item(
    menu: PopupMenu,
    shell: &WeakEntity<AppShell>,
    context: &str,
    cx: &App,
) -> PopupMenu {
    let settings = AppSettings::get(cx);
    let Some(h) = settings.active_custom_hotbar() else {
        return menu;
    };
    let (weak, name) = (shell.clone(), context.to_owned());
    menu.item(
        PopupMenuItem::new(format!("Add to {}", h.name))
            .checked(settings.in_hotbar(&h.name, context))
            .on_click(move |_, window, cx| {
                weak.update(cx, |_, cx| AppShell::toggle_in_hotbar(&name, window, cx))
                    .ok();
            }),
    )
}

/// Shows `context` in the pane beside `shell`'s, splitting the window.
fn split_item(menu: PopupMenu, shell: &WeakEntity<AppShell>, context: &str) -> PopupMenu {
    let (weak, name) = (shell.clone(), SharedString::from(context.to_owned()));
    menu.item(
        PopupMenuItem::new("Open in split view").on_click(move |_, window, cx| {
            weak.update(cx, |this, cx| {
                this.open_split(Some(name.clone()), window, cx);
            })
            .ok();
        }),
    )
}

pub fn context_menu_items(
    menu: PopupMenu,
    shell: &WeakEntity<AppShell>,
    context: &str,
    cx: &App,
) -> PopupMenu {
    let pinned = AppSettings::get(cx).is_pinned(context);
    let read_only = guard::is_read_only(Some(context), cx);
    let (weak, name) = (shell.clone(), context.to_owned());
    let menu = menu.item(
        PopupMenuItem::new("Pin to hotbar")
            .checked(pinned)
            .on_click(move |_, window, cx| {
                weak.update(cx, |_, cx| AppShell::toggle_pinned(&name, window, cx))
                    .ok();
            }),
    );
    let menu = custom_hotbar_item(menu, shell, context, cx);
    let menu = split_item(menu, shell, context);
    let (weak, name) = (shell.clone(), context.to_owned());
    let menu = menu.item(PopupMenuItem::new("Edit initials and color…").on_click(
        move |_, window, cx| {
            weak.update(cx, |_, cx| {
                AppShell::edit_context_avatar(name.clone(), window, cx);
            })
            .ok();
        },
    ));
    let (weak, name) = (shell.clone(), context.to_owned());
    let menu =
        menu.item(PopupMenuItem::new("Read-only").checked(read_only).on_click(
            move |_, window, cx| {
                weak.update(cx, |this, cx| this.toggle_read_only(&name, window, cx))
                    .ok();
            },
        ))
        .separator();
    let conn_label = shell
        .upgrade()
        .and_then(|s| match s.read(cx).conn.get(context)? {
            ConnState::Connecting | ConnState::WaitingForLogin(_) => Some("Stop connecting"),
            ConnState::Connected(_) | ConnState::Error(_) | ConnState::NeedsTrust(_) => {
                Some("Disconnect")
            }
        });
    let menu = match conn_label {
        Some(label) => {
            let (weak, name) = (shell.clone(), SharedString::from(context.to_owned()));
            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                weak.update(cx, |this, cx| this.disconnect(&name, window, cx))
                    .ok();
            }))
        }
        None => menu,
    };
    // From a tab: fetched kubeconfigs are fetched again, not edited (orlens
    // renames their contexts); tab contexts are not deleted one by one.
    let origin = shell
        .upgrade()
        .and_then(|s| s.read(cx).context_info(context)?.tab.clone());
    let menu = menu.separator();
    let menu = match &origin {
        Some(o) if o.item.is_some() => {
            let (weak, name) = (shell.clone(), context.to_owned());
            menu.item(PopupMenuItem::new("Fetch kubeconfig again").on_click(
                move |_, window, cx| {
                    weak.update(cx, |this, cx| this.refetch_context(&name, window, cx))
                        .ok();
                },
            ))
        }
        _ => {
            let (weak, name) = (shell.clone(), context.to_owned());
            menu.item(
                PopupMenuItem::new("Edit kubeconfig file").on_click(move |_, window, cx| {
                    weak.update(cx, |_, cx| {
                        AppShell::with_kubeconfig(&name, KubeconfigUse::Edit, window, cx);
                    })
                    .ok();
                }),
            )
        }
    };
    let (weak, name) = (shell.clone(), context.to_owned());
    let menu = menu.item(
        PopupMenuItem::new("Copy kubeconfig").on_click(move |_, window, cx| {
            weak.update(cx, |_, cx| {
                AppShell::with_kubeconfig(&name, KubeconfigUse::Copy, window, cx);
            })
            .ok();
        }),
    );
    if let Some(o) = origin {
        return menu.separator().label(format!("From the {} tab", o.tab));
    }
    let (weak, name) = (shell.clone(), SharedString::from(context.to_owned()));
    menu.separator().item(
        PopupMenuItem::new("Delete context…").on_click(move |_, window, cx| {
            weak.update(cx, |_, cx| {
                AppShell::confirm_delete_context(name.clone(), window, cx);
            })
            .ok();
        }),
    )
}

/// First hotbar button: the list of all contexts in the main pane.
fn clusters_button(shell: &AppShell, cx: &Context<AppShell>) -> impl IntoElement {
    let t = tokens(cx);
    let active = shell.contexts_list.open;
    h_flex()
        .w_full()
        .flex_shrink_0()
        .justify_center()
        .relative()
        .child(
            div()
                .when(active, |d| d.bg(t.accent))
                .absolute()
                .left_0()
                .top(px(6.))
                .w(px(3.))
                .h(px(20.))
                .rounded_r(px(2.)),
        )
        .child(
            Button::new("all-clusters")
                .ghost()
                .size(px(32.))
                .rounded(px(8.))
                .when(active, |b| b.selected(true))
                .icon(Icon::new(IconName::LayoutDashboard).size(px(18.)))
                .tooltip("All contexts")
                .on_click(cx.listener(|this, _, window, cx| this.open_clusters(window, cx))),
        )
}

/// Placeholder avatar while the kubeconfig loads or when it failed.
fn status_avatar(label: &'static str, tip: SharedString, cx: &Context<AppShell>) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id("context-status")
        .size(px(32.))
        .rounded(px(8.))
        .bg(t.island_bg_hover)
        .flex()
        .items_center()
        .justify_center()
        .text_color(t.text_muted)
        .child(label)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// Ways to load a kubeconfig, plus managing loaded ones, as popup-menu items.
pub fn load_menu_items(shell: &Entity<AppShell>, window: &Window, menu: PopupMenu) -> PopupMenu {
    menu.item(
        PopupMenuItem::new("Load kubeconfig file…").on_click(window.listener_for(
            shell,
            |this, _, window, cx| {
                this.pick_kubeconfig(false, window, cx);
            },
        )),
    )
    .item(
        PopupMenuItem::new("Load kubeconfig folder…").on_click(window.listener_for(
            shell,
            |this, _, window, cx| {
                this.pick_kubeconfig(true, window, cx);
            },
        )),
    )
    .item(
        PopupMenuItem::new("Paste kubeconfig YAML…").on_click(window.listener_for(
            shell,
            |_, _, window, cx| {
                AppShell::paste_kubeconfig(window, cx);
            },
        )),
    )
    .item(
        PopupMenuItem::new("Import from Freelens…").on_click(window.listener_for(
            shell,
            |this, _, window, cx| {
                this.import_freelens(window, cx);
            },
        )),
    )
    .separator()
    .item(
        PopupMenuItem::new("Manage kubeconfigs…").on_click(window.listener_for(
            shell,
            |_, _, window, cx| {
                AppShell::manage_kubeconfigs(window, cx);
            },
        )),
    )
}

pub fn render(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let avatars = v_flex()
        .id("contexts")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .items_center()
        .gap_2();
    let avatars = match &shell.contexts {
        Contexts::Loading => avatars.child(status_avatar("…", "Loading kubeconfig…".into(), cx)),
        Contexts::Error(e) => avatars.child(status_avatar("!", e.clone().into(), cx)),
        Contexts::Loaded(list) => {
            let settings = AppSettings::get(cx);
            let shown: Vec<&ContextInfo> = settings.active_custom_hotbar().map_or_else(
                || {
                    pinned(
                        list,
                        &settings.pinned_contexts,
                        selected_tab(settings).map(|t| t.name.as_str()),
                    )
                    .collect()
                },
                |h| in_hotbar(list, &h.contexts).collect(),
            );
            avatars.children(
                shown
                    .into_iter()
                    .enumerate()
                    .map(|(i, c)| avatar(i, c, shell, cx)),
            )
        }
    };
    let t = tokens(cx);

    island(cx)
        .items_center()
        .py_2()
        .gap_2()
        .child(clusters_button(shell, cx))
        .child(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .items_center()
                .gap_0p5()
                .child(tab_switcher(cx))
                .child(hotbar_caption(cx)),
        )
        .child(div().flex_shrink_0().w(px(24.)).h(px(1.)).bg(t.separator))
        .child(avatars)
        .child(add_button(cx))
        .child(settings_button(cx))
}

/// Gear at the bottom: the Settings dialog.
fn settings_button(cx: &Context<AppShell>) -> impl IntoElement {
    let t = tokens(cx);
    Button::new("settings")
        .ghost()
        .flex_shrink_0()
        .size(px(32.))
        .rounded(px(8.))
        .text_color(t.text_muted)
        .icon(Icon::new(IconName::Settings).size(px(18.)))
        .tooltip("Settings")
        .on_click(cx.listener(|_, _, window, cx| AppShell::open_settings(window, cx)))
}

/// "+" below the avatars: a menu of ways to load a kubeconfig.
fn add_button(cx: &Context<AppShell>) -> impl IntoElement {
    let t = tokens(cx);
    let shell = cx.entity();
    Button::new("add-cluster")
        .ghost()
        .flex_shrink_0()
        .size(px(32.))
        .rounded(px(8.))
        .border_1()
        .border_dashed()
        .border_color(t.text_muted)
        .text_color(t.text_muted)
        .icon(Icon::new(IconName::Plus).size(px(18.)))
        .tooltip("Load kubeconfig")
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, window, _| {
            load_menu_items(&shell, window, menu)
        })
}

/// The pinned contexts that exist in `list` and come from tab `tab`
/// (`None`: "Kubeconfigs"), in pinned order.
fn pinned<'a>(
    list: &'a [ContextInfo],
    pins: &'a [String],
    tab: Option<&'a str>,
) -> impl Iterator<Item = &'a ContextInfo> {
    pins.iter()
        .filter_map(move |p| list.iter().find(|c| &c.name == p))
        .filter(move |c| c.tab.as_ref().map(|o| o.tab.as_str()) == tab)
}

/// The contexts of a custom hotbar that exist in `list`, in hotbar order.
fn in_hotbar<'a>(
    list: &'a [ContextInfo],
    contexts: &'a [String],
) -> impl Iterator<Item = &'a ContextInfo> {
    contexts
        .iter()
        .filter_map(move |p| list.iter().find(|c| &c.name == p))
}

/// The name of the hotbar shown: the custom hotbar's (`true`), or the
/// selected tab's for the default one (`false`).
fn shown_hotbar_name(settings: &Settings) -> (String, bool) {
    settings.active_custom_hotbar().map_or_else(
        || {
            let tab = selected_tab(settings).map_or(KUBECONFIGS_TAB, |t| t.name.as_str());
            (tab.to_owned(), false)
        },
        |h| (h.name.clone(), true),
    )
}

/// The name of the hotbar shown, small, under the switcher button.
fn hotbar_caption(cx: &Context<AppShell>) -> impl IntoElement {
    let t = tokens(cx);
    let (name, custom) = shown_hotbar_name(AppSettings::get(cx));
    div()
        .w_full()
        .px_1()
        .text_center()
        .text_size(zpx(9.))
        .line_height(zpx(11.))
        .line_clamp(2)
        .text_ellipsis()
        .text_color(if custom { t.silver } else { t.text_muted })
        .child(name)
}

/// Below "All contexts": which hotbar the column shows (the default one
/// with the pins of the selected tab, or a custom one), with a menu to
/// switch, to manage custom hotbars and to pick the tab.
fn tab_switcher(cx: &Context<AppShell>) -> impl IntoElement {
    let t = tokens(cx);
    let settings = AppSettings::get(cx);
    let current = selected_tab(settings).map(|t| t.name.clone());
    let active = settings.active_custom_hotbar().map(|h| h.name.clone());
    let (shown, custom) = shown_hotbar_name(settings);
    let label: SharedString = tab_label(&shown).into();
    let tip: SharedString = if custom {
        format!("Hotbar: {shown}")
    } else {
        format!("Hotbar shows the {shown} tab")
    }
    .into();
    let mut names: Vec<Option<String>> = vec![None];
    names.extend(settings.context_tabs.iter().map(|t| Some(t.name.clone())));
    let hotbars: Vec<String> = settings
        .custom_hotbars
        .iter()
        .map(|h| h.name.clone())
        .collect();
    let shell = cx.entity();
    Button::new("hotbar-tab")
        .ghost()
        .flex_shrink_0()
        .size(px(32.))
        .rounded(px(8.))
        .border_1()
        .border_color(if active.is_some() {
            t.silver
        } else {
            t.separator
        })
        .text_size(zpx(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if active.is_some() {
            t.silver
        } else {
            t.text_muted
        })
        .label(label)
        .tooltip(tip)
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, window, _| {
            menu = menu.label("Hotbar");
            for custom in std::iter::once(None).chain(hotbars.iter().map(Some)) {
                let label: SharedString = custom
                    .map_or("Default (by tab)", String::as_str)
                    .to_owned()
                    .into();
                let pick = custom.cloned();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(custom == active.as_ref())
                        .on_click(window.listener_for(&shell, move |_, _, window, cx| {
                            AppShell::select_hotbar(pick.clone(), window, cx);
                        })),
                );
            }
            menu = menu.item(
                PopupMenuItem::new("New hotbar…").on_click(window.listener_for(
                    &shell,
                    |_, _, window, cx| {
                        AppShell::ask_hotbar_name(None, window, cx);
                    },
                )),
            );
            if let Some(h) = active.clone() {
                let old = h.clone();
                menu = menu.item(PopupMenuItem::new("Rename hotbar…").on_click(
                    window.listener_for(&shell, move |_, _, window, cx| {
                        AppShell::ask_hotbar_name(Some(old.clone()), window, cx);
                    }),
                ));
                menu = menu.item(PopupMenuItem::new("Delete hotbar").on_click(
                    window.listener_for(&shell, move |_, _, window, cx| {
                        AppShell::edit_hotbars(window, cx, |s| {
                            s.delete_hotbar(&h);
                        });
                    }),
                ));
            }
            if names.len() > 1 {
                menu = menu.separator().label("Hotbar tab");
                for name in &names {
                    let label: SharedString =
                        name.as_deref().unwrap_or(KUBECONFIGS_TAB).to_owned().into();
                    let pick = name.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(active.is_none() && *name == current)
                            .on_click(window.listener_for(&shell, move |this, _, window, cx| {
                                AppShell::select_hotbar(None, window, cx);
                                this.select_context_tab(pick.clone(), window, cx);
                            })),
                    );
                }
            }
            menu
        })
}

/// Up to two letters standing for tab `name`.
fn tab_label(name: &str) -> String {
    let i = initials(name);
    if i.chars().count() >= 2 {
        return i;
    }
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::{ContextInfo, in_hotbar, pinned, shown_hotbar_name, tab_label};
    use crate::backend::kubeconfig::TabOrigin;
    use crate::settings::{ContextTab, Settings};

    fn ctx(name: &str) -> ContextInfo {
        ContextInfo {
            name: name.into(),
            ..ContextInfo::default()
        }
    }

    #[test]
    fn pinned_keeps_pin_order_and_skips_missing() {
        let list = [ctx("a"), ctx("b"), ctx("c")];
        let pins = ["c".to_owned(), "gone".to_owned(), "a".to_owned()];
        let names: Vec<_> = pinned(&list, &pins, None)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["c", "a"]);
    }

    #[test]
    fn pinned_shows_the_tab_only() {
        let mut lab = ctx("lab-1");
        lab.tab = Some(TabOrigin {
            tab: "lab".into(),
            file: "/lab/kubeconfig".into(),
            item: None,
        });
        let list = [ctx("a"), lab, ctx("b")];
        let pins = ["a".to_owned(), "lab-1".to_owned(), "b".to_owned()];
        let names =
            |tab| -> Vec<String> { pinned(&list, &pins, tab).map(|c| c.name.clone()).collect() };
        assert_eq!(names(None), ["a", "b"]);
        assert_eq!(names(Some("lab")), ["lab-1"]);
        assert_eq!(names(Some("other")), Vec::<String>::new());
    }

    #[test]
    fn custom_hotbar_keeps_its_order_whatever_the_tab() {
        let list = [ctx("a"), ctx("b"), ctx("c")];
        let contexts = ["c".to_owned(), "gone".to_owned(), "a".to_owned()];
        let names: Vec<_> = in_hotbar(&list, &contexts)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["c", "a"]);
    }

    #[test]
    fn shown_hotbar_name_is_the_custom_hotbar_or_the_tab() {
        let mut s = Settings::default();
        assert_eq!(shown_hotbar_name(&s), ("Kubeconfigs".to_owned(), false));
        s.context_tabs.push(ContextTab {
            name: "team-a".into(),
            ..ContextTab::default()
        });
        s.context_tab = Some("team-a".into());
        assert_eq!(shown_hotbar_name(&s), ("team-a".to_owned(), false));
        s.context_tab = Some("deleted".into());
        assert_eq!(shown_hotbar_name(&s), ("Kubeconfigs".to_owned(), false));
        assert!(s.add_hotbar("Work"));
        s.active_hotbar = Some("Work".into());
        assert_eq!(shown_hotbar_name(&s), ("Work".to_owned(), true));
    }

    #[test]
    fn tab_labels() {
        assert_eq!(tab_label("Kubeconfigs"), "KU");
        assert_eq!(tab_label("team-a"), "TA");
        assert_eq!(tab_label("x"), "X");
    }
}
