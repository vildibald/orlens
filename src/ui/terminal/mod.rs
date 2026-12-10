//! The dock's shell tabs: an interactive shell in a pod's container, on a
//! node through a temporary privileged pod or a local command of the
//! user's (e.g. `ssh`), or a local terminal whose `kubectl` targets the
//! context it was opened on.
//!
//! Each tab is its own entity holding an `alacritty_terminal` [`Term`] fed by
//! a TTY `exec` session (or a local PTY); keystrokes go back over the same
//! session.

mod element;
mod keys;
mod mouse;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc as std_mpsc;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc;

use self::element::{Metrics, Palette};
use self::mouse::{Button as Pointer, Kind};
use super::drag_scroll::{DragScroll, edge_speed};
use super::guard;
use super::logs::containers;
use super::node_shells::NodeShellChoice;
use super::resource_table::ResourceView;
use super::theme::{Tokens, tokens, zpx};
use crate::app::{AppShell, DockTab, FullObject};
use crate::backend::exec::{self, ExecEvent, ExecTarget, NodeShell, NodeShellSpec};
use crate::backend::store::{Uid, demo};
use crate::backend::{Backend, StreamGuard, bridge};
use crate::backend::{local_shell, node_command};
use crate::settings::{AppSettings, NodeShellKind};

/// Font size at 100% zoom.
const FONT_SIZE: Pixels = px(13.);
/// Lines kept above the screen.
const SCROLLBACK: usize = 10_000;
/// Size before the first layout.
const INITIAL_SIZE: (u16, u16) = (80, 24);
/// Key context of a terminal's grid.
const CONTEXT: &str = "Terminal";

// The `actions!` macro derives `PartialEq` only.
#[allow(clippy::derive_partial_eq_without_eq)]
mod actions {
    gpui_kit::actions!(terminal, [SendTab, SendBackTab]);
}
use actions::{SendBackTab, SendTab};

/// Bind Tab and Shift-Tab inside terminals, so the shell gets them (for
/// completion) instead of the root moving focus to the next element.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", SendTab, Some(CONTEXT)),
        KeyBinding::new("shift-tab", SendBackTab, Some(CONTEXT)),
    ]);
}

/// Where the shell runs.
pub enum ShellKind {
    Pod,
    /// A shell on `node`, in a pod started for it as `spec` says.
    Node {
        node: String,
        spec: NodeShellSpec,
        /// The tab's name: the node, and the custom pod's name if any.
        label: String,
    },
    /// The user's own shell on this machine, with `KUBECONFIG` set to a
    /// copy of the loaded kubeconfig on the view's context (and
    /// `namespace`); or, with `command`, a node-shell command of theirs.
    Local {
        namespace: Option<String>,
        /// Written once the tab opens; removed when it closes.
        kubeconfig: Option<PathBuf>,
        command: Option<NodeCommand>,
    },
}

/// A node-shell command run on this machine instead of the user's shell.
pub struct NodeCommand {
    node: String,
    node_ip: Option<String>,
    /// The command's name in settings.
    name: String,
    /// The command line, placeholders not yet filled in.
    template: String,
    /// The tab's name: the node and the command's name.
    label: String,
    /// What runs, once filled in.
    run: Option<CommandRun>,
}

/// A program and its arguments, and what to add to its environment.
type CommandRun = (Vec<String>, Vec<(String, String)>);

enum Status {
    /// Starting the node-shell pod, or writing a local terminal's
    /// kubeconfig.
    Starting,
    Connecting,
    Live,
    /// The shell ended; why, if not cleanly.
    Exited(Option<String>),
    Error(String),
}

/// Forwards the terminal's requests (replies to queries, title changes) to
/// the view, which handles them after each batch of output.
struct Listener(std_mpsc::Sender<TermEvent>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        let _ = self.0.send(event);
    }
}

/// A terminal size in cells.
#[derive(Clone, Copy)]
struct GridSize(u16, u16);

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.1)
    }
    fn columns(&self) -> usize {
        usize::from(self.0)
    }
}

pub struct TerminalView {
    kind: ShellKind,
    context: String,
    /// Where the shell runs; for a node shell, set once its pod runs.
    target: Option<ExecTarget>,
    /// What a node shell runs, set with `target`.
    node_command: Option<Vec<String>>,
    term: Term<Listener>,
    parser: Processor,
    term_events: std_mpsc::Receiver<TermEvent>,
    /// The session's stdin and TTY size; `None` while not connected.
    input: Option<mpsc::UnboundedSender<Vec<u8>>>,
    resize: Option<mpsc::UnboundedSender<(u16, u16)>>,
    /// Columns and rows.
    size: (u16, u16),
    status: Status,
    /// Set by the shell (OSC 0/2).
    title: Option<String>,
    focus: FocusHandle,
    /// Applies the session's output; dropping it (or `guard`) ends it.
    stream: Task<()>,
    guard: Option<StreamGuard>,
    /// Where the grid was last drawn, for mouse positions.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The part of `bounds` last drawn on screen, for dragging past edges.
    visible: Rc<Cell<Bounds<Pixels>>>,
    metrics: Option<Metrics>,
    /// Wheel movement not yet scrolled (less than a line).
    scroll_px: Pixels,
    selecting: bool,
    /// Scrolls the history while a selection is dragged past an edge.
    drag_scroll: DragScroll,
    /// The button held while mouse events go to the program (it turned on
    /// mouse tracking), and the cell last reported, so motion within a
    /// cell is not reported again.
    reporting: Option<Pointer>,
    report_cell: Option<(usize, usize)>,
    /// Deletes the node-shell pod, or the local terminal's kubeconfig, on
    /// quit (see [`Backend::on_quit`]).
    quit_cleanup: Option<u64>,
}

