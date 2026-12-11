//! Islands Dark and Islands Light themes: every color and size token lives here.
//! Colors are approximated by eye (`IntelliJ` "Islands" style); no `JetBrains` assets are used.

#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use crate::settings::{AccentPref, AppSettings, ThemePref};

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
    /// The custom-hotbar star.
    pub silver: Hsla,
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
            silver: rgb(0x00c0_c4cc).into(),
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

    pub fn islands_light() -> Self {
        Self {
            window_bg: rgb(0x00e7_e9ed).into(),
            island_bg: rgb(0x00f7_f8fa).into(),
            island_bg_hover: rgb(0x00eb_ecf0).into(),
            separator: rgb(0x00dc_dee3).into(),
            text: rgb(0x001e_1f22).into(),
            text_muted: rgb(0x006c_707e).into(),
            accent: rgb(0x0035_74f0).into(),
            accent_bg: rgba(0x3574_f02e).into(),
            success: rgb(0x0020_8a3c).into(),
            warning: rgb(0x00c2_7d04).into(),
            silver: rgb(0x008a_909c).into(),
            danger: rgb(0x00db_3b4b).into(),
            ansi: [
                0x001e_1f22,
                0x00c4_323f,
                0x0020_8a3c,
                0x009e_6a03,
                0x0035_74f0,
                0x009b_3fd1,
                0x000e_7c8c,
                0x008c_8f98,
                0x0081_8594,
                0x00e5_5765,
                0x003b_a55c,
                0x00c2_8a0b,
                0x0054_8af7,
                0x00b4_66e0,
                0x0022_a0b0,
                0x00c9_ccd3,
            ]
            .map(|c| rgb(c).into()),
            ..Self::islands_dark()
        }
    }

    /// These tokens with `accent` as the accent color.
    pub fn with_accent(mut self, accent: AccentPref, dark: bool) -> Self {
        let rgb = accent.rgb();
        self.accent = gpui_kit::rgb(rgb).into();
        let alpha = if dark { 0x40 } else { 0x2e };
        self.accent_bg = rgba((rgb << 8) | alpha).into();
        self
    }

    /// The tokens for `mode`.
    pub fn for_mode(mode: ThemeMode) -> Self {
        if mode.is_dark() {
            Self::islands_dark()
        } else {
            Self::islands_light()
        }
    }
}

