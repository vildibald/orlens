//! "Settings" dialog: the customizations in one place. Every change applies
//! at once and is saved to settings.toml; the rest of the file (keymap,
//! Prometheus overrides) stays editable through "Open settings file".

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Icon, Selectable as _, WindowExt as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::ui::theme::ICON_BUTTON;

use super::commands::{open_settings_file, set_zoom, step_zoom};
use super::node_shells::{self, NodeShellChoice};
use super::sections_editor::Start;
use super::theme::{self, dpx, tokens, zpx};
use crate::app::AppShell;
use crate::settings::{AccentPref, AppSettings, ThemePref};

/// The theme choices, in the order they are shown.
const THEMES: [(ThemePref, &str, Option<IconName>); 3] = [
    (ThemePref::Light, "Light", Some(IconName::Sun)),
    (ThemePref::Dark, "Dark", Some(IconName::Moon)),
    (ThemePref::System, "System", None),
];

impl AppShell {
    pub fn open_settings(window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title("Settings")
                .w(dpx(560., window, cx))
                .child(body(&shell, cx))
                .footer(
                    DialogFooter::new().child(
                        DialogClose::new().child(Button::new("close").label("Close").primary()),
                    ),
                )
        });
    }
}

/// A titled group of rows.
fn group(title: &'static str, cx: &App) -> Div {
    let t = tokens(cx);
    v_flex().gap_2().child(
        div()
            .text_size(zpx(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_muted)
            .child(title.to_uppercase()),
    )
}

/// A label on the left, its control on the right.
fn row(label: &'static str, control: impl IntoElement) -> Div {
    h_flex()
        .justify_between()
        .items_center()
        .gap_4()
        .min_h(zpx(28.))
        .child(label)
        .child(control)
}

/// The Sidebar group: buttons opening the sections, filters and custom
/// namespaces editors.
fn sidebar_group(shell: &WeakEntity<AppShell>, cx: &App) -> Div {
    let (sections_shell, filters_shell) = (shell.clone(), shell.clone());
    let custom_ns_shell = shell.clone();
    group("Sidebar", cx)
        .child(row(
            "Sections of discovered resources",
            Button::new("settings-sections")
                .outline()
                .small()
                .label("Edit Sidebar Sections…")
                .on_click(move |_, window, cx| {
                    // One dialog at a time: this one makes way.
                    window.close_dialog(cx);
                    sections_shell
                        .update(cx, |this, cx| {
                            this.open_sections_editor(Start::All, window, cx);
                        })
                        .ok();
                }),
        ))
        .child(row(
            "Custom filters of objects",
            Button::new("settings-filters")
                .outline()
                .small()
                .label("Edit Custom Filters…")
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    filters_shell
                        .update(cx, |this, cx| {
                            let start = crate::ui::filters_editor::Start::All;
                            this.open_filters_editor(start, window, cx);
                        })
                        .ok();
                }),
        ))
        .child(row(
            "Custom namespaces (grouped by a label)",
            Button::new("settings-custom-namespaces")
                .outline()
                .small()
                .label("Edit Custom Namespaces…")
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    custom_ns_shell
                        .update(cx, |this, cx| {
                            this.open_custom_namespaces_editor(window, cx);
                        })
                        .ok();
                }),
        ))
}

