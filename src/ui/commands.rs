//! Handlers for the app-wide actions in [`keymap`], attached to the shell's
//! root element, and the double-Shift gesture.

use std::time::Instant;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;

use super::keymap::{
    self, CloseDockTab, CloseSplit, EditSidebarSections, FindAction, FocusFilter, FocusOtherPane,
    GotoKind, GotoObject, MoveTabToOtherPane, NextDockTab, OpenSettings, OpenSettingsFile,
    PrevDockTab, ReloadSettings, SearchEverywhere, ShowContexts, SplitRight, ToggleDock,
    TogglePinned, ToggleReadOnly, ZoomIn, ZoomOut, ZoomReset,
};
use super::palette::{self, Mode};
use super::sections_editor::Start;
use super::theme;
use crate::app::AppShell;
use crate::settings::{AppSettings, clamp_zoom};

/// How much one zoom step (key press or wheel notch) changes the zoom.
const ZOOM_STEP: f32 = 0.1;
/// Pixels of precise (trackpad) scrolling per zoom step.
const PIXELS_PER_STEP: f32 = 50.;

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
        .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
            this.open_split(None, window, cx);
        }))
        .on_action(cx.listener(|this, _: &CloseSplit, window, cx| {
            this.close_split(window, cx);
        }))
        .on_action(cx.listener(|this, _: &ShowContexts, window, cx| {
            this.open_clusters(window, cx);
        }))
        .on_action(cx.listener(|_, _: &OpenSettings, window, cx| {
            AppShell::open_settings(window, cx);
        }))
        .on_action(cx.listener(|this, _: &EditSidebarSections, window, cx| {
            this.open_sections_editor(Start::All, window, cx);
        }))
        .on_action(cx.listener(|this, _: &TogglePinned, window, cx| {
            if let Some(context) = this.active_context.clone() {
                AppShell::toggle_pinned(&context, window, cx);
            }
        }))
        .on_action(|_: &ZoomIn, _, cx| step_zoom(1., cx))
        .on_action(|_: &ZoomOut, _, cx| step_zoom(-1., cx))
        .on_action(|_: &ZoomReset, _, cx| set_zoom(1., true, cx))
        .on_pinch(|ev, _, cx| {
            let zoom = AppSettings::get(cx).zoom * (1. + ev.delta);
            let done = matches!(ev.phase, TouchPhase::Ended | TouchPhase::Cancelled);
            set_zoom(zoom, done, cx);
            cx.stop_propagation();
        })
}

