use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    island::island,
    theme::{tokens, zpx},
};
use crate::app::{AppShell, ConnState, Contexts};
use crate::ui::guard;

pub fn render(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    // The tooltip carries the full error; the label stays short.
    let (dot, label, tip) = match (&shell.contexts, &shell.active_context) {
        (Contexts::Loading, _) => (t.text_muted, "Loading kubeconfig…".to_owned(), None),
        (Contexts::Error(e), _) => (t.danger, e.clone(), Some(e.clone())),
        (Contexts::Loaded(list), None) if list.is_empty() => {
            (t.text_muted, "No kubeconfig loaded".to_owned(), None)
        }
        (Contexts::Loaded(_), None) => (t.text_muted, "No context selected".to_owned(), None),
        (Contexts::Loaded(_), Some(name)) => match shell.active_conn() {
            Some(ConnState::Connected(version)) => (t.success, format!("{name} · {version}"), None),
            Some(ConnState::Error(e)) => (t.danger, format!("{name} · {e}"), Some(e.clone())),
            Some(ConnState::WaitingForLogin(_)) => {
                (t.warning, format!("{name} · waiting for login…"), None)
            }
            Some(ConnState::NeedsTrust(_)) => (
                t.warning,
                format!("{name} · auth program not trusted"),
                None,
            ),
            Some(ConnState::Connecting) | None => {
                (t.warning, format!("{name} · connecting…"), None)
            }
        },
    };
    let mut label = div().id("status-conn").min_w_0().truncate().child(label);
    if let Some(tip) = tip {
        let tip = SharedString::from(tip);
        label = label.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
    }
    let read_only = guard::is_read_only(shell.active_context.as_deref(), cx);
    let mem = shell
        .status
        .resident_bytes
        .map_or_else(|| "—".to_owned(), |b| (b / (1024 * 1024)).to_string());
    island(cx)
        .flex_row()
        .items_center()
        .h(px(26.))
        .px_3()
        .gap_4()
        .text_size(zpx(12.))
        .text_color(t.text_muted)
        .child(
            h_flex()
                .min_w_0()
                .gap_2()
                .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(dot))
                .child(label)
                .when(read_only, |r| {
                    r.child(
                        h_flex()
                            .id("status-read-only")
                            .flex_shrink_0()
                            .gap_1()
                            .px_1p5()
                            .rounded(px(4.))
                            .bg(t.warning.opacity(0.15))
                            .text_color(t.warning)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(Icon::new(IconName::Lock).size(px(11.)))
                            .child("READ-ONLY")
                            .tooltip(|window, cx| {
                                Tooltip::new(
                                    "Nothing can be changed in this context: no delete, \
                                     edit, scale, restart, drain, port-forward or shell.",
                                )
                                .build(window, cx)
                            }),
                    )
                }),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex_shrink_0()
                .child(format!("watches: {}", shell.status.watches)),
        )
        .child(div().flex_shrink_0().child(format!("mem: {mem} MB")))
}