fn body(shell: &WeakEntity<AppShell>, cx: &App) -> impl IntoElement {
    let double_shift = AppSettings::get(cx).double_shift;
    let t = tokens(cx);

    let node_shells_shell = shell.clone();
    let reload_shell = shell.clone();
    v_flex()
        .gap_5()
        .child(
            group("Appearance", cx)
                .child(row("Theme", theme_picker(cx)))
                .child(row("Accent", accent_picker(cx)))
                .child(row("Zoom", zoom_controls(cx))),
        )
        .child(
            group("Behavior", cx).child(row(
                "Double Shift opens Search Everywhere",
                Switch::new("settings-double-shift")
                    .checked(double_shift)
                    .on_click(|on, window, cx| {
                        AppSettings::update(cx, |s| s.double_shift = *on);
                        window.refresh();
                    }),
            )),
        )
        .child(sidebar_group(shell, cx))
        .child(
            group("Node Shell", cx)
                .child(row(
                    "What a node's Shell starts",
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(node_shells::placeholder_help(
                            "settings-node-shell-help",
                            cx,
                        ))
                        .child(default_node_shell(cx)),
                ))
                .child(row(
                    "Custom pods and local commands (e.g. ssh)",
                    Button::new("settings-node-shells")
                        .outline()
                        .small()
                        .label("Edit Node Shells…")
                        .on_click(move |_, window, cx| {
                            node_shells_shell
                                .update(cx, |_, cx| AppShell::open_node_shells_editor(window, cx))
                                .ok();
                        }),
                )),
        )
        .child(
            group("Settings file", cx)
                .child(
                    div().text_size(zpx(12.)).text_color(t.text_muted).child(
                        "Key bindings and Prometheus overrides are edited in settings.toml.",
                    ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("settings-open-file")
                                .outline()
                                .small()
                                .label("Open Settings File")
                                .on_click(|_, window, cx| open_settings_file(window, cx)),
                        )
                        .child(
                            Button::new("settings-reload")
                                .outline()
                                .small()
                                .label("Reload Settings")
                                .on_click(move |_, window, cx| {
                                    reload_shell
                                        .update(cx, |this, cx| this.reload_settings(window, cx))
                                        .ok();
                                }),
                        ),
                ),
        )
}

/// Light / Dark / System, the current one selected.
fn theme_picker(cx: &App) -> ButtonGroup {
    let pref = AppSettings::get(cx).theme;
    ButtonGroup::new("settings-theme")
        .outline()
        .small()
        .children(THEMES.iter().enumerate().map(|(i, (p, label, icon))| {
            let b = Button::new(("theme", i)).label(*label).selected(*p == pref);
            match icon {
                Some(icon) => b.icon(Icon::new(*icon)),
                None => b,
            }
        }))
        .on_click(|picked: &Vec<usize>, window, cx| {
            if let Some((p, ..)) = picked.first().and_then(|&i| THEMES.get(i)) {
                theme::set_theme(*p, window, cx);
            }
        })
}

/// Round color swatches, the current accent ringed.
fn accent_picker(cx: &App) -> impl IntoElement {
    let current = AppSettings::get(cx).accent;
    let t = tokens(cx);
    h_flex()
        .gap_1p5()
        .flex_wrap()
        .children(AccentPref::ALL.into_iter().enumerate().map(|(i, a)| {
            let selected = a == current;
            div()
                .id(("accent", i))
                .size(zpx(20.))
                .rounded_full()
                .border_2()
                .border_color(if selected {
                    t.text
                } else {
                    gpui_kit::transparent_black()
                })
                .p(px(2.))
                .cursor_pointer()
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(a.label()).build(window, cx)
                })
                .on_click(move |_, window, cx| theme::set_accent(a, window, cx))
                .child(div().size_full().rounded_full().bg(gpui_kit::rgb(a.rgb())))
        }))
}

/// The default node-shell pod or command, picked from a dropdown.
fn default_node_shell(cx: &App) -> impl IntoElement {
    let current = node_shells::choices(cx)
        .into_iter()
        .find_map(|(_, label, default)| default.then_some(label))
        .unwrap_or_else(|| node_shells::BUILTIN.into());
    Button::new("settings-node-shell-default")
        .outline()
        .small()
        .label(current)
        .dropdown_caret(true)
        .dropdown_menu_with_anchor(Anchor::TopRight, |mut menu, _, cx| {
            for (choice, label, default) in node_shells::choices(cx) {
                menu = menu.item(PopupMenuItem::new(label).checked(default).on_click(
                    move |_, window, cx| {
                        let mut settings = AppSettings::get(cx).node_shell.clone();
                        settings.default = match &choice {
                            NodeShellChoice::Builtin => None,
                            NodeShellChoice::Custom(name) => Some(name.clone()),
                        };
                        if let Err(e) = AppSettings::set_node_shell(cx, settings) {
                            window.push_notification(
                                Notification::error(format!("{e:#}"))
                                    .title("Default node shell not saved"),
                                cx,
                            );
                        }
                        window.refresh();
                    },
                ));
            }
            menu
        })
}