impl TerminalView {
    fn new(kind: ShellKind, context: String, cx: &Context<Self>) -> Self {
        let (tx, rx) = std_mpsc::channel();
        let config = Config {
            scrolling_history: SCROLLBACK,
            ..Config::default()
        };
        let (cols, rows) = INITIAL_SIZE;
        Self {
            kind,
            context,
            target: None,
            node_command: None,
            term: Term::new(config, &GridSize(cols, rows), Listener(tx)),
            parser: Processor::new(),
            term_events: rx,
            input: None,
            resize: None,
            size: INITIAL_SIZE,
            status: Status::Connecting,
            title: None,
            focus: cx.focus_handle(),
            stream: Task::ready(()),
            guard: None,
            bounds: Rc::default(),
            visible: Rc::default(),
            metrics: None,
            scroll_px: px(0.),
            selecting: false,
            drag_scroll: DragScroll::default(),
            reporting: None,
            report_cell: None,
            quit_cleanup: None,
        }
    }

    /// A shell in `target`'s container.
    pub fn pod(target: ExecTarget, cx: &Context<Self>) -> Self {
        let mut this = Self::new(ShellKind::Pod, target.context.clone(), cx);
        this.target = Some(target);
        this.start(cx);
        this
    }

    /// A shell on `node` of `context`, in the pod `spec` says; `pod` names
    /// a custom one.
    pub fn node(
        context: String,
        node: String,
        spec: NodeShellSpec,
        pod: Option<&str>,
        cx: &Context<Self>,
    ) -> Self {
        let label = pod.map_or_else(|| node.clone(), |pod| format!("{node} · {pod}"));
        let kind = ShellKind::Node { node, spec, label };
        let mut this = Self::new(kind, context, cx);
        this.start_node_pod(cx);
        this
    }

    /// A local terminal whose `kubectl` uses `context` (and `namespace`).
    pub fn local(context: String, namespace: Option<String>, cx: &Context<Self>) -> Self {
        let kind = ShellKind::Local {
            namespace,
            kubeconfig: None,
            command: None,
        };
        let mut this = Self::new(kind, context, cx);
        this.start_local(cx);
        this
    }

    /// Node-shell command `name` (`template`, placeholders not filled in)
    /// for `node` (internal IP `node_ip`) of `context`, run on this machine.
    pub fn node_command(
        context: String,
        node: String,
        node_ip: Option<String>,
        name: String,
        template: String,
        cx: &Context<Self>,
    ) -> Self {
        let label = format!("{node} · {name}");
        let kind = ShellKind::Local {
            namespace: None,
            kubeconfig: None,
            command: Some(NodeCommand {
                node,
                node_ip,
                name,
                template,
                label,
                run: None,
            }),
        };
        let mut this = Self::new(kind, context, cx);
        this.start_local(cx);
        this
    }

    pub const fn is_local(&self) -> bool {
        matches!(self.kind, ShellKind::Local { .. })
    }

    pub fn context(&self) -> &str {
        &self.context
    }

