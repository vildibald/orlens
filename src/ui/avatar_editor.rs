//! The dialog choosing a context avatar's initials and colour, opened from
//! the context's right-click menu.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
#[allow(unused_imports)]
use gpui_kit::component::{Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::hotbar::initials;
use super::theme::{AVATAR_PALETTE, avatar_color, dpx, hex_color, parse_hex_color, tokens, zpx};
use crate::app::AppShell;
use crate::settings::{AppSettings, ContextAvatar};

/// Most letters an avatar shows.
pub const MAX_INITIALS: usize = 3;

impl AppShell {
    /// Ask for `context`'s avatar initials and colour, and save them.
    pub fn edit_context_avatar(context: String, window: &mut Window, cx: &mut Context<Self>) {
        let own = AppSettings::get(cx)
            .context_avatars
            .get(&context)
            .cloned()
            .unwrap_or_default();
        let default_initials = initials(&context);
        let default_color = avatar_color(&context);
        let letters = field(own.initials.clone(), default_initials.clone(), window, cx);
        let hex = field(own.color.clone(), hex_of(default_color), window, cx);
        let start: Hsla = own
            .color
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(default_color)
            .into();
        let picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(start));
        // The preview and the Save button follow what is typed; the picker
        // and the colour field follow each other.
        let picker_follows = picker.clone();
        let hex_follows = hex.clone();
        let subs = [
            cx.subscribe_in(&letters, window, |_, _, ev: &InputEvent, window, _| {
                if matches!(ev, InputEvent::Change) {
                    window.refresh();
                }
            }),
            cx.subscribe_in(&hex, window, move |_, hex, ev: &InputEvent, window, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                if let Some(c) = parse_hex_color(&hex.read(cx).value()) {
                    picker_follows.update(cx, |p, cx| p.set_value(c, window, cx));
                }
                window.refresh();
            }),
            cx.subscribe_in(
                &picker,
                window,
                move |_, _, ev: &ColorPickerEvent, window, cx| {
                    let ColorPickerEvent::Change(Some(c)) = ev else {
                        return;
                    };
                    let text = hex_of(c.to_rgb());
                    hex_follows.update(cx, |s, cx| s.set_value(text, window, cx));
                    window.refresh();
                },
            ),
        ];
        let first = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            let _ = &subs;
            if first.replace(false) {
                letters.focus_handle(cx).focus(window, cx);
            }
            let typed = typed_avatar(&letters, &hex, cx);
            let valid = typed.is_some();
            let (letters, hex, context) = (letters.clone(), hex.clone(), context.clone());
            let colors = Colors {
                hex: &hex,
                picker: &picker,
                default: default_color,
            };
            dialog
                .title(format!("Initials and color of {context}"))
                .w(dpx(420., window, cx))
                .child(body(&letters, &colors, &default_initials, cx))
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new()
                                .child(Button::new("ok").primary().label("Save").disabled(!valid)),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let Some(avatar) = typed_avatar(&letters, &hex, cx) else {
                        return false;
                    };
                    if let Err(e) = AppSettings::set_avatar(cx, &context, avatar) {
                        window.push_notification(
                            Notification::error(format!("{e:#}")).title("Avatar not saved"),
                            cx,
                        );
                    }
                    window.refresh();
                    true
                })
        });
    }
}

/// A text field holding `value`, showing `placeholder` when blank.
fn field(
    value: Option<String>,
    placeholder: String,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder(placeholder);
        if let Some(v) = value {
            s.set_value(v, window, cx);
        }
        s
    })
}

/// The avatar as typed; `None` while the colour is not one.
fn typed_avatar(
    letters: &Entity<InputState>,
    hex: &Entity<InputState>,
    cx: &App,
) -> Option<ContextAvatar> {
    avatar_from(&letters.read(cx).value(), &hex.read(cx).value())
}

/// The avatar of typed `letters` and `hex` (blank ones unset; letters
/// trimmed to [`MAX_INITIALS`], the colour made `#rrggbb`); `None` if
/// `hex` is not a colour.
fn avatar_from(letters: &str, hex: &str) -> Option<ContextAvatar> {
    let letters: String = letters.trim().chars().take(MAX_INITIALS).collect();
    let color = if hex.trim().is_empty() {
        None
    } else {
        Some(hex_of(parse_hex_color(hex)?))
    };
    Some(ContextAvatar {
        initials: (!letters.is_empty()).then_some(letters),
        color,
    })
}

/// `color` as `#rrggbb`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Clamped to 0..=255.
fn hex_of(color: Rgba) -> String {
    let byte = |v: f32| u32::from((v.clamp(0., 1.) * 255.).round() as u8);
    hex_color((byte(color.r) << 16) | (byte(color.g) << 8) | byte(color.b))
}

/// The colour field, the picker that follows it, and the colour a blank
/// field stands for.
struct Colors<'a> {
    hex: &'a Entity<InputState>,
    picker: &'a Entity<ColorPickerState>,
    default: Rgba,
}

