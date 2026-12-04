//! The dialog asking for the password a context tab's list or fetch
//! command wants, then running what needed it again.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme::{dpx, tokens, zpx};
use crate::app::AppShell;
use crate::backend::Backend;
use crate::backend::context_tabs::SecretRequired;
use crate::settings::AppSettings;

/// What to run again once the password is known.
pub type Retry = Rc<dyn Fn(&mut AppShell, &mut Window, &mut Context<AppShell>)>;

impl AppShell {
    /// Ask for the password `req` wants, keep it for this session (or, if
    /// the user chooses, save it in settings), then run `retry`.
    pub fn ask_tab_secret(
        req: SecretRequired,
        retry: Retry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A dialog is open (another password request, say): say so instead.
        if window.has_active_dialog(cx) {
            window.push_notification(
                Notification::error(req.to_string()).title("Password needed"),
                cx,
            );
            return;
        }
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Password");
            s.set_masked(true, window, cx);
            s
        });
        let save = Rc::new(Cell::new(false));
        let first = Cell::new(true);
        let shell = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let (req, retry, input, save, shell) = (
                req.clone(),
                retry.clone(),
                input.clone(),
                save.clone(),
                shell.clone(),
            );
            dialog
                .title(format!(
                    "Password for the {} command of {}",
                    req.command.label(),
                    req.tab
                ))
                .w(dpx(480., window, cx))
                .child(body(&req, &input, &save, cx))
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new()
                                .child(Button::new("ok").primary().label("Continue")),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let password = input.read(cx).value().to_string();
                    if password.is_empty() {
                        return false;
                    }
                    use_secret(
                        &req,
                        password,
                        save.get(),
                        &shell,
                        retry.clone(),
                        window,
                        cx,
                    );
                    true
                })
        });
    }
}

/// What the command asked, the password field and whether to save it.
fn body(
    req: &SecretRequired,
    input: &Entity<InputState>,
    save: &Rc<Cell<bool>>,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let toggle = save.clone();
    v_flex()
        .gap_3()
        .when(req.rejected, |d| {
            d.child(
                div()
                    .text_color(t.danger)
                    .child("The password was not accepted."),
            )
        })
        .child(
            div()
                .text_color(t.text_muted)
                .child(format!("It asks: {}", req.prompt)),
        )
        .child(Input::new(input).mask_toggle())
        .child(
            Checkbox::new("tab-secret-save")
                .label("Save in settings")
                .checked(save.get())
                .on_click(move |checked, window, _| {
                    toggle.set(*checked);
                    window.refresh();
                }),
        )
        .child(
            div()
                .text_size(zpx(12.))
                .text_color(if save.get() { t.danger } else { t.text_muted })
                .child(
                    "A saved password is only base64-encoded in ~/.orlens/settings.toml, \
                     which is not encryption: anyone who can read that file can read the \
                     password. Unsaved, it is kept until orlens quits.",
                ),
        )
}

/// Use `password` for `req`'s command from now on (saving it in settings
/// if `save`), then run `retry`.
fn use_secret(
    req: &SecretRequired,
    password: String,
    save: bool,
    shell: &WeakEntity<AppShell>,
    retry: Retry,
    window: &mut Window,
    cx: &mut App,
) {
    if save
        && let Err(e) =
            AppSettings::set_tab_password(cx, &req.tab, req.command, Some(password.clone()))
    {
        window.push_notification(
            Notification::error(format!("{e:#}")).title("Password not saved"),
            cx,
        );
    }
    // Typed now, it is used now, whether saved or not.
    let (tab, command) = (req.tab.clone(), req.command);
    let tabs = AppSettings::get(cx).context_tabs.clone();
    let set = Backend::global(cx).request(async move |pool| {
        pool.set_session_secret(tab, command, Some(password)).await;
        if save {
            pool.set_tabs(tabs).await.map(Some)
        } else {
            Ok(None)
        }
    });
    shell
        .update(cx, |_, cx| {
            cx.spawn_in(window, async move |this, cx| {
                let res = set.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    match res {
                        Ok(Some(summary)) => this.on_kubeconfig_loaded(Ok(summary), window, cx),
                        Ok(None) => {}
                        Err(e) => this.on_kubeconfig_loaded(Err(e), window, cx),
                    }
                    retry(this, window, cx);
                    cx.notify();
                });
            })
            .detach();
        })
        .ok();
}
