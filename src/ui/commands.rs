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
        let node =
            cluster::block_on(kube::Api::<Node>::all(client.clone()).list(&Default::default()))
                .unwrap()
                .items[0]
                .metadata
                .name
                .clone()
                .unwrap();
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