    /// The tab label: prefix, short prefix, namespace, name.
    pub fn label(&self) -> (&'static str, &'static str, &str, &str) {
        match (&self.kind, &self.target) {
            (
                ShellKind::Node { label, .. }
                | ShellKind::Local {
                    command: Some(NodeCommand { label, .. }),
                    ..
                },
                _,
            ) => ("Node", "N", "", label),
            (ShellKind::Local { .. }, _) => ("Terminal", "T", "", &self.context),
            (ShellKind::Pod, Some(t)) => ("Shell", "S", &t.namespace, &t.pod),
            (ShellKind::Pod, None) => ("Shell", "S", "", ""),
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// Start the node-shell pod, then the shell in it. If the view is gone
    /// by the time the pod runs, the pod is deleted.
    fn start_node_pod(&mut self, cx: &Context<Self>) {
        let ShellKind::Node { node, spec, .. } = &self.kind else {
            return;
        };
        if let Some(why) = guard::mutation_blocked(&self.context, cx) {
            self.status = Status::Error(format!("{why}."));
            return;
        }
        self.status = Status::Starting;
        let (ctx, node, spec) = (self.context.clone(), node.clone(), spec.clone());
        let create =
            Backend::global(cx).request(move |pool| exec::create_node_shell(pool, ctx, node, spec));
        cx.spawn(async move |this, cx| {
            let res = create.await;
            let pod = res.as_ref().ok().map(|s| s.target.clone());
            let alive = this
                .update(cx, |v, cx| {
                    match res {
                        Ok(shell) => v.on_node_pod(shell, cx),
                        Err(e) => v.status = Status::Error(format!("{e:#}")),
                    }
                    cx.notify();
                })
                .is_ok();
            if let (false, Some(t)) = (alive, pod) {
                cx.update(|cx| {
                    drop(Backend::global(cx).request(move |pool| {
                        exec::delete_node_shell(pool, t.context, t.namespace, t.pod)
                    }));
                });
            }
        })
        .detach();
    }

    fn on_node_pod(&mut self, shell: NodeShell, cx: &Context<Self>) {
        let NodeShell { target, command } = shell;
        let (ctx, ns, pod) = (
            target.context.clone(),
            target.namespace.clone(),
            target.pod.clone(),
        );
        self.quit_cleanup = Some(Backend::global(cx).on_quit(move |pool| async move {
            let _ = exec::delete_node_shell(pool, ctx, ns, pod).await;
        }));
        self.target = Some(target);
        self.node_command = Some(command);
        self.start(cx);
    }

    /// Write the local terminal's kubeconfig (and fill in its node-shell
    /// command, if any), then start its shell.
    fn start_local(&mut self, cx: &Context<Self>) {
        let ShellKind::Local {
            namespace, command, ..
        } = &self.kind
        else {
            return;
        };
        self.status = Status::Starting;
        let ctx = self.context.clone();
        let write = match command {
            None => {
                let ns = namespace.clone();
                let write = Backend::global(cx)
                    .request(move |pool| local_shell::write_kubeconfig(pool, ctx, ns));
                futures::future::Either::Left(async move { Ok((write.await?, None)) })
            }
            Some(c) => {
                let (node, ip, template) = (c.node.clone(), c.node_ip.clone(), c.template.clone());
                let prepare = Backend::global(cx)
                    .request(move |pool| node_command::prepare(pool, ctx, node, ip, template));
                futures::future::Either::Right(async move {
                    let p = prepare.await?;
                    anyhow::Ok((p.kubeconfig, Some((p.argv, p.env))))
                })
            }
        };
        cx.spawn(async move |this, cx| {
            let res: anyhow::Result<(PathBuf, _)> = write.await;
            let path = res.as_ref().ok().map(|(p, _)| p.clone());
            let alive = this
                .update(cx, |v, cx| {
                    match res {
                        Ok((path, run)) => {
                            if let ShellKind::Local {
                                command: Some(c), ..
                            } = &mut v.kind
                            {
                                c.run = run;
                            }
                            v.on_local_kubeconfig(path, cx);
                        }
                        Err(e) => v.status = Status::Error(format!("{e:#}")),
                    }
                    cx.notify();
                })
                .is_ok();
            if let (false, Some(path)) = (alive, path) {
                cx.update(|cx| {
                    drop(Backend::global(cx).request(move |_| async move {
                        local_shell::remove_kubeconfig(path).await;
                        Ok(())
                    }));
                });
            }
        })
        .detach();
    }

    fn on_local_kubeconfig(&mut self, path: PathBuf, cx: &Context<Self>) {
        let ShellKind::Local { kubeconfig, .. } = &mut self.kind else {
            return;
        };
        *kubeconfig = Some(path.clone());
        self.quit_cleanup = Some(Backend::global(cx).on_quit(move |_| async move {
            local_shell::remove_kubeconfig(path).await;
        }));
        self.start(cx);
    }

    /// Open the exec session (the local shell, for a local terminal).
    fn start(&mut self, cx: &Context<Self>) {
        if let ShellKind::Local {
            kubeconfig,
            command,
            ..
        } = &self.kind
        {
            let Some(path) = kubeconfig.clone() else {
                return;
            };
            let run = command.as_ref().and_then(|c| c.run.clone());
            let (in_tx, in_rx) = mpsc::unbounded_channel();
            let (size_tx, size_rx) = mpsc::unbounded_channel();
            let size = self.size;
            let (rx, guard) = Backend::global(cx).stream(move |_| match run {
                None => local_shell::session(path, in_rx, size_rx, size).left_stream(),
                Some((argv, env)) => {
                    local_shell::command_session(argv, env, path, in_rx, size_rx, size)
                        .right_stream()
                }
            });
            self.input = Some(in_tx);
            self.resize = Some(size_tx);
            self.guard = Some(guard);
            self.status = Status::Connecting;
            self.stream = bridge::spawn_batched(cx, rx, Self::on_events);
            return;
        }
        if let Some(why) = guard::mutation_blocked(&self.context, cx) {
            self.status = Status::Error(format!("{why}."));
            return;
        }
        let Some(target) = self.target.clone() else {
            return;
        };
        let command = match self.kind {
            ShellKind::Pod => exec::pod_shell(),
            ShellKind::Node { .. } => self.node_command.clone().unwrap_or_else(exec::node_shell),
            ShellKind::Local { .. } => return,
        };
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (size_tx, size_rx) = mpsc::unbounded_channel();
        let size = self.size;
        let (rx, guard) = Backend::global(cx)
            .stream(move |pool| exec::session(pool, target, command, in_rx, size_rx, size));
        self.input = Some(in_tx);
        self.resize = Some(size_tx);
        self.guard = Some(guard);
        self.status = Status::Connecting;
        self.stream = bridge::spawn_batched(cx, rx, Self::on_events);
    }

    /// Start over after the shell ended or failed: a new session (and a new
    /// pod, for a node shell whose pod never started; a new kubeconfig, for
    /// a local terminal whose kubeconfig was never written).
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.parser
            .advance(&mut self.term, b"\r\n\x1b[2m[reconnecting]\x1b[0m\r\n");
        if let ShellKind::Local { kubeconfig, .. } = &self.kind {
            if kubeconfig.is_some() {
                self.start(cx);
            } else {
                self.start_local(cx);
            }
        } else if self.target.is_none() {
            self.start_node_pod(cx);
        } else {
            self.start(cx);
        }
        cx.notify();
    }

    /// Stop the session, and delete the node-shell pod or the local
    /// terminal's kubeconfig if any.
    pub fn shutdown(&mut self, cx: &mut Context<Self>) {
        self.guard = None;
        self.stream = Task::ready(());
        self.input = None;
        self.resize = None;
        if let Some(key) = self.quit_cleanup.take() {
            Backend::global(cx).run_quit_cleanup(key);
        }
    }

    fn on_events(&mut self, events: Vec<ExecEvent>, cx: &mut Context<Self>) {
        for ev in events {
            match ev {
                ExecEvent::Connected => self.status = Status::Live,
                ExecEvent::Output(bytes) => self.parser.advance(&mut self.term, &bytes),
                ExecEvent::Exited(msg) => self.end(Status::Exited(msg)),
                ExecEvent::Error(msg) => self.end(Status::Error(msg)),
            }
        }
        self.drain_term_events(cx);
    }

    fn end(&mut self, status: Status) {
        self.status = status;
        self.guard = None;
        self.input = None;
        self.resize = None;
    }

    /// Answer the terminal's requests.
    fn drain_term_events(&mut self, cx: &App) {
        while let Ok(ev) = self.term_events.try_recv() {
            match ev {
                TermEvent::PtyWrite(s) => self.send(s.into_bytes()),
                TermEvent::Title(t) => self.title = Some(t),
                TermEvent::ResetTitle => self.title = None,
                TermEvent::ClipboardStore(_, text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                TermEvent::ColorRequest(i, reply) => {
                    let p = Palette::new(&tokens(cx));
                    self.send(reply(Palette::rgb(p.color(i))).into_bytes());
                }
                TermEvent::TextAreaSizeRequest(reply) => {
                    let cell = self.metrics.as_ref().map(|m| m.cell);
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let px_u16 = |p: Option<Pixels>| p.map_or(0, |p| (p / px(1.)) as u16);
                    let size = WindowSize {
                        num_cols: self.size.0,
                        num_lines: self.size.1,
                        cell_width: px_u16(cell.map(|c| c.width)),
                        cell_height: px_u16(cell.map(|c| c.height)),
                    };
                    self.send(reply(size).into_bytes());
                }
                _ => {}
            }
        }
    }

    fn send(&self, bytes: Vec<u8>) {
        if let Some(tx) = &self.input {
            let _ = tx.send(bytes);
        }
    }

    /// Send typed input: back to the bottom, selection cleared.
    fn type_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.input.is_none() {
            return;
        }
        self.send(bytes);
        self.term.scroll_display(Scroll::Bottom);
        self.term.selection = None;
        cx.notify();
    }

    fn resize_to(&mut self, (cols, rows): (u16, u16), cx: &mut Context<Self>) {
        if (cols, rows) == self.size {
            return;
        }
        self.size = (cols, rows);
        self.term.resize(GridSize(cols, rows));
        if let Some(tx) = &self.resize {
            let _ = tx.send((cols, rows));
        }
        cx.notify();
    }

    fn copy(&self, cx: &App) {
        if let Some(text) = self.term.selection_to_string().filter(|s| !s.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Copy the selection, then drop it. The output isn't editable, so
    /// there is nothing to remove.
    fn cut(&mut self, cx: &mut Context<Self>) {
        self.copy(cx);
        self.term.selection = None;
        cx.notify();
    }

    /// Select the whole history and screen.
    fn select_all(&mut self, cx: &mut Context<Self>) {
        let grid = self.term.grid();
        let start = GridPoint::new(grid.topmost_line(), Column(0));
        let end = GridPoint::new(
            grid.bottommost_line(),
            Column(grid.columns().saturating_sub(1)),
        );
        let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
        sel.update(end, Side::Right);
        self.term.selection = Some(sel);
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            return;
        };
        let bytes = keys::paste(&text, *self.term.mode());
        self.type_bytes(bytes, cx);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let m = &ks.modifiers;
        let (copy, paste, select_all) = if cfg!(target_os = "macos") {
            (
                m.platform && ks.key == "c",
                m.platform && ks.key == "v",
                m.platform && ks.key == "a",
            )
        } else {
            (
                m.control && m.shift && ks.key == "c",
                (m.control && m.shift && ks.key == "v") || (m.shift && ks.key == "insert"),
                m.control && m.shift && ks.key == "a",
            )
        };
        if select_all {
            cx.stop_propagation();
            self.select_all(cx);
            return;
        }
        if copy || paste {
            cx.stop_propagation();
            if copy {
                self.copy(cx);
            } else {
                self.paste(cx);
            }
            return;
        }
        if m.shift && !m.control && !m.alt {
            let scroll = match ks.key.as_str() {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                "home" => Some(Scroll::Top),
                "end" => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(s) = scroll.filter(|_| !self.term.mode().contains(TermMode::ALT_SCREEN)) {
                cx.stop_propagation();
                self.term.scroll_display(s);
                cx.notify();
                return;
            }
        }
        if let Some(bytes) = keys::to_bytes(ks, *self.term.mode()) {
            cx.stop_propagation();
            self.type_bytes(bytes, cx);
        }
    }

    /// The grid point under `pos`, and which half of its cell.
    fn grid_point(&self, pos: Point<Pixels>) -> Option<(GridPoint, Side)> {
        let m = self.metrics.as_ref()?;
        let (col, row, right) = m.cell_at(self.bounds.get(), pos, self.size);
        let offset = self.term.grid().display_offset();
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        let line = Line(row as i32 - offset as i32);
        let side = if right { Side::Right } else { Side::Left };
        Some((GridPoint::new(line, Column(col)), side))
    }

    /// Whether mouse events go to the program rather than selecting text:
    /// it turned on mouse tracking and Shift (the bypass) is not held.
    fn forwards_mouse(&self, mods: Modifiers) -> bool {
        mouse::tracking(*self.term.mode()) && !mods.shift
    }

    /// Report `kind` of `button` at `pos` (clamped to the grid) to the
    /// program; motion is reported only when it reaches another cell.
    fn report_mouse(&mut self, button: Pointer, kind: Kind, pos: Point<Pixels>, mods: Modifiers) {
        let Some(m) = &self.metrics else {
            return;
        };
        let (col, row, _) = m.cell_at(self.bounds.get(), pos, self.size);
        let cell = (col, row);
        if matches!(kind, Kind::Drag | Kind::Move) && self.report_cell == Some(cell) {
            return;
        }
        self.report_cell = Some(cell);
        if let Some(bytes) = mouse::report(button, kind, cell, mods, *self.term.mode()) {
            self.send(bytes);
        }
    }

    /// A button went down over the grid with mouse tracking on: tell the
    /// program, and keep reporting until it goes up.
    fn press_reported(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(button) = Pointer::from_gpui(ev.button) else {
            return false;
        };
        if !self.forwards_mouse(ev.modifiers) {
            return false;
        }
        self.term.selection = None;
        self.report_cell = None;
        self.report_mouse(button, Kind::Press, ev.position, ev.modifiers);
        self.reporting = Some(button);
        cx.notify();
        true
    }

    /// The held button moved (anywhere in the window) or went up.
    fn reported_drag(&mut self, pos: Point<Pixels>, mods: Modifiers, released: bool) {
        let Some(button) = self.reporting else {
            return;
        };
        if released {
            self.reporting = None;
            self.report_mouse(button, Kind::Release, pos, mods);
        } else {
            self.report_mouse(button, Kind::Drag, pos, mods);
        }
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        if self.press_reported(ev, cx) {
            return;
        }
        let Some((point, side)) = self.grid_point(ev.position) else {
            return;
        };
        let ty = match ev.click_count {
            0 | 1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(ty, point, side));
        self.selecting = true;
        cx.notify();
    }

    /// Extend the selection to `pos`, which may be outside the grid (it is
    /// clamped to it), and scroll the history while `pos` is past the top or
    /// bottom edge.
    fn drag_to(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.selecting {
            return;
        }
        if let (Some((point, side)), Some(sel)) = (self.grid_point(pos), &mut self.term.selection) {
            sel.update(point, side);
            cx.notify();
        }
        self.drag_scroll.update(pos);
        if self.edge_speed() != 0 {
            self.drag_scroll
                .ensure_running(cx, |v| &mut v.drag_scroll, Self::drag_tick);
        }
    }

    /// Rows a held drag scrolls per tick (negative: up into the history).
    fn edge_speed(&self) -> i32 {
        match (&self.metrics, self.drag_scroll.pos()) {
            (Some(m), Some(pos)) if !self.term.mode().contains(TermMode::ALT_SCREEN) => {
                edge_speed(self.visible.get(), pos.y, m.cell.height)
            }
            _ => 0,
        }
    }

    /// Scroll one step of a held drag and extend the selection to the newly
    /// shown edge row; false once there is nothing more to scroll.
    fn drag_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let speed = self.edge_speed();
        if !self.selecting || speed == 0 {
            return false;
        }
        let before = self.term.grid().display_offset();
        self.term.scroll_display(Scroll::Delta(-speed));
        if self.term.grid().display_offset() == before {
            return false;
        }
        if let Some((point, side)) = self.drag_scroll.pos().and_then(|p| self.grid_point(p))
            && let Some(sel) = &mut self.term.selection
        {
            sel.update(point, side);
        }
        cx.notify();
        true
    }

    fn on_mouse_up(&mut self, cx: &mut Context<Self>) {
        self.selecting = false;
        self.drag_scroll.stop();
        if self
            .term
            .selection
            .as_ref()
            .is_some_and(Selection::is_empty)
        {
            self.term.selection = None;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(text) = self.term.selection_to_string().filter(|s| !s.is_empty()) {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    /// Scroll the history, or send arrow keys to a full-screen program that
    /// asked for them (alternate scroll mode).
    fn on_scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(lh) = self.metrics.as_ref().map(|m| m.cell.height) else {
            return;
        };
        self.scroll_px += ev.delta.pixel_delta(lh).y;
        #[allow(clippy::cast_possible_truncation)]
        let lines = (self.scroll_px / lh).trunc() as i32;
        if lines == 0 {
            return;
        }
        #[allow(clippy::cast_precision_loss)]
        let used = lh * lines as f32;
        self.scroll_px -= used;
        let mode = *self.term.mode();
        if self.forwards_mouse(ev.modifiers) {
            let button = if lines > 0 {
                Pointer::WheelUp
            } else {
                Pointer::WheelDown
            };
            self.report_cell = None;
            for _ in 0..lines.unsigned_abs() {
                self.report_mouse(button, Kind::Press, ev.position, ev.modifiers);
                self.report_cell = None;
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let key = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => "\x1bOA",
                (true, false) => "\x1b[A",
                (false, true) => "\x1bOB",
                (false, false) => "\x1b[B",
            };
            self.send(key.repeat(lines.unsigned_abs() as usize).into_bytes());
        } else {
            self.term.scroll_display(Scroll::Delta(lines));
        }
        cx.notify();
    }

    /// While a selection is dragged, follow the pointer window-wide, so the
    /// drag goes on outside the grid.
    fn follow_selection_drag(drag_view: &WeakEntity<Self>, window: &mut Window) {
        let view = drag_view.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let pos = ev.position;
            if ev.pressed_button == Some(MouseButton::Left) {
                view.update(cx, |v, cx| v.drag_to(pos, cx)).ok();
            } else {
                // Released where no mouse-up reached us.
                view.update(cx, Self::on_mouse_up).ok();
            }
        });
        let view = drag_view.clone();
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                view.update(cx, Self::on_mouse_up).ok();
            }
        });
    }

    /// Right or middle button down: reported to a program that tracks the
    /// mouse (instead of opening the context menu), else just focus.
    fn on_other_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        if self.press_reported(ev, cx) {
            cx.stop_propagation();
        }
    }

    /// Any-motion tracking: the pointer moved with no button held.
    fn on_hover_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
        if ev.pressed_button.is_none()
            && self.reporting.is_none()
            && self.forwards_mouse(ev.modifiers)
        {
            self.report_mouse(Pointer::Left, Kind::Move, ev.position, ev.modifiers);
        }
    }

    /// While a button is reported as held, follow the pointer window-wide,
    /// so the program hears of drags past the grid's edges (and scrolls its
    /// own view) and of the button going up anywhere.
    fn follow_reported_drag(drag_view: &WeakEntity<Self>, window: &mut Window) {
        let view = drag_view.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                let (pos, mods) = (ev.position, ev.modifiers);
                let released = ev.pressed_button.is_none();
                view.update(cx, |v, _| v.reported_drag(pos, mods, released))
                    .ok();
            }
        });
        let view = drag_view.clone();
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                let (pos, mods, button) = (ev.position, ev.modifiers, ev.button);
                view.update(cx, |v, cx| {
                    if v.reporting == Pointer::from_gpui(button) {
                        v.reported_drag(pos, mods, true);
                        cx.notify();
                    }
                })
                .ok();
            }
        });
    }

    fn toolbar(&self, t: &Tokens, cx: &Context<Self>) -> Div {
        let (text, color) = match &self.status {
            Status::Starting if self.is_local() => ("Starting…".to_owned(), t.text_muted),
            Status::Starting => ("Starting the node-shell pod…".to_owned(), t.text_muted),
            Status::Connecting => ("Connecting…".to_owned(), t.text_muted),
            Status::Live => ("● Live".to_owned(), t.success),
            Status::Exited(None) => ("Exited".to_owned(), t.text_muted),
            Status::Exited(Some(why)) => (format!("Exited: {why}"), t.warning),
            Status::Error(e) => (e.clone(), t.danger),
        };
        let ended = matches!(self.status, Status::Exited(_) | Status::Error(_))
            && demo::demo_pods().is_none();
        let detail = match (&self.kind, &self.target) {
            (ShellKind::Node { .. }, Some(target)) => {
                Some(format!("pod {}/{}", target.namespace, target.pod))
            }
            (
                ShellKind::Local {
                    command: Some(c), ..
                },
                _,
            ) => Some(format!("{} · on this machine", c.name)),
            (ShellKind::Local { namespace, .. }, _) => Some(namespace.as_ref().map_or_else(
                || format!("kubectl → {}", self.context),
                |ns| format!("kubectl → {} / {ns}", self.context),
            )),
            (
                ShellKind::Pod,
                Some(ExecTarget {
                    container: Some(c), ..
                }),
            ) => Some(format!("container {c}")),
            _ => None,
        };
        h_flex()
            .gap_3()
            .px_3()
            .py_1()
            .items_center()
            .border_b_1()
            .border_color(t.separator)
            .text_size(zpx(12.))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .truncate()
                    .text_color(color)
                    .child(text),
            )
            .when_some(detail, |r, d| {
                r.child(div().flex_shrink_0().text_color(t.text_muted).child(d))
            })
            .when_some(self.title.clone(), |r, title| {
                r.child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.)
                        .truncate()
                        .text_color(t.text_muted)
                        .child(title),
                )
            })
            .child(div().flex_1())
            .when(ended, |r| {
                r.child(
                    Button::new("shell-restart")
                        .xsmall()
                        .ghost()
                        .label(if matches!(self.status, Status::Exited(_)) {
                            "Restart"
                        } else {
                            "Reconnect"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
                )
            })
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let palette = Palette::new(&t);
        let metrics = Metrics::measure(window, t.font_mono, FONT_SIZE * super::theme::zoom(cx));
        self.metrics = Some(metrics.clone());
        let focused = self.focus.is_focused(window);
        let frame = element::snapshot(&self.term, &palette, metrics.clone(), focused);

        let bounds = self.bounds.clone();
        let visible = self.visible.clone();
        let size = self.size;
        let entity = cx.entity().downgrade();
        let menu_view = entity.clone();
        let drag_view = entity.clone();
        let selecting = self.selecting;
        let reporting = self.reporting.is_some();
        let has_selection = self
            .term
            .selection_to_string()
            .is_some_and(|s| !s.is_empty());
        let grid = canvas(
            move |b, window, cx| {
                bounds.set(b);
                visible.set(b.intersect(&window.content_mask().bounds));
                let fits = metrics.grid_size(b);
                if fits != size {
                    cx.defer(move |cx| {
                        entity.update(cx, |v, cx| v.resize_to(fits, cx)).ok();
                    });
                }
            },
            move |b, (), window, cx| {
                element::paint(b, &frame, window, cx);
                if selecting {
                    Self::follow_selection_drag(&drag_view, window);
                }
                if reporting {
                    Self::follow_reported_drag(&drag_view, window);
                }
            },
        )
        .size_full();

        v_flex().size_full().child(self.toolbar(&t, cx)).child(
            div()
                .id("terminal")
                .track_focus(&self.focus)
                .key_context(CONTEXT)
                .on_action(cx.listener(|this, _: &SendTab, _, cx| {
                    this.type_bytes(b"\t".to_vec(), cx);
                }))
                .on_action(cx.listener(|this, _: &SendBackTab, _, cx| {
                    this.type_bytes(b"\x1b[Z".to_vec(), cx);
                }))
                .flex_1()
                .min_h_0()
                .px_2()
                .py_1()
                .bg(palette.bg)
                .cursor(CursorStyle::IBeam)
                .on_key_down(cx.listener(Self::on_key))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::on_other_mouse_down))
                .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_other_mouse_down))
                .on_mouse_move(cx.listener(Self::on_hover_move))
                .on_scroll(cx.listener(Self::on_scroll))
                .context_menu(move |menu, _, _| {
                    let item =
                        |label: &'static str,
                         enabled: bool,
                         op: fn(&mut Self, &mut Context<Self>)| {
                            let view = menu_view.clone();
                            PopupMenuItem::new(label).disabled(!enabled).on_click(
                                move |_, _, cx| {
                                    view.update(cx, op).ok();
                                },
                            )
                        };
                    menu.item(item("Select All", true, Self::select_all))
                        .separator()
                        .item(item("Cut", has_selection, Self::cut))
                        .item(item("Copy", has_selection, |this, cx| this.copy(cx)))
                        .item(item("Paste", true, Self::paste))
                })
                .child(grid),
        )
    }
}

