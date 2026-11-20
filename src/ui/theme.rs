//! Islands Dark theme: every color and size token lives here.
//! Colors are approximated by eye (`IntelliJ` "Islands Dark" style); no `JetBrains` assets are used.

#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

#[derive(Clone, Copy)]
pub struct Tokens {
    pub window_bg: Hsla,
    pub island_bg: Hsla,
    pub island_bg_hover: Hsla,
    pub separator: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_bg: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub radius: Pixels,
    pub gap: Pixels,
    pub font_ui: &'static str,
    pub font_mono: &'static str,
    /// The 16 ANSI terminal colors: black, red, green, yellow, blue,
    /// magenta, cyan, white, then their bright variants.
    pub ansi: [Hsla; 16],
}

impl Global for Tokens {}

impl Tokens {
    pub fn islands_dark() -> Self {
        Self {
            window_bg: rgb(0x0019_1a1c).into(),
            island_bg: rgb(0x0023_2427).into(),
            island_bg_hover: rgb(0x002b_2d31).into(),
            separator: rgb(0x002e_3034).into(),
            text: rgb(0x00df_e1e5).into(),
            text_muted: rgb(0x0086_8a91).into(),
            accent: rgb(0x0035_74f0).into(),
            accent_bg: rgba(0x3574_f040).into(),
            success: rgb(0x005f_b865).into(),
            warning: rgb(0x00e0_a33a).into(),
            danger: rgb(0x00e0_6c6c).into(),
            radius: px(10.),
            gap: px(6.),
            font_ui: "Inter",
            font_mono: "JetBrains Mono",
            ansi: [
                0x0019_1a1c,
                0x00e0_6c6c,
                0x005f_b865,
                0x00e0_a33a,
                0x0054_8af7,
                0x00c7_7dff,
                0x0029_a8b8,
                0x00bc_bec4,
                0x006f_737a,
                0x00ff_8a8a,
                0x007f_d685,
                0x00f2_c55c,
                0x007a_a7fa,
                0x00d9_9bff,
                0x004f_cfdc,
                0x00ff_ffff,
            ]
            .map(|c| rgb(c).into()),
        }
    }
    // TODO: light variant (`islands_light`) once needed.
}

/// Avatar colors for contexts; picked by a stable hash of the context name.
const AVATAR_PALETTE: [u32; 8] = [
    0x0035_74f0,
    0x005f_b865,
    0x00c7_7dff,
    0x00e0_a33a,
    0x00e0_6c6c,
    0x0029_a8b8,
    0x00d0_6fa8,
    0x0080_8cf0,
];

/// Stable avatar color for `name` (FNV-1a, so it does not change between runs).
pub fn avatar_color(name: &str) -> Rgba {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    rgb(AVATAR_PALETTE[hash as usize % AVATAR_PALETTE.len()])
}

/// Read the active tokens from any context.
pub fn tokens(cx: &App) -> Tokens {
    *cx.global::<Tokens>()
}

pub fn init(cx: &mut App) {
    let t = Tokens::islands_dark();
    cx.set_global(t);

    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    theme.font_family = t.font_ui.into();
    theme.mono_font_family = t.font_mono.into();
    theme.font_size = px(13.);
    theme.radius = px(6.);
    theme.radius_lg = t.radius;
    theme.shadow = false;

    let c = &mut theme.colors;
    c.background = t.window_bg;
    c.foreground = t.text;
    c.muted = t.island_bg_hover;
    c.muted_foreground = t.text_muted;
    c.border = t.separator;
    c.input = t.separator;
    c.ring = t.accent;
    c.selection = t.accent_bg;
    c.primary = t.accent;
    c.primary_hover = t.accent.opacity(0.9);
    c.primary_active = t.accent.opacity(0.8);
    c.primary_foreground = gpui_kit::white();
    c.accent = t.island_bg_hover;
    c.accent_foreground = t.text;
    c.popover = t.island_bg;
    c.popover_foreground = t.text;
    c.list = t.island_bg;
    c.list_hover = t.island_bg_hover;
    c.list_active = t.accent_bg;
    c.list_active_border = t.accent;
    c.table = t.island_bg;
    c.table_head = t.island_bg;
    c.table_head_foreground = t.text_muted;
    c.table_hover = t.island_bg_hover;
    c.table_active = t.accent_bg;
    c.table_active_border = t.accent;
    c.table_row_border = t.separator;
    c.sidebar = t.island_bg;
    c.sidebar_foreground = t.text;
    c.sidebar_border = t.island_bg;
    c.sidebar_accent = t.island_bg_hover;
    c.sidebar_accent_foreground = t.text;
    c.sidebar_primary = t.accent;
    c.tab_bar = t.island_bg;
    c.tab = t.island_bg;
    c.tab_active = t.island_bg_hover;
    c.tab_foreground = t.text_muted;
    c.tab_active_foreground = t.text;
    c.status_bar = t.island_bg;
    c.status_bar_border = t.island_bg;
    c.success = t.success;
    c.warning = t.warning;
    c.danger = t.danger;
    c.scrollbar = t.island_bg;
}
