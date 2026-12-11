//! The dialog naming a new custom hotbar, or renaming one, opened from the
//! hotbar switcher.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;

use super::theme::dpx;
use crate::app::AppShell;
use crate::settings::{AppSettings, Settings};

impl AppShell {
    /// Ask for a hotbar name: renames `existing`, or makes a new hotbar
    /// (and shows it) when that is `None`.
    pub fn ask_hotbar_name(existing: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Hotbar name");
            if let Some(name) = &existing {
                s.set_value(name.clone(), window, cx);
            }
            s
        });
        let first = std::cell::Cell::new(true);
        let title = if existing.is_some() {
            "Rename hotbar"
        } else {
            "New hotbar"
        };
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let (input, existing) = (input.clone(), existing.clone());
            let field = input.clone();
            dialog
                .title(title)
                .w(dpx(360., window, cx))
                .child(Input::new(&field))
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new().child(Button::new("ok").primary().label("Save")),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let name = input.read(cx).value().trim().to_owned();
                    let taken = AppSettings::get(cx)
                        .custom_hotbars
                        .iter()
                        .any(|h| h.name == name && existing.as_deref() != Some(&name));
                    if name.is_empty() || taken {
                        window.push_notification(
                            Notification::error("Give the hotbar a name no other hotbar has."),
                            cx,
                        );
                        return false;
                    }
                    let existing = existing.clone();
                    if let Err(e) =
                        AppSettings::edit_hotbars(cx, move |s: &mut Settings| match &existing {
                            Some(old) => {
                                s.rename_hotbar(old, &name);
                            }
                            None => {
                                if s.add_hotbar(&name) {
                                    s.active_hotbar = Some(name.clone());
                                }
                            }
                        })
                    {
                        window.push_notification(
                            Notification::error(format!("{e:#}")).title("Hotbars not saved"),
                            cx,
                        );
                    }
                    window.refresh();
                    true
                })
        });
    }
}