/// − 100% + Reset.
fn zoom_controls(cx: &App) -> Div {
    let zoom = AppSettings::get(cx).zoom;
    h_flex()
        .gap_1()
        .items_center()
        .child(
            Button::new("zoom-out")
                .outline()
                .with_size(ICON_BUTTON)
                .icon(Icon::new(IconName::Minus))
                .tooltip("Zoom Out")
                .on_click(move |_, _, cx| step_zoom(-1., cx)),
        )
        .child(
            div()
                .w(zpx(48.))
                .text_center()
                .child(format!("{:.0}%", zoom * 100.)),
        )
        .child(
            Button::new("zoom-in")
                .outline()
                .with_size(ICON_BUTTON)
                .icon(Icon::new(IconName::Plus))
                .tooltip("Zoom In")
                .on_click(move |_, _, cx| step_zoom(1., cx)),
        )
        .child(
            Button::new("zoom-reset")
                .ghost()
                .small()
                .label("Reset")
                .on_click(|_, _, cx| set_zoom(1., true, cx)),
        )
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::{Theme, ThemeMode, WindowExt};

    use crate::backend::clients::ClientPool;
    use crate::settings::{AppSettings, ThemePref};
    use crate::ui::keymap::OpenSettings;
    use crate::ui::testutil;
    use crate::ui::theme::{self, Tokens, tokens};

    #[gpui::test]
    fn settings_dialog_switches_theme(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            testutil::init(cx, ClientPool::default(), testutil::settings_dir("theme"));
        });
        let (window, _app) = testutil::open_app(cx);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let dark_bg = Tokens::islands_dark().window_bg;
        let light_bg = Tokens::islands_light().window_bg;
        assert_ne!(dark_bg, light_bg);
        vcx.update(|_, cx| assert_eq!(tokens(cx).window_bg, dark_bg));

        vcx.dispatch_action(OpenSettings);
        vcx.run_until_parked();
        assert!(vcx.update(WindowExt::has_active_dialog));

        // Zoom survives the switch: applying a theme resets the font size.
        vcx.update(|window, cx| {
            crate::ui::commands::set_zoom(1.1, true, cx);
            theme::set_theme(ThemePref::Light, window, cx);
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_eq!(tokens(cx).window_bg, light_bg);
            let theme = Theme::global(cx);
            assert_eq!(theme.mode, ThemeMode::Light);
            assert_eq!(theme.colors.background, light_bg);
            assert!((f32::from(theme.font_size) / 13. - 1.1).abs() < 1e-4);
            let saved = AppSettings::load(
                cx.global::<AppSettings>()
                    .path()
                    .and_then(|p| p.parent().map(Into::into)),
            );
            assert_eq!(saved.value.theme, ThemePref::Light);
        });

        // System follows the window's appearance.
        vcx.update(|window, cx| {
            theme::set_theme(ThemePref::System, window, cx);
            let want = theme::mode_for(ThemePref::System, window.appearance());
            assert_eq!(Theme::global(cx).mode, want);
            theme::set_theme(ThemePref::Dark, window, cx);
            assert_eq!(tokens(cx).window_bg, dark_bg);
        });
    }

    #[gpui::test]
    fn settings_dialog_switches_accent(cx: &mut gpui::TestAppContext) {
        use crate::settings::AccentPref;
        cx.executor().allow_parking();
        cx.update(|cx| {
            testutil::init(cx, ClientPool::default(), testutil::settings_dir("accent"));
        });
        let (window, _app) = testutil::open_app(cx);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            theme::set_accent(AccentPref::Purple, window, cx);
            let want: gpui::Hsla = gpui::rgb(0x0077_64d8).into();
            assert_eq!(tokens(cx).accent, want);
            assert_eq!(Theme::global(cx).colors.primary, want);
            let saved = AppSettings::load(
                cx.global::<AppSettings>()
                    .path()
                    .and_then(|p| p.parent().map(Into::into)),
            );
            assert_eq!(saved.value.accent, AccentPref::Purple);
        });
    }
}