/// Ctrl (Cmd on macOS) + wheel zooms. Caught in the capture phase so the
/// scroll view under the pointer does not scroll. Window-wide: the window's
/// root adds it once, however many panes it shows.
pub fn wheel_zoom_listener() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, (), window, _| {
            window.on_mouse_event(|ev: &ScrollEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && ev.modifiers.secondary(cx) {
                    wheel_zoom(ev, window, cx);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// Precise scrolling not yet turned into a zoom step.
#[derive(Default)]
struct WheelZoom(f32);

impl Global for WheelZoom {}

fn wheel_zoom(ev: &ScrollEvent, window: &Window, cx: &mut App) {
    // Up (away from the user) zooms in.
    let steps = if ev.delta.precise() {
        let pending = &mut cx.default_global::<WheelZoom>().0;
        *pending += f32::from(ev.delta.pixel_delta(window.line_height()).y) / PIXELS_PER_STEP;
        let whole = pending.trunc();
        *pending -= whole;
        whole
    } else {
        match ev.delta {
            ScrollDelta::Lines(d) => d.y.signum(),
            ScrollDelta::Pixels(_) => 0.,
        }
    };
    if steps != 0. {
        step_zoom(steps, cx);
    }
}

/// Zoom `steps` steps in (negative: out) from the current zoom.
pub fn step_zoom(steps: f32, cx: &mut App) {
    set_zoom(
        steps.mul_add(ZOOM_STEP, AppSettings::get(cx).zoom),
        true,
        cx,
    );
}

/// Zoom the UI to `zoom` (rounded to whole percents and clamped); `persist`
/// writes it to settings.toml, else it is kept in memory (mid-gesture).
pub fn set_zoom(zoom: f32, persist: bool, cx: &mut App) {
    let zoom = clamp_zoom((zoom * 100.).round() / 100.);
    if persist {
        AppSettings::update(cx, |s| s.zoom = zoom);
    } else {
        AppSettings::set(cx, |s| s.zoom = zoom);
    }
    theme::apply_zoom(zoom, cx);
}

/// Open settings.toml in the system's editor, writing the defaults first
/// if there is no file yet.
pub fn open_settings_file(window: &mut Window, cx: &mut App) {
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
        let all = self.dock_tabs(cx);
        self.dock.cycle(&all, delta);
        let tab = self.dock.current();
        self.show_dock_tab(tab, window, cx);
    }

    /// Re-read settings.toml and apply the layout; keymap changes need a
    /// restart (gpui-component's own bindings cannot be re-applied).
    pub fn reload_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let before = cx.global::<AppSettings>().value.keymap.clone();
        let tabs_before = cx.global::<AppSettings>().value.context_tabs.clone();
        if let Err(e) = cx.global_mut::<AppSettings>().reload() {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Cannot reload settings"),
                cx,
            );
            return;
        }
        let s = AppSettings::get(cx).clone();
        if s.context_tabs != tabs_before {
            self.reload_kubeconfig(window, cx);
        }
        theme::apply_zoom(clamp_zoom(s.zoom), cx);
        theme::sync(Some(window), cx);
        self.dock_open = s.layout.dock_open;
        self.nav_collapsed = s.layout.nav_collapsed.iter().map(Into::into).collect();
        self.sidebar_tab = s.layout.sidebar_tab;
        self.compile_sections(window, cx);
        self.compile_filters(window, cx);
        self.load_custom_namespaces(window, cx);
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
        resize(&self.drawer_split, 1, s.layout.drawer_width, window, cx);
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

#[cfg(test)]
mod tests {
    #![allow(
        clippy::future_not_send,
        clippy::too_many_lines,
        clippy::items_after_statements,
        clippy::semicolon_if_nothing_returned,
        clippy::redundant_closure_for_method_calls,
        clippy::default_trait_access,
        clippy::large_futures,
        clippy::needless_pass_by_ref_mut,
        clippy::doc_markdown
    )]
    use crate::backend::testutil as cluster;
    use crate::ui::keymap::{
        CloseDockTab, EditSidebarSections, FindAction, FocusFilter, FocusOtherPane, GotoKind,
        GotoObject, MoveTabToOtherPane, NextDockTab, PrevDockTab, ReloadSettings, SearchEverywhere,
        ShowContexts, ToggleDock, TogglePinned, ToggleReadOnly,
    };
    use crate::ui::testutil::{settle, shell_on_pod};

    #[gpui::test]
    fn zoom_by_keys_and_wheel(cx: &mut gpui::TestAppContext) {
        run_zoom(cx);
    }

    fn run_zoom(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, px};
        use gpui_kit::component::Theme;

        use crate::backend::clients::ClientPool;
        use crate::settings::AppSettings;
        use crate::ui::keymap::{ZoomIn, ZoomOut, ZoomReset};
        use crate::ui::testutil;

        cx.executor().allow_parking();
        cx.update(|cx| {
            testutil::init(cx, ClientPool::default(), testutil::settings_dir("zoom"));
        });
        let (window, _app) = testutil::open_app(cx);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let zoom = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                let font = f32::from(Theme::global(cx).font_size);
                (AppSettings::get(cx).zoom, font)
            })
        };
        let close = |(z, font): (f32, f32), want: f32| {
            assert!((z - want).abs() < 1e-4, "zoom {z}, want {want}");
            assert!((font / 13. - want).abs() < 1e-4, "font {font}");
        };
        close(zoom(&mut vcx), 1.0);

        vcx.dispatch_action(ZoomIn);
        vcx.dispatch_action(ZoomIn);
        close(zoom(&mut vcx), 1.2);
        vcx.dispatch_action(ZoomOut);
        close(zoom(&mut vcx), 1.1);
        // Persisted.
        let saved = vcx.update(|_, cx| {
            AppSettings::load(
                cx.global::<AppSettings>()
                    .path()
                    .and_then(|p| p.parent().map(Into::into)),
            )
            .value
            .zoom
        });
        assert!((saved - 1.1).abs() < 1e-4);
        vcx.dispatch_action(ZoomReset);
        close(zoom(&mut vcx), 1.0);
        for _ in 0..40 {
            vcx.dispatch_action(ZoomOut);
        }
        close(zoom(&mut vcx), crate::settings::ZOOM_RANGE.0);
        vcx.dispatch_action(ZoomReset);

        // Ctrl + wheel: a notch up zooms in, down zooms out; a plain wheel
        // does not zoom.
        let wheel = |vcx: &mut gpui::VisualTestContext, y: f32, modifiers: Modifiers| {
            vcx.simulate_event(ScrollEvent {
                position: point(px(700.), px(400.)),
                delta: ScrollDelta::Lines(point(0., y)),
                modifiers,
                ..Default::default()
            });
            vcx.run_until_parked();
        };
        let secondary = vcx.update(|_, cx| Modifiers::secondary_key(cx));
        wheel(&mut vcx, 1., secondary);
        close(zoom(&mut vcx), 1.1);
        wheel(&mut vcx, -1., secondary);
        wheel(&mut vcx, -1., secondary);
        close(zoom(&mut vcx), 0.9);
        wheel(&mut vcx, -1., Modifiers::none());
        close(zoom(&mut vcx), 0.9);
        // A trackpad's small precise deltas add up to one step.
        for _ in 0..5 {
            vcx.simulate_event(ScrollEvent {
                position: point(px(700.), px(400.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(PIXELS))),
                modifiers: secondary,
                ..Default::default()
            });
        }
        vcx.run_until_parked();
        close(zoom(&mut vcx), 1.0);

        // The default keystrokes.
        let m = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        vcx.simulate_keystrokes(&format!("{m}-="));
        close(zoom(&mut vcx), 1.1);
        vcx.simulate_keystrokes(&format!("{m}-- {m}--"));
        close(zoom(&mut vcx), 0.9);
        vcx.simulate_keystrokes(&format!("{m}-0"));
        close(zoom(&mut vcx), 1.0);
    }

    const PIXELS: f32 = super::PIXELS_PER_STEP / 5. + 0.1;

    // The scenario is a plain fn: `#[gpui::test]` overflows rustc's stack on
    // long bodies.
    #[gpui::test]
    async fn keyboard_actions_and_confirmation_dialogs(cx: &mut gpui::TestAppContext) {
        run_actions(cx).await;
    }

    async fn run_actions(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, uid)) =
            shell_on_pod(cx, "commands", "cmd-pod", "echo hi; sleep 3600").await
        else {
            return;
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_logs(&uid, None, false, window, cx);
            shell.open_shell(&uid, None, window, cx);
            shell.open_terminal(window, cx);
            shell.yaml_edit(window, cx);
        });
        settle(&mut vcx, 2000).await;

        vcx.dispatch_action(ToggleDock);
        vcx.dispatch_action(ToggleDock);
        vcx.dispatch_action(NextDockTab);
        vcx.dispatch_action(PrevDockTab);
        vcx.dispatch_action(MoveTabToOtherPane);
        vcx.dispatch_action(FocusOtherPane);
        vcx.dispatch_action(FocusFilter);
        vcx.dispatch_action(CloseDockTab);
        vcx.dispatch_action(ReloadSettings);
        vcx.dispatch_action(TogglePinned);
        vcx.dispatch_action(ToggleReadOnly);
        vcx.dispatch_action(ToggleReadOnly);
        vcx.dispatch_action(SearchEverywhere);
        settle(&mut vcx, 300).await;
        vcx.dispatch_action(GotoKind);
        settle(&mut vcx, 300).await;
        vcx.dispatch_action(GotoObject);
        settle(&mut vcx, 300).await;
        vcx.dispatch_action(FindAction);
        settle(&mut vcx, 300).await;
        vcx.dispatch_action(EditSidebarSections);
        settle(&mut vcx, 300).await;
        vcx.dispatch_action(ShowContexts);
        settle(&mut vcx, 500).await;

        // Dialogs of the actions on the selected pod and on workloads and nodes.
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_port_forward(window, cx);
            shell.confirm_delete(window, cx);
        });
        settle(&mut vcx, 500).await;
        for nav in [
            "Deployments",
            "StatefulSets",
            "DaemonSets",
            "Nodes",
            "Namespaces",
        ] {
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.select_nav(nav.into(), nav.into(), window, cx);
            });
            settle(&mut vcx, 1500).await;
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.view.select_all(cx);
                shell.confirm_restart(window, cx);
                shell.confirm_scale(window, cx);
                shell.confirm_cordon(true, window, cx);
                shell.confirm_cordon(false, window, cx);
                shell.confirm_drain(window, cx);
                shell.confirm_delete(window, cx);
                shell.copy_selection(true, cx);
                shell.copy_selection(false, cx);
            });
            settle(&mut vcx, 300).await;
        }
        let _ = cluster::CONTEXT;
    }

    #[gpui::test]
    async fn confirmed_actions_change_the_cluster(cx: &mut gpui::TestAppContext) {
        confirm_actions(cx).await;
    }

    async fn confirm_actions(cx: &mut gpui::TestAppContext) {
        use k8s_openapi::api::apps::v1::Deployment;
        use k8s_openapi::api::core::v1::{Node, Pod};
        use serde_json::json;
        let Some((mut vcx, app, _uid)) =
            shell_on_pod(cx, "confirm", "confirm-pod", "sleep 3600").await
        else {
            return;
        };
        let client = cluster::block_on(cluster::client()).unwrap();
        cluster::block_on(cluster::create_json(
            &client,
            json!({
                "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "confirm-dep"},
                "spec": {"replicas": 0, "selector": {"matchLabels": {"app": "c"}},
                    "template": {"metadata": {"labels": {"app": "c"}},
                        "spec": {"containers": [{"name": "c", "image": "busybox:1.36", "command": ["sleep", "3600"]}]}}}
            }),
        ));
        cluster::block_on(cluster::create_json(
            &client,
            json!({
                "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "confirm-del"},
                "spec": {"containers": [{"name": "c", "image": "busybox:1.36", "command": ["sleep", "3600"]}]}
            }),
        ));

        // Pick one object on a page, open an action's dialog and confirm it.
        async fn pick(
            vcx: &mut gpui::VisualTestContext,
            app: &gpui::Entity<crate::app::AppShell>,
            nav: &str,
            ns: &str,
            name: &str,
        ) {
            app.update_in(vcx, |shell, window, cx| {
                shell.select_nav(nav.into(), nav.into(), window, cx)
            });
            for _ in 0..40 {
                let found = app.update_in(vcx, |shell, _, cx| {
                    let uid = shell.view.find_uid(ns, name, cx)?;
                    shell.view.select_uid(&uid, cx);
                    Some(())
                });
                if found.is_some() {
                    break;
                }
                settle(vcx, 500).await;
            }
        }

        pick(&mut vcx, &app, "Deployments", "default", "confirm-dep").await;
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.confirm_restart(window, cx)
        });
        settle(&mut vcx, 500).await;
        vcx.simulate_keystrokes("enter");
        settle(&mut vcx, 2000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.confirm_scale(window, cx)
        });
        settle(&mut vcx, 500).await;
        vcx.simulate_keystrokes("enter");
        settle(&mut vcx, 2000).await;
        let dep = cluster::block_on(
            kube::Api::<Deployment>::namespaced(client.clone(), "default").get("confirm-dep"),
        )
        .unwrap();
        let annotations = dep
            .spec
            .template
            .metadata
            .and_then(|m| m.annotations)
            .unwrap_or_default();
        assert!(
            annotations.contains_key("kubectl.kubernetes.io/restartedAt"),
            "{annotations:?}"
        );

        pick(&mut vcx, &app, "Pods", "default", "confirm-del").await;
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.confirm_delete(window, cx)
        });
        settle(&mut vcx, 500).await;
        vcx.simulate_keystrokes("enter");
        settle(&mut vcx, 3000).await;
        let gone = cluster::block_on(
            kube::Api::<Pod>::namespaced(client.clone(), "default").get_opt("confirm-del"),
        )
        .unwrap();
        assert!(
            gone.is_none_or(|p| p.metadata.deletion_timestamp.is_some()),
            "pod deleted"
        );

        // Cordon and uncordon the node through the dialogs.
        let node = cluster::block_on(cluster::server_node(&client));
        pick(&mut vcx, &app, "Nodes", "", &node).await;
        for on in [true, false] {
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.confirm_cordon(on, window, cx)
            });
            settle(&mut vcx, 500).await;
            vcx.simulate_keystrokes("enter");
            settle(&mut vcx, 1500).await;
        }
        let n = cluster::block_on(kube::Api::<Node>::all(client).get(&node)).unwrap();
        assert_ne!(
            n.spec.unwrap().unschedulable,
            Some(true),
            "uncordoned again"
        );
    }
}