/// Avatar colors for contexts; picked by a stable hash of the context name.
pub const AVATAR_PALETTE: [u32; 8] = [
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

/// `#rgb` or `#rrggbb` (the `#` optional) as a colour.
pub fn parse_hex_color(text: &str) -> Option<Rgba> {
    let hex = text.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = match hex.len() {
        3 => hex.chars().try_fold(0_u32, |acc, c| {
            let d = c.to_digit(16)?;
            Some((acc << 8) | (d << 4) | d)
        })?,
        6 => u32::from_str_radix(hex, 16).ok()?,
        _ => return None,
    };
    Some(rgb(value))
}

/// `color` as `#rrggbb`.
pub fn hex_color(color: u32) -> String {
    format!("#{:06x}", color & 0x00ff_ffff)
}

/// The initials and colour context `name`'s avatar shows: the user's
/// choice, else derived from the name.
pub fn avatar_look(name: &str, cx: &App) -> (String, Rgba) {
    let own = AppSettings::get(cx).context_avatars.get(name);
    let initials = own
        .and_then(|a| a.initials.clone())
        .unwrap_or_else(|| super::hotbar::initials(name));
    let color = own
        .and_then(|a| a.color.as_deref())
        .and_then(parse_hex_color)
        .unwrap_or_else(|| avatar_color(name));
    (initials, color)
}

/// Read the active tokens from any context.
pub fn tokens(cx: &App) -> Tokens {
    *cx.global::<Tokens>()
}

/// Size of icon-only buttons (dock, page bar, sidebar, dialogs): a step
/// above the small text buttons beside them, so the icons read clearly.
pub const ICON_BUTTON: gpui_kit::component::Size = gpui_kit::component::Size::Medium;

/// Base UI and monospace font sizes at 100% zoom; one rem at 100%.
pub const BASE_FONT: Pixels = px(13.);

/// `n` pixels at 100% zoom, as rems so it follows the zoom.
pub fn zpx(n: f32) -> Rems {
    rems(n / f32::from(BASE_FONT))
}

/// The current UI zoom (1.0 = 100%), for sizes kept in pixels.
pub fn zoom(cx: &App) -> f32 {
    f32::from(Theme::global(cx).font_size) / f32::from(BASE_FONT)
}

/// `n` pixels at 100% zoom as pixels (for APIs that take `Pixels`, e.g. a
/// dialog's width), capped to the window so a zoomed dialog never outgrows it.
pub fn dpx(n: f32, window: &Window, cx: &App) -> Pixels {
    (px(n) * zoom(cx)).min(window.viewport_size().width * 0.95)
}

/// Scale the UI to `zoom`: gpui-component's root sets the window's rem
/// size from the theme's font size, so text and rem-based sizes follow.
pub fn apply_zoom(zoom: f32, cx: &mut App) {
    let theme = Theme::global_mut(cx);
    theme.font_size = BASE_FONT * zoom;
    theme.mono_font_size = BASE_FONT * zoom;
    cx.refresh_windows();
}

/// Dark or light for `pref`, with `System` following `appearance`.
pub fn mode_for(pref: ThemePref, appearance: WindowAppearance) -> ThemeMode {
    match pref {
        ThemePref::Dark => ThemeMode::Dark,
        ThemePref::Light => ThemeMode::Light,
        ThemePref::System => appearance.into(),
    }
}

/// The mode the settings ask for. The window's appearance is preferred
/// over the app's: the latter can fail on Linux.
fn wanted_mode(window: Option<&Window>, cx: &App) -> ThemeMode {
    let pref = cx
        .try_global::<AppSettings>()
        .map_or_else(ThemePref::default, |s| s.value.theme);
    let appearance = window.map_or_else(|| cx.window_appearance(), Window::appearance);
    mode_for(pref, appearance)
}

/// The accent the settings ask for.
fn wanted_accent(cx: &App) -> AccentPref {
    cx.try_global::<AppSettings>()
        .map_or_else(AccentPref::default, |s| s.value.accent)
}

/// Install the theme the settings ask for, at startup.
pub fn init(cx: &mut App) {
    apply(wanted_mode(None, cx), cx);
}

/// Re-apply the theme if the settings or the system appearance now ask
/// for another mode (e.g. after a settings reload or an OS switch).
pub fn sync(window: Option<&Window>, cx: &mut App) {
    let mode = wanted_mode(window, cx);
    let accent = wanted_accent(cx);
    let current = tokens_accent(cx);
    if Theme::global(cx).mode != mode || current != Some(accent.rgb()) {
        apply(mode, cx);
        cx.refresh_windows();
    }
}

/// The accent (0xRRGGBB) the installed tokens carry, if tokens are set.
fn tokens_accent(cx: &App) -> Option<u32> {
    cx.try_global::<Tokens>().map(|t| {
        let c = t.accent.to_rgb();
        // Channels are in 0..=1, so the result fits in a byte.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        (ch(c.r) << 16) | (ch(c.g) << 8) | ch(c.b)
    })
}

/// Pick and save the accent color, applying it at once.
pub fn set_accent(pref: AccentPref, window: &Window, cx: &mut App) {
    AppSettings::update(cx, |s| s.accent = pref);
    apply(wanted_mode(Some(window), cx), cx);
    cx.refresh_windows();
}

/// Pick and save the theme preference, applying it at once.
pub fn set_theme(pref: ThemePref, window: &Window, cx: &mut App) {
    AppSettings::update(cx, |s| s.theme = pref);
    apply(wanted_mode(Some(window), cx), cx);
    cx.refresh_windows();
}

/// Switch everything to `mode`: our tokens, and gpui-component's theme
/// (which also picks the matching syntax highlighting) with our colors
/// laid over it.
fn apply(mode: ThemeMode, cx: &mut App) {
    let t = Tokens::for_mode(mode).with_accent(wanted_accent(cx), mode.is_dark());
    cx.set_global(t);

    Theme::change(mode, None, cx);
    let theme = Theme::global_mut(cx);
    theme.font_family = t.font_ui.into();
    theme.mono_font_family = t.font_mono.into();
    theme.font_size = BASE_FONT;
    theme.mono_font_size = BASE_FONT;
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

    if let Some(settings) = cx.try_global::<AppSettings>() {
        let zoom = crate::settings::clamp_zoom(settings.value.zoom);
        apply_zoom(zoom, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{hex_color, parse_hex_color, rgb};

    #[test]
    fn hex_colors_parse_and_format() {
        assert_eq!(parse_hex_color("#e06c6c"), Some(rgb(0x00e0_6c6c)));
        assert_eq!(parse_hex_color(" E06C6C "), Some(rgb(0x00e0_6c6c)));
        assert_eq!(parse_hex_color("#f80"), Some(rgb(0x00ff_8800)));
        assert_eq!(parse_hex_color("#e06c6"), None);
        assert_eq!(parse_hex_color("#gggggg"), None);
        assert_eq!(parse_hex_color("+12345"), None);
        assert_eq!(parse_hex_color(""), None);
        assert_eq!(hex_color(0x0035_74f0), "#3574f0");
    }
}