/// Preview, initials field, colour swatches, field and picker, and a way
/// back to the defaults.
fn body(
    letters: &Entity<InputState>,
    colors: &Colors<'_>,
    default_initials: &str,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let (hex, default_color) = (colors.hex, colors.default);
    let typed_letters = letters.read(cx).value().trim().to_owned();
    let typed_hex = hex.read(cx).value().to_string();
    let parsed = parse_hex_color(&typed_hex);
    let bad_hex = !typed_hex.trim().is_empty() && parsed.is_none();
    let color = parsed.unwrap_or(default_color);
    let shown: String = if typed_letters.is_empty() {
        default_initials.to_owned()
    } else {
        typed_letters.chars().take(MAX_INITIALS).collect()
    };
    let label = |text: &'static str| {
        div()
            .w(zpx(64.))
            .flex_shrink_0()
            .text_color(t.text_muted)
            .child(text)
    };
    let swatches = swatches(hex, colors.picker, color, cx);
    let featured: Vec<Hsla> = AVATAR_PALETTE.iter().map(|&v| rgb(v).into()).collect();
    let (reset_letters, reset_hex, reset_picker) =
        (letters.clone(), hex.clone(), colors.picker.clone());
    v_flex()
        .gap_3()
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .child(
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
                        .child(shown),
                )
                .child(
                    div()
                        .text_size(zpx(12.))
                        .text_color(t.text_muted)
                        .child("Leave a field blank to use the default."),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(label("Initials"))
                .child(div().flex_1().child(Input::new(letters))),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(label("Color"))
                .child(div().flex_1().child(swatches)),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(label(""))
                .child(div().flex_1().child(Input::new(hex)))
                .child(
                    ColorPicker::new(colors.picker)
                        .featured_colors(featured)
                        .anchor(Anchor::TopRight)
                        .accessibility_label("Pick a color"),
                ),
        )
        .when(bad_hex, |d| {
            d.child(
                div()
                    .text_size(zpx(12.))
                    .text_color(t.danger)
                    .child("Not a color: use #rrggbb or #rgb."),
            )
        })
        .child(
            h_flex().child(
                Button::new("avatar-defaults")
                    .outline()
                    .small()
                    .label("Use defaults")
                    .on_click(move |_, window, cx| {
                        reset_letters.update(cx, |s, cx| s.set_value("", window, cx));
                        reset_hex.update(cx, |s, cx| s.set_value("", window, cx));
                        reset_picker.update(cx, |p, cx| p.set_value(default_color, window, cx));
                        window.refresh();
                    }),
            ),
        )
}

/// The palette's colours as round swatches, `current` ringed; a click
/// types the colour into `hex` and shows it in `picker`.
fn swatches(
    hex: &Entity<InputState>,
    picker: &Entity<ColorPickerState>,
    current: Rgba,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    h_flex()
        .gap_1p5()
        .flex_wrap()
        .children(AVATAR_PALETTE.into_iter().enumerate().map(|(i, value)| {
            let (hex, picker) = (hex.clone(), picker.clone());
            div()
                .id(("avatar-color", i))
                .size(zpx(20.))
                .rounded_full()
                .border_2()
                .border_color(if rgb(value) == current {
                    t.text
                } else {
                    gpui_kit::transparent_black()
                })
                .p(px(2.))
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    hex.update(cx, |s, cx| s.set_value(hex_color(value), window, cx));
                    picker.update(cx, |p, cx| p.set_value(rgb(value), window, cx));
                    window.refresh();
                })
                .child(div().size_full().rounded_full().bg(rgb(value)))
        }))
}

#[cfg(test)]
mod tests {
    use super::{AppShell, ContextAvatar, avatar_from, hex_of};
    use gpui_kit::rgb;

    #[test]
    fn typed_values_become_an_avatar() {
        assert_eq!(avatar_from("  ", ""), Some(ContextAvatar::default()));
        assert_eq!(
            avatar_from(" prod ", "E06C6C"),
            Some(ContextAvatar {
                initials: Some("pro".into()),
                color: Some("#e06c6c".into()),
            })
        );
        assert_eq!(
            avatar_from("P", "#f80").unwrap().color.as_deref(),
            Some("#ff8800")
        );
        assert_eq!(avatar_from("P", "nope"), None);
    }

    #[test]
    fn colors_print_as_hex() {
        assert_eq!(hex_of(rgb(0x0035_74f0)), "#3574f0");
    }

    #[gpui::test]
    fn tab_choice_is_kept_and_avatars_can_be_edited(cx: &mut gpui::TestAppContext) {
        use gpui_kit::component::WindowExt as _;

        use crate::backend::ClientPool;
        use crate::settings::AppSettings;
        use crate::ui::{testutil, theme};

        cx.executor().allow_parking();
        let dir = testutil::settings_dir("avatar");
        std::fs::write(
            dir.join(crate::settings::FILE_NAME),
            format!(
                "context_tab = \"lab\"\n\n[[context_tabs]]\nname = \"lab\"\nfolder = \"{}\"\n",
                dir.display()
            ),
        )
        .unwrap();
        cx.update(|cx| testutil::init(cx, ClientPool::default(), dir.clone()));
        let (window, app) = testutil::open_app(cx);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let saved_tab = || AppSettings::load(Some(dir.clone())).value.context_tab;
        app.update_in(&mut vcx, |shell, window, cx| {
            // The last tab is shown again; picking another one is saved.
            assert_eq!(shell.contexts_list.tab.as_deref(), Some("lab"));
            shell.select_context_tab(None, window, cx);
            assert_eq!(saved_tab(), None);
            shell.select_context_tab(Some("lab".into()), window, cx);
            assert_eq!(saved_tab().as_deref(), Some("lab"));

            AppShell::edit_context_avatar("prod-eu".into(), window, cx);
            assert!(window.has_active_dialog(cx));
        });
        // The dialog, its picker included, renders.
        vcx.run_until_parked();
        app.update_in(&mut vcx, |_, window, cx| {
            assert!(window.has_active_dialog(cx));
            window.close_dialog(cx);
            assert_eq!(theme::avatar_look("prod-eu", cx).0, "PE");
            AppSettings::set_avatar(
                cx,
                "prod-eu",
                ContextAvatar {
                    initials: Some("P!".into()),
                    color: Some("#e06c6c".into()),
                },
            )
            .unwrap();
            assert_eq!(
                theme::avatar_look("prod-eu", cx),
                ("P!".to_owned(), rgb(0x00e0_6c6c))
            );
        });
        vcx.run_until_parked();
    }
}
