//! The window's root: one or two [`AppShell`] panes side by side, each a
//! whole orlens on its own context, plus what belongs to the window rather
//! than to a pane (title bar, geometry, theme, frame-time HUD).

use std::time::Duration;

use gpui_kit::base::TextSelectionLayer;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::component::{TitleBar, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::AppShell;
use crate::settings::{AppSettings, WindowGeometry};
use crate::ui::commands;
use crate::ui::keymap::KeymapErrors;
use crate::ui::theme::tokens;

/// How long the window must stay put before its geometry is saved.
const BOUNDS_SAVE_DELAY: Duration = Duration::from_millis(500);
/// Most panes a window shows side by side.
const MAX_PANES: usize = 2;

pub struct Workspace {
    /// Left to right; never empty.
    panes: Vec<Entity<AppShell>>,
    /// The divider between the panes.
    split: Entity<ResizableState>,
    /// Frame-time HUD, enabled with `ORLENS_FPS=1`.
    show_fps: bool,
    /// Saves the window geometry once it stops changing.
    bounds_save: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let first = cx.new(|cx| {
            let mut shell = AppShell::new(window, cx);
            shell.workspace = weak;
            shell
        });
        let bounds_sub = cx.observe_window_bounds(window, |this, window, cx| {
            this.on_window_bounds(window, cx);
        });
        // "System" theme: follow the OS switching light/dark.
        crate::ui::theme::sync(Some(window), cx);
        let appearance_sub = cx.observe_window_appearance(window, |_, window, cx| {
            crate::ui::theme::sync(Some(window), cx);
        });
        Self::report_load_errors(window, cx);
        Self {
            panes: vec![first],
            split: cx.new(|_| ResizableState::default()),
            show_fps: std::env::var_os("ORLENS_FPS").is_some_and(|v| v != "0"),
            bounds_save: Task::ready(()),
            _subscriptions: vec![bounds_sub, appearance_sub],
        }
    }

    /// The panes, left to right.
    pub fn panes(&self) -> &[Entity<AppShell>] {
        &self.panes
    }

    /// Show `context` (or the contexts list, for `None`) in the pane beside
    /// pane `from`, opening that pane if the window is not split yet; then
    /// focus it.
    pub fn split(
        &mut self,
        from: EntityId,
        context: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.panes.iter().find(|p| p.entity_id() != from).cloned();
        let target = if let Some(pane) = existing {
            pane
        } else {
            if self.panes.len() >= MAX_PANES {
                return;
            }
            let Some(source) = self.panes.iter().find(|p| p.entity_id() == from) else {
                return;
            };
            let contexts = source.read(cx).loaded_contexts().to_vec();
            let weak = cx.weak_entity();
            let pane = cx.new(|cx| AppShell::new_pane(contexts, weak, window, cx));
            self.panes.push(pane.clone());
            self.sync_panes(cx);
            pane
        };
        // Once this update is over: opening a context may look at the
        // other pane through this workspace.
        window.defer(cx, move |window, cx| {
            target.update(cx, |this, cx| {
                match context {
                    Some(name) => this.open_context(name, window, cx),
                    None => this.open_clusters(window, cx),
                }
                this.focus_pane(window, cx);
            });
        });
        cx.notify();
    }

    /// Close pane `pane` (dropping its views, tabs and port forwards); the
    /// window's last pane stays.
    pub fn close_pane(&mut self, pane: EntityId, window: &Window, cx: &mut Context<Self>) {
        if self.panes.len() < 2 {
            return;
        }
        self.panes.retain(|p| p.entity_id() != pane);
        self.sync_panes(cx);
        let left = self.panes[0].clone();
        window.defer(cx, move |window, cx| {
            left.update(cx, |this, cx| this.focus_pane(window, cx));
        });
        cx.notify();
    }

    /// Tell each pane whether another one shows beside it.
    fn sync_panes(&self, cx: &mut Context<Self>) {
        let split = self.panes.len() > 1;
        for pane in &self.panes {
            pane.update(cx, |this, cx| {
                this.in_split = split;
                cx.notify();
            });
        }
    }

    /// Report a settings file that did not parse and skipped keymap entries.
    fn report_load_errors(window: &Window, cx: &mut Context<Self>) {
        let settings = cx.global::<AppSettings>();
        if let Some(e) = settings.load_error.clone() {
            let path = settings.path().map_or_default(|p| p.display().to_string());
            cx.defer_in(window, move |_, window, cx| {
                window.push_notification(
                    Notification::warning(format!(
                        "{e}\nUsing defaults; the file is left as it is until it parses."
                    ))
                    .title(format!("Cannot read {path}")),
                    cx,
                );
            });
        }
        let keymap_errors = cx.global::<KeymapErrors>().0.join("\n");
        if !keymap_errors.is_empty() {
            cx.defer_in(window, move |_, window, cx| {
                window.push_notification(
                    Notification::warning(keymap_errors)
                        .title("Some [keymap] entries were skipped"),
                    cx,
                );
            });
        }
    }

    /// Track the window geometry; it is saved once the window stops
    /// moving.
    fn on_window_bounds(&mut self, window: &Window, cx: &mut Context<Self>) {
        let geometry = WindowGeometry::from_bounds(window.window_bounds());
        if !AppSettings::set(cx, |s| s.layout.window = Some(geometry)) {
            return;
        }
        self.bounds_save = cx.spawn(async move |_, cx| {
            cx.background_executor().timer(BOUNDS_SAVE_DELAY).await;
            cx.update(|cx| {
                let _ = cx.global::<AppSettings>().save();
            });
        });
    }

    /// The panes: one fills the window, two share it with a divider.
    fn render_panes(&self) -> AnyElement {
        match self.panes.as_slice() {
            [only] => div()
                .flex_1()
                .min_h_0()
                .size_full()
                .child(only.clone())
                .into_any_element(),
            panes => {
                let mut split = h_resizable("workspace-split").with_state(&self.split);
                for pane in panes {
                    split = split.child(
                        resizable_panel()
                            .size_range(px(480.)..Pixels::MAX)
                            .child(div().size_full().min_w_0().child(pane.clone())),
                    );
                }
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(split)
                    .into_any_element()
            }
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        v_flex()
            .size_full()
            .bg(t.window_bg)
            .text_color(t.text)
            .font_family(t.font_ui)
            .text_size(rems(1.))
            .child(TextSelectionLayer)
            .child(commands::wheel_zoom_listener())
            .when(client_decorated, |this| {
                this.child(
                    TitleBar::new()
                        .bg(t.window_bg)
                        .border_color(t.window_bg)
                        .child(
                            h_flex()
                                .gap_2()
                                .child(crate::ui::logo::render().size(px(16.)))
                                .child(div().text_color(t.text_muted).child("orlens")),
                        ),
                )
            })
            .child(self.render_panes())
            .when(self.show_fps, |this| {
                this.relative().child(gpui_fps::fps_monitor(window, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::future_not_send)]

    use gpui::{Entity, SharedString, VisualTestContext};

    use super::Workspace;
    use crate::app::AppShell;
    use crate::backend::ClientPool;
    use crate::backend::kubeconfig::Source;
    use crate::backend::testutil::block_on;
    use crate::ui::testutil::{self, settle};

    /// A kubeconfig with context `name` against a server nothing listens on.
    fn unreachable(name: &str) -> Source {
        Source::Raw(format!(
            "apiVersion: v1
kind: Config
clusters:
- name: {name}
  cluster: {{ server: 'http://127.0.0.1:1' }}
users:
- name: {name}
  user: {{ token: x }}
contexts:
- name: {name}
  context: {{ cluster: {name}, user: {name} }}
"
        ))
    }

    fn panes(ws: &Entity<Workspace>, vcx: &VisualTestContext) -> Vec<Entity<AppShell>> {
        ws.read_with(vcx, |w, _| w.panes().to_vec())
    }

    fn active(pane: &Entity<AppShell>, vcx: &VisualTestContext) -> Option<SharedString> {
        pane.read_with(vcx, |s, _| s.active_context.clone())
    }

    #[gpui::test]
    async fn split_shows_two_contexts_side_by_side(cx: &mut gpui::TestAppContext) {
        split_scenario(cx).await;
    }

    async fn split_scenario(cx: &mut gpui::TestAppContext) {
        let pool = ClientPool::isolated();
        block_on(pool.add_sources(vec![unreachable("alpha"), unreachable("beta")]))
            .expect("kubeconfigs load");
        cx.executor().allow_parking();
        cx.update(|cx| testutil::init(cx, pool, testutil::settings_dir("split")));
        let (window, ws) = testutil::open_workspace(cx);
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        settle(&mut vcx, 500).await;
        let first = panes(&ws, &vcx)[0].clone();
        first.update_in(&mut vcx, |s, window, cx| {
            s.pick_context("alpha".into(), window, cx);
            assert!(!s.in_split);
        });
        settle(&mut vcx, 300).await;

        // Open beta beside alpha.
        first.update_in(&mut vcx, |s, window, cx| {
            s.open_split(Some("beta".into()), window, cx);
        });
        settle(&mut vcx, 300).await;
        let all = panes(&ws, &vcx);
        assert_eq!(all.len(), 2);
        let second = all[1].clone();
        assert_eq!(active(&first, &vcx).as_deref(), Some("alpha"));
        assert_eq!(active(&second, &vcx).as_deref(), Some("beta"));
        assert!(first.read_with(&vcx, |s, _| s.in_split));
        assert!(second.read_with(&vcx, |s, _| s.in_split));
        assert_eq!(
            second.read_with(&vcx, |s, _| s.loaded_contexts().len()),
            2,
            "the new pane shares the loaded contexts"
        );

        // Each pane keeps its own view.
        second.update_in(&mut vcx, |s, window, cx| {
            s.select_nav("Nodes".into(), "Nodes".into(), window, cx);
        });
        assert_eq!(first.read_with(&vcx, |s, _| s.nav_selected.clone()), "Pods");
        assert_eq!(
            second.read_with(&vcx, |s, _| s.nav_selected.clone()),
            "Nodes"
        );

        // Splitting again opens in the existing other pane.
        first.update_in(&mut vcx, |s, window, cx| {
            s.open_split(Some("alpha".into()), window, cx);
        });
        settle(&mut vcx, 300).await;
        assert_eq!(panes(&ws, &vcx).len(), 2);
        assert_eq!(active(&second, &vcx).as_deref(), Some("alpha"));

        // Disconnecting drops the client for both panes.
        first.update_in(&mut vcx, |s, window, cx| {
            s.disconnect(&"alpha".into(), window, cx);
        });
        settle(&mut vcx, 300).await;
        for pane in [&first, &second] {
            pane.read_with(&vcx, |s, _| {
                assert_eq!(s.active_context, None);
                assert!(s.contexts_list.open);
                assert!(!s.conn.contains_key("alpha"));
            });
        }

        // Closing a pane leaves the other one filling the window.
        second.update_in(&mut vcx, |s, window, cx| s.close_split(window, cx));
        settle(&mut vcx, 300).await;
        let all = panes(&ws, &vcx);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].entity_id(), first.entity_id());
        assert!(!first.read_with(&vcx, |s, _| s.in_split));
        // The last pane stays.
        first.update_in(&mut vcx, |s, window, cx| s.close_split(window, cx));
        settle(&mut vcx, 100).await;
        assert_eq!(panes(&ws, &vcx).len(), 1);
    }
}
