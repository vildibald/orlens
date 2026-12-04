//! The list of all kubeconfig contexts, opened by the hotbar's first
//! button: connect to any of them, or pin it to the hotbar.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::theme::ICON_BUTTON;

use super::hotbar::{conn_color, context_menu_items, initials, load_menu_items, tooltip_text};
use super::{
    island::island,
    theme::{avatar_color, tokens, zpx},
};
use crate::app::{AppShell, ConnState};
use crate::backend::kubeconfig::ContextInfo;
use crate::settings::AppSettings;
use crate::ui::guard;

/// Tooltip of the insecure-TLS warning, here and in the status bar.
pub const INSECURE_TLS_TIP: &str = "TLS verification is off (insecure-skip-tls-verify): \
                                    the API server's certificate is not checked.";

/// State of the contexts list.
pub struct ContextsList {
    /// The main pane shows the list instead of the selected view.
    pub open: bool,
    pub filter: Entity<InputState>,
    _filter_sub: Subscription,
}

impl ContextsList {
    /// Open, so the list shows until a context is picked.
    pub fn new(window: &mut Window, cx: &mut Context<AppShell>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter contexts…"));
        let filter_sub = cx.observe(&filter, |_, _, cx| cx.notify());
        Self {
            open: true,
            filter,
            _filter_sub: filter_sub,
        }
    }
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

pub fn view(shell: &AppShell, list: &[ContextInfo], cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let query = shell.contexts_list.filter.read(cx).value().to_string();
    let shown: Vec<_> = list.iter().filter(|c| filter_matches(c, &query)).collect();
    let count = if shown.len() == list.len() {
        list.len().to_string()
    } else {
        format!("{} of {}", shown.len(), list.len())
    };
    let entity = cx.entity();
    let top_bar = h_flex()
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
        )
        .child(
            Button::new("contexts-load")
                .small()
                .outline()
                .label("Load kubeconfig")
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                    load_menu_items(&entity, window, menu)
                }),
        );

    let body = if shown.is_empty() {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .text_color(t.text_muted)
            .child("No context matches the filter.")
            .into_any_element()
    } else {
        v_flex()
            .id("contexts-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_1()
            .children(
                shown
                    .into_iter()
                    .enumerate()
                    .map(|(i, c)| row(i, c, shell, cx)),
            )
            .into_any_element()
    };
    island(cx).child(top_bar).child(body)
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
        .child(avatar_square(&c.name))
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
fn avatar_square(name: &str) -> Div {
    div()
        .flex_shrink_0()
        .size(px(32.))
        .rounded(px(8.))
        .bg(avatar_color(name))
        .flex()
        .items_center()
        .justify_center()
        .text_size(zpx(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(white())
        .child(initials(name))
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
        .icon(
            Icon::new(icon)
                .size(px(16.))
                .when(pinned, |i| i.text_color(t.warning)),
        )
        .tooltip(tip)
        .on_click(cx.listener(move |_, _, window, cx| {
            cx.stop_propagation();
            AppShell::toggle_pinned(&context, window, cx);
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
