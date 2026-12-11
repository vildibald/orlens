//! The one check every cluster-changing action goes through: demo mode
//! and read-only contexts block delete, edit, scale, restart, cordon,
//! drain, port-forward and shells.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, Context, Window};

use crate::app::AppShell;
use crate::backend::store::demo;
use crate::settings::{AppSettings, Settings};

pub const DEMO: &str = "Not available in demo mode";
pub const READ_ONLY: &str = "This context is read-only";

/// Why changes to `context` are not allowed right now, if they aren't.
pub fn mutation_blocked(context: &str, cx: &App) -> Option<&'static str> {
    blocked(AppSettings::get(cx), demo::demo_pods().is_some(), context)
}

/// Refuse a change to `context` if it is blocked, saying why; returns
/// whether it was refused. Called when an action starts and again right
/// before it is sent, since the context may turn read-only meanwhile.
pub fn refuse(context: &str, window: &mut Window, cx: &mut App) -> bool {
    let Some(why) = mutation_blocked(context, cx) else {
        return false;
    };
    window.push_notification(Notification::warning(why), cx);
    true
}

/// Whether `context` is marked read-only (for hiding actions; use
/// [`mutation_blocked`] to refuse them).
pub fn is_read_only(context: Option<&str>, cx: &App) -> bool {
    context.is_some_and(|c| AppSettings::get(cx).is_read_only(c))
}

impl AppShell {
    /// Mark `context` read-only, or allow changes again, and say so.
    pub fn toggle_read_only(&self, context: &str, window: &mut Window, cx: &mut Context<Self>) {
        let on = !AppSettings::get(cx).is_read_only(context);
        let note = match AppSettings::set_read_only(cx, context, on) {
            Ok(()) if on => Notification::success(format!(
                "{context} is now read-only: nothing can be changed there."
            )),
            Ok(()) => Notification::info(format!("Changes to {context} are allowed again.")),
            Err(e) => Notification::error(format!("{e:#}")).title("Read-only setting not saved"),
        };
        window.push_notification(note, cx);
        // Editor tabs render on their own; update their Apply buttons.
        for tab in &self.yaml_edits {
            tab.view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Pin `context` to the hotbar, or unpin it.
    pub fn toggle_pinned(context: &str, window: &mut Window, cx: &mut Context<Self>) {
        let on = !AppSettings::get(cx).is_pinned(context);
        if let Err(e) = AppSettings::set_pinned(cx, context, on) {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Pinned contexts not saved"),
                cx,
            );
        }
        cx.notify();
    }

    /// Apply `change` to the hotbar settings, saving them; a failed save is
    /// reported.
    pub fn edit_hotbars(
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Settings),
    ) {
        if let Err(e) = AppSettings::edit_hotbars(cx, change) {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Hotbars not saved"),
                cx,
            );
        }
        cx.notify();
    }

    /// Add `context` to the selected custom hotbar, or remove it; with the
    /// default hotbar selected, say how to pick one.
    pub fn toggle_in_hotbar(context: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = AppSettings::get(cx).active_hotbar.clone() else {
            window.push_notification(
                Notification::info("Select a custom hotbar in the hotbar's switcher first."),
                cx,
            );
            return;
        };
        let on = !AppSettings::get(cx).in_hotbar(&name, context);
        Self::edit_hotbars(window, cx, |s| {
            s.set_in_hotbar(&name, context, on);
        });
    }

    /// Show custom hotbar `name`, or the default hotbar for `None`.
    pub fn select_hotbar(name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        Self::edit_hotbars(window, cx, |s| s.active_hotbar = name);
    }

    /// Move `context` to the slot of `target` in the hotbar shown: the
    /// selected custom hotbar, or else the default one.
    pub fn move_in_shown_hotbar(
        context: &str,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match AppSettings::get(cx).active_hotbar.clone() {
            Some(h) => Self::edit_hotbars(window, cx, |s| {
                s.move_in_hotbar(&h, context, target);
            }),
            None => Self::move_pinned(context, target, window, cx),
        }
    }

    /// Move pinned `context` to the hotbar slot of `target`.
    pub fn move_pinned(context: &str, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = AppSettings::move_pinned(cx, context, target) {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Pinned contexts not saved"),
                cx,
            );
        }
        cx.notify();
    }
}

fn blocked(settings: &Settings, demo: bool, context: &str) -> Option<&'static str> {
    if demo {
        Some(DEMO)
    } else if settings.is_read_only(context) {
        Some(READ_ONLY)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_reasons() {
        let mut s = Settings::default();
        assert_eq!(blocked(&s, false, "prod"), None);
        assert_eq!(blocked(&s, true, "prod"), Some(DEMO));
        s.set_read_only("prod", true);
        assert_eq!(blocked(&s, false, "prod"), Some(READ_ONLY));
        assert_eq!(blocked(&s, false, "dev"), None);
        assert_eq!(blocked(&s, true, "prod"), Some(DEMO));
    }
}
