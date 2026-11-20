//! Active port forwards: their state in [`AppShell`] and the list the
//! "Port Forwards" nav item shows. Forwards outlive view and context
//! switches; they stop on Stop or when the app quits.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tooltip::Tooltip;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::AppShell;
use crate::backend::portforward::{self, ForwardEvent, ForwardSpec};
use crate::backend::{Backend, StreamGuard, bridge};
use crate::ui::guard;
use crate::ui::theme::tokens;

/// Nav id of the list of active forwards.
pub const NAV_ID: &str = "Port Forwards";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardStatus {
    Starting,
    Listening(u16),
    Failed(String),
}

/// One forward the user started.
pub struct PortForward {
    pub id: u64,
    pub spec: ForwardSpec,
    pub status: ForwardStatus,
    /// Connections open now.
    pub connections: usize,
    /// The last connection error, until a connection succeeds.
    pub last_error: Option<String>,
    /// Open the browser once listening.
    open_browser: bool,
    _task: Task<()>,
    /// Dropping it closes the listener and its connections.
    _guard: StreamGuard,
}

impl PortForward {
    fn url(&self) -> Option<String> {
        match self.status {
            ForwardStatus::Listening(p) => Some(format!("http://localhost:{p}")),
            _ => None,
        }
    }

    /// Apply events from the backend; `true` if the browser should open now.
    fn apply(&mut self, events: Vec<ForwardEvent>) -> bool {
        let mut open = false;
        for ev in events {
            match ev {
                ForwardEvent::Listening(p) => {
                    self.status = ForwardStatus::Listening(p);
                    open |= std::mem::take(&mut self.open_browser);
                }
                ForwardEvent::Failed(e) => self.status = ForwardStatus::Failed(e),
                ForwardEvent::Connections(n) => {
                    // A new connection: clear the error of an earlier one.
                    if n > self.connections {
                        self.last_error = None;
                    }
                    self.connections = n;
                }
                ForwardEvent::ConnError(e) => self.last_error = Some(e),
            }
        }
        open
    }
}

impl AppShell {
    /// Start forwarding a local port to `spec`, listed under Port Forwards.
    /// Callers check [`guard::refuse`] first; this silently does nothing if
    /// the context is blocked anyway.
    pub fn start_port_forward(
        &mut self,
        spec: ForwardSpec,
        open_browser: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if guard::mutation_blocked(&spec.context, cx).is_some() {
            return;
        }
        self.next_tab_id += 1;
        let id = self.next_tab_id;
        let (rx, guard) = {
            let spec = spec.clone();
            Backend::global(cx).stream(move |pool| portforward::forward(pool, spec))
        };
        let task =
            bridge::spawn_batched_in(cx, window, rx, move |this: &mut Self, batch, window, cx| {
                let Some(pf) = this.port_forwards.iter_mut().find(|p| p.id == id) else {
                    return;
                };
                let was_listening = matches!(pf.status, ForwardStatus::Listening(_));
                let open = pf.apply(batch);
                match &pf.status {
                    ForwardStatus::Listening(port) if !was_listening => {
                        window.push_notification(
                            Notification::success(format!("{} → localhost:{port}", pf.spec.target))
                                .title("Port forward started"),
                            cx,
                        );
                    }
                    ForwardStatus::Failed(e) => {
                        window.push_notification(
                            Notification::error(e.clone()).title("Port forward failed"),
                            cx,
                        );
                    }
                    _ => {}
                }
                if open && let Some(url) = pf.url() {
                    cx.open_url(&url);
                }
                cx.notify();
            });
        self.port_forwards.push(PortForward {
            id,
            spec,
            status: ForwardStatus::Starting,
            connections: 0,
            last_error: None,
            open_browser,
            _task: task,
            _guard: guard,
        });
        cx.notify();
    }

    /// Stop forward `id` and drop it from the list.
    pub fn stop_port_forward(&mut self, id: u64, cx: &mut Context<Self>) {
        self.port_forwards.retain(|p| p.id != id);
        cx.notify();
    }
}

/// The main area's list of active forwards.
pub fn render(shell: &AppShell, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    if shell.port_forwards.is_empty() {
        return v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_1()
            .text_color(t.text_muted)
            .child("No active port forwards")
            .child("Right-click a pod or service and pick “Port forward…”.");
    }
    let header = h_flex()
        .px_3()
        .h(px(28.))
        .gap_3()
        .border_b_1()
        .border_color(t.separator)
        .text_color(t.text_muted)
        .child(div().flex_1().min_w_0().child("Target"))
        .child(div().w(px(160.)).child("Context"))
        .child(div().w(px(150.)).child("Local → remote"))
        .child(div().w(px(180.)).child("Status"))
        .child(div().w(px(200.)));
    let rows = shell.port_forwards.iter().map(|pf| row(pf, cx));
    v_flex().flex_1().min_h_0().child(header).child(
        v_flex()
            .id("port-forwards")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .children(rows),
    )
}

fn row(pf: &PortForward, cx: &Context<AppShell>) -> Stateful<Div> {
    let t = tokens(cx);
    let id = pf.id;
    let (status, color) = match &pf.status {
        ForwardStatus::Starting => ("Starting…".to_owned(), t.text_muted),
        ForwardStatus::Failed(e) => (e.clone(), t.danger),
        ForwardStatus::Listening(_) => pf.last_error.as_ref().map_or_else(
            || {
                let text = match pf.connections {
                    0 => "Listening".to_owned(),
                    1 => "1 connection".to_owned(),
                    n => format!("{n} connections"),
                };
                (text, t.success)
            },
            |e| (e.clone(), t.warning),
        ),
    };
    let local = match pf.status {
        ForwardStatus::Listening(p) => p.to_string(),
        _ => pf
            .spec
            .local_port
            .map_or_else(|| "…".to_owned(), |p| p.to_string()),
    };
    let url = pf.url();
    h_flex()
        .id(("pf", id))
        .px_3()
        .h(px(34.))
        .gap_3()
        .border_b_1()
        .border_color(t.separator)
        .hover(|d| d.bg(t.island_bg_hover))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(format!("{}/{}", pf.spec.namespace, pf.spec.target)),
        )
        .child(
            div()
                .w(px(160.))
                .truncate()
                .text_color(t.text_muted)
                .child(pf.spec.context.clone()),
        )
        .child(
            div()
                .w(px(150.))
                .font_family(t.font_mono)
                .child(format!("{local} → {}", pf.spec.remote_port)),
        )
        .child(
            div()
                .id(("pf-status", id))
                .w(px(180.))
                .truncate()
                .text_color(color)
                .child(status.clone())
                .tooltip(move |window, cx| Tooltip::new(status.clone()).build(window, cx)),
        )
        .child(
            h_flex()
                .w(px(200.))
                .gap_1()
                .justify_end()
                .when_some(url, |d, url| {
                    let copy = url.clone();
                    d.child(
                        Button::new(("pf-open", id))
                            .small()
                            .ghost()
                            .label("Open")
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                    .child(
                        Button::new(("pf-copy", id))
                            .small()
                            .ghost()
                            .label("Copy")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            }),
                    )
                })
                .child(
                    Button::new(("pf-stop", id))
                        .small()
                        .outline()
                        .label("Stop")
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.stop_port_forward(id, cx)),
                        ),
                ),
        )
}