/// A shell open in the dock.
pub struct ShellTab {
    pub id: u64,
    pub view: Entity<TerminalView>,
}

impl AppShell {
    /// Open a shell in pod `uid` (a row of the Pods view): in `container`,
    /// or its first app container. Every call opens a new tab.
    pub fn open_shell(
        &mut self,
        uid: &Uid,
        container: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.view, ResourceView::Pods(_)) {
            return;
        }
        let (Some(context), Some(pod)) = (&self.active_context, self.view.apply_target(uid, cx))
        else {
            return;
        };
        let context = context.to_string();
        if guard::refuse(&context, window, cx) {
            return;
        }
        let target = ExecTarget {
            context,
            namespace: pod.namespace,
            pod: pod.name,
            container,
        };
        if target.container.is_some() {
            self.add_shell_tab(target, &[], window, cx);
            return;
        }
        if let (Some(sel), FullObject::Loaded(extra)) = (&self.selected_row, &self.full_object)
            && sel == uid
        {
            let containers = containers(Some(&**extra));
            self.add_shell_tab(target, &containers, window, cx);
            return;
        }
        let fetch = (demo::demo_pods().is_none())
            .then(|| self.view.fetch_extra(uid, &target.context, cx))
            .flatten();
        let Some(fetch) = fetch else {
            self.add_shell_tab(target, &[], window, cx);
            return;
        };
        bridge::spawn_request_in(cx, window, fetch, move |this, res, window, cx| {
            if this.active_context.as_deref() != Some(target.context.as_str()) {
                return;
            }
            let containers = containers(res.ok().as_ref());
            this.add_shell_tab(target, &containers, window, cx);
        })
        .detach();
    }

    /// Open `target` in a new tab; without a container, the first app
    /// container of `containers` (`(name, init)`, in pod order).
    fn add_shell_tab(
        &mut self,
        mut target: ExecTarget,
        containers: &[(String, bool)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.container.is_none() {
            target.container = containers
                .iter()
                .find(|(_, init)| !init)
                .or_else(|| containers.first())
                .map(|(name, _)| name.clone());
        }
        let view = cx.new(|cx| TerminalView::pod(target, cx));
        self.push_shell_tab(view, window, cx);
    }

    /// Open a shell on node `uid` (a row of the Nodes view) in a new tab,
    /// with the custom pod or command `pod` names (the built-in pod if not
    /// listed), or the user's default for `None`.
    pub fn open_node_shell(
        &mut self,
        uid: &Uid,
        pod: Option<NodeShellChoice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.view, ResourceView::Nodes(_)) {
            return;
        }
        let (Some(context), Some(node)) = (&self.active_context, self.view.apply_target(uid, cx))
        else {
            return;
        };
        let context = context.to_string();
        if guard::refuse(&context, window, cx) {
            return;
        }
        let tab_default = self.active_tab_node_shell(cx);
        let shells = &AppSettings::get(cx).node_shell;
        let chosen = match pod {
            None => shells.default_shell_for(tab_default.as_deref()),
            Some(NodeShellChoice::Builtin) => NodeShellKind::Builtin,
            Some(NodeShellChoice::Custom(name)) => shells.shell(Some(&name)),
        };
        let view = match chosen {
            NodeShellKind::Command(c) => {
                let (name, template) = (c.name.clone(), c.command.clone());
                let ip = self.view.node_ip(uid, cx);
                cx.new(|cx| TerminalView::node_command(context, node.name, ip, name, template, cx))
            }
            NodeShellKind::Pod(p) => {
                let spec = NodeShellSpec::Custom {
                    manifest: p.manifest.clone(),
                    command: p.command.clone(),
                    container: p.container.clone(),
                };
                let name = p.name.clone();
                cx.new(|cx| TerminalView::node(context, node.name, spec, Some(&name), cx))
            }
            NodeShellKind::Builtin => cx
                .new(|cx| TerminalView::node(context, node.name, NodeShellSpec::Builtin, None, cx)),
        };
        self.push_shell_tab(view, window, cx);
    }

    /// Open a local terminal in a new tab, its `kubectl` on the active
    /// context (and the selected namespace).
    pub fn open_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(context) = self.active_context.as_ref().map(ToString::to_string) else {
            return;
        };
        let namespace = self.namespace.clone();
        let view = cx.new(|cx| TerminalView::local(context, namespace, cx));
        self.push_shell_tab(view, window, cx);
    }

    fn push_shell_tab(
        &mut self,
        view: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        view.read(cx).focus_handle().focus(window, cx);
        self.next_tab_id += 1;
        let id = self.next_tab_id;
        self.shells.push(ShellTab { id, view });
        self.add_dock_tab(DockTab::Shell(id), cx);
    }

    /// Focus shell tab `id`'s terminal.
    pub fn focus_shell(&self, id: u64, window: &mut Window, cx: &mut App) {
        if let Some(tab) = self.shells.iter().find(|t| t.id == id) {
            tab.view.read(cx).focus_handle().focus(window, cx);
        }
    }

    /// Close shell tab `id`, ending its session (and deleting its node-shell
    /// pod), and show its neighbour if it was shown.
    pub fn close_shell_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.shells.iter().position(|t| t.id == id) else {
            return;
        };
        self.forget_dock_tab(DockTab::Shell(id), cx);
        let tab = self.shells.remove(ix);
        tab.view.update(cx, TerminalView::shutdown);
        cx.notify();
    }

    /// Close every shell tab whose context fails `keep`. Local terminals
    /// stay: their `kubectl` keeps the context they were opened on.
    pub fn close_shells(&mut self, keep: impl Fn(&str) -> bool, cx: &mut Context<Self>) {
        let gone: Vec<u64> = self
            .shells
            .iter()
            .filter(|t| {
                let v = t.view.read(cx);
                !v.is_local() && !keep(v.context())
            })
            .map(|t| t.id)
            .collect();
        for id in gone {
            self.close_shell_tab(id, cx);
        }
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
    use crate::ui::testutil::{settle, shell_on_pod};

    /// A program that turned on mouse tracking gets press, drag, release
    /// and wheel reports instead of a local selection; Shift bypasses it.
    #[gpui::test]
    fn mouse_goes_to_a_program_that_tracks_it(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollEvent, point};
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::AppSettings::load(Some(
                crate::ui::testutil::settings_dir("term-mouse"),
            )));
            crate::ui::theme::init(cx);
            super::init(cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| {
            super::TerminalView::new(super::ShellKind::Pod, "ctx".into(), cx)
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        view.update(vcx, |v, cx| {
            v.input = Some(tx);
            v.parser.advance(&mut v.term, b"\x1b[?1002h\x1b[?1006h");
            cx.notify();
        });
        vcx.run_until_parked();
        let at = |vcx: &mut gpui::VisualTestContext, col: f32, row: f32| {
            view.read_with(vcx, |v, _| {
                let cell = v.metrics.as_ref().expect("drawn").cell;
                v.bounds.get().origin + point(cell.width * (col + 0.5), cell.height * (row + 0.5))
            })
        };
        let mut sent = || {
            let mut out = Vec::new();
            while let Ok(b) = rx.try_recv() {
                out.push(String::from_utf8(b).unwrap());
            }
            out
        };

        let (a, b) = (at(vcx, 2., 1.), at(vcx, 5., 3.));
        let none = Modifiers::none();
        vcx.simulate_mouse_down(a, MouseButton::Left, none);
        vcx.simulate_mouse_move(b, Some(MouseButton::Left), none);
        vcx.simulate_mouse_up(b, MouseButton::Left, none);
        assert_eq!(sent(), ["\x1b[<0;3;2M", "\x1b[<32;6;4M", "\x1b[<0;6;4m"]);
        view.read_with(vcx, |v, _| assert!(v.term.selection.is_none()));

        vcx.simulate_event(ScrollEvent {
            position: a,
            delta: ScrollDelta::Lines(point(0., 1.)),
            ..Default::default()
        });
        assert_eq!(sent(), ["\x1b[<64;3;2M"]);

        let shift = Modifiers::shift();
        vcx.simulate_mouse_down(a, MouseButton::Left, shift);
        vcx.simulate_mouse_move(b, Some(MouseButton::Left), shift);
        vcx.simulate_mouse_up(b, MouseButton::Left, shift);
        assert_eq!(sent(), Vec::<String>::new());
        view.read_with(vcx, |v, _| assert!(v.term.selection.is_some()));
    }

    // The scenario is a plain fn: `#[gpui::test]` overflows rustc's stack on
    // long bodies.
    #[gpui::test]
    async fn pod_shell_takes_keys_and_shows_output(cx: &mut gpui::TestAppContext) {
        type_into_a_shell(cx).await;
    }

    async fn type_into_a_shell(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, uid)) = shell_on_pod(cx, "term", "term-pod", "sleep 3600").await
        else {
            return;
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_shell(&uid, None, window, cx);
        });
        settle(&mut vcx, 4000).await;
        let (id, view) = app.read_with(&vcx, |shell, _| {
            (shell.shells[0].id, shell.shells[0].view.clone())
        });
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.focus_shell(id, window, cx)
        });
        vcx.simulate_input("echo orlens-$((6*7))");
        vcx.simulate_keystrokes("enter");
        settle(&mut vcx, 2500).await;
        // Tab and Shift-Tab go to the shell (completion), not to the root's
        // focus cycling.
        vcx.simulate_input("ech");
        vcx.simulate_keystrokes("tab shift-tab");
        settle(&mut vcx, 500).await;
        view.update_in(&mut vcx, |v, window, _| {
            assert!(
                v.focus_handle().is_focused(window),
                "Tab moved focus off the terminal"
            );
        });
        vcx.simulate_keystrokes("ctrl-c");
        settle(&mut vcx, 500).await;
        view.update_in(&mut vcx, |v, _, cx| {
            v.type_bytes(b"echo second\n".to_vec(), cx);
            v.resize_to((100, 30), cx);
            v.copy(cx);
        });
        settle(&mut vcx, 1500).await;
        // Exiting the shell ends the session; restarting reconnects.
        view.update(&mut vcx, |v, cx| v.type_bytes(b"exit\n".to_vec(), cx));
        settle(&mut vcx, 2500).await;
        view.update(&mut vcx, |v, cx| v.restart(cx));
        settle(&mut vcx, 2500).await;
        view.update(&mut vcx, |v, cx| v.shutdown(cx));
        app.update_in(&mut vcx, |shell, _, cx| shell.close_shell_tab(id, cx));
    }
}
