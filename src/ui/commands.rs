//! Handlers for the app-wide actions in [`keymap`], attached to the shell's
//! root element, and the double-Shift gesture.

use std::time::Instant;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;

use super::keymap::{
    self, CloseDockTab, EditSidebarSections, FindAction, FocusFilter, FocusOtherPane, GotoKind,
    GotoObject, MoveTabToOtherPane, NextDockTab, OpenSettingsFile, PrevDockTab, ReloadSettings,
    SearchEverywhere, ShowContexts, ToggleDock, TogglePinned, ToggleReadOnly,
};
use super::palette::{self, Mode};
use super::sections_editor::Start;
use crate::app::AppShell;
use crate::settings::AppSettings;

/// `el` (the shell's root) with the app-wide actions and double-Shift.
pub fn bind(el: Div, cx: &Context<AppShell>) -> Div {
    el.key_context(keymap::ROOT_CONTEXT)
        .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, window, cx| {
            let enabled = AppSettings::get(cx).double_shift;
            if this.double_shift.modifiers(ev.modifiers, Instant::now()) && enabled {
                palette::open(this, Mode::All, window, cx);
            }
        }))
        .capture_key_down(cx.listener(|this, _: &KeyDownEvent, _, _| {
            this.double_shift.reset();
        }))
        .on_action(cx.listener(|this, _: &SearchEverywhere, window, cx| {
            palette::open(this, Mode::All, window, cx);
        }))
        .on_action(cx.listener(|this, _: &GotoKind, window, cx| {
            palette::open(this, Mode::Kinds, window, cx);
        }))
        .on_action(cx.listener(|this, _: &GotoObject, window, cx| {
            palette::open(this, Mode::Objects, window, cx);
        }))
        .on_action(cx.listener(|this, _: &FindAction, window, cx| {
            palette::open(this, Mode::Actions, window, cx);
        }))
        .on_action(cx.listener(|this, _: &ToggleDock, _, cx| {
            this.dock_open = !this.dock_open;
            this.persist_layout(cx);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &MoveTabToOtherPane, window, cx| {
            let tab = this.dock.current();
            this.move_dock_tab(tab, window, cx);
        }))
        .on_action(cx.listener(|this, _: &NextDockTab, window, cx| {
            this.cycle_dock_tab(1, window, cx);
        }))
        .on_action(cx.listener(|this, _: &PrevDockTab, window, cx| {
            this.cycle_dock_tab(-1, window, cx);
        }))
        .on_action(cx.listener(|this, _: &CloseDockTab, window, cx| {
            let tab = this.dock.current();
            this.close_dock_tab(tab, window, cx);
        }))
        .on_action(cx.listener(|this, _: &FocusOtherPane, window, cx| {
            let pane = this.dock.focused().other();
            this.focus_dock_pane(pane, window, cx);
        }))
        .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
            this.search.update(cx, |s, cx| s.focus(window, cx));
        }))
        .on_action(cx.listener(|_, _: &OpenSettingsFile, window, cx| {
            open_settings_file(window, cx);
        }))
        .on_action(cx.listener(|this, _: &ReloadSettings, window, cx| {
            this.reload_settings(window, cx);
        }))
        .on_action(cx.listener(|this, _: &ToggleReadOnly, window, cx| {
            if let Some(context) = this.active_context.clone() {
                this.toggle_read_only(&context, window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &ShowContexts, _, cx| {
            this.open_clusters(cx);
        }))
        .on_action(cx.listener(|_, _: &EditSidebarSections, window, cx| {
            AppShell::open_sections_editor(Start::All, window, cx);
        }))
        .on_action(cx.listener(|this, _: &TogglePinned, window, cx| {
            if let Some(context) = this.active_context.clone() {
                AppShell::toggle_pinned(&context, window, cx);
            }
        }))
}

/// Open settings.toml in the system's editor, writing the defaults first
/// if there is no file yet.
fn open_settings_file(window: &mut Window, cx: &mut App) {
    let settings = cx.global::<AppSettings>();
    let Some(path) = settings.path() else {
        window.push_notification(
            Notification::error("The home directory is unknown").title("No settings file"),
            cx,
        );
        return;
    };
    if !path.exists()
        && let Err(e) = settings.save()
    {
        window.push_notification(
            Notification::error(format!("{e:#}")).title("Cannot write settings"),
            cx,
        );
        return;
    }
    cx.open_with_system(&path);
}

impl AppShell {
    /// Show the focused dock pane's tab `delta` places along.
    fn cycle_dock_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.dock_tabs();
        self.dock.cycle(&all, delta);
        let tab = self.dock.current();
        self.show_dock_tab(tab, window, cx);
    }

    /// Re-read settings.toml and apply the layout; keymap changes need a
    /// restart (gpui-component's own bindings cannot be re-applied).
    fn reload_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let before = cx.global::<AppSettings>().value.keymap.clone();
        if let Err(e) = cx.global_mut::<AppSettings>().reload() {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Cannot reload settings"),
                cx,
            );
            return;
        }
        let s = AppSettings::get(cx).clone();
        self.dock_open = s.layout.dock_open;
        self.nav_collapsed = s.layout.nav_collapsed.iter().map(Into::into).collect();
        self.compile_sections(window, cx);
        let resize =
            |state: &Entity<_>, ix: usize, size: f32, window: &mut Window, cx: &mut App| {
                state.update(
                    cx,
                    |st: &mut gpui_kit::component::resizable::ResizableState, cx| {
                        st.resize_panel(ix, px(size), window, cx);
                    },
                );
            };
        resize(&self.sidebar_split, 0, s.layout.sidebar_width, window, cx);
        resize(&self.dock_split, 1, s.layout.dock_height, window, cx);
        if let Some(w) = s.layout.dock_right_width {
            resize(&self.dock_panes, 1, w, window, cx);
        }
        let msg = if s.keymap == before {
            "Settings reloaded".to_owned()
        } else {
            "Settings reloaded; keymap changes apply after a restart".to_owned()
        };
        window.push_notification(Notification::success(msg), cx);
        cx.notify();
    }
}
