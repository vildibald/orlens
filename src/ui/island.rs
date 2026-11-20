#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;

use super::theme::tokens;

/// A rounded "island" panel: slightly lighter than the window background, no border.
pub fn island(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .bg(t.island_bg)
        .rounded(t.radius)
        .overflow_hidden()
        .text_color(t.text)
}
