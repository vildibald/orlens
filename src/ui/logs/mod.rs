//! The dock's Logs tab: one pod container's log, pinned to that pod until
//! another is opened.
//!
//! Its own entity, so streamed lines re-render only this pane. Lines live in
//! a bounded [`LogBuffer`]; only the visible rows are built, as fixed-height
//! rows (`uniform_list`, scrolls sideways) or wrapped rows (`list`).

mod buffer;
mod selection;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    Disableable as _, IndexPath, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::buffer::{LogBuffer, LogLine, Pushed};
use self::selection::Pos;
use super::drag_scroll::{DragScroll, edge_speed};
use super::resource_table::{Extra, ResourceView};
use super::theme::{Tokens, tokens, zpx};
use crate::app::{AppShell, DockTab, FullObject};
use crate::backend::logs::{self, LogEvent, LogOpts, LogTarget};
use crate::backend::store::{Uid, demo};
use crate::backend::{Backend, StreamGuard, bridge};

/// Lines read from the end when a log opens.
const TAIL: i64 = 1000;
/// Height of an unwrapped row at 100% zoom.
const ROW_H: f32 = 18.;
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Where the stream is.
enum Status {
    Connecting,
    Streaming,
    /// Lost the stream; trying again after this long.
    Reconnecting(Duration),
    /// Finished: a previous container's log, or the container exited.
    Ended,
    Error(String),
}

struct LogSession {
    target: LogTarget,
    /// Container names of the pod, init containers included.
    containers: Vec<String>,
    previous: bool,
    buffer: LogBuffer,
    status: Status,
    /// Sequence number of the line the search moved to.
    active: Option<u64>,
    backoff: Duration,
    downloading: bool,
    /// Applies the stream's lines; dropping it (or `guard`) stops it.
    stream: Task<()>,
    guard: Option<StreamGuard>,
    reconnect: Task<()>,
    download_task: Task<()>,
}

pub struct LogsView {
    session: Option<LogSession>,
    wrap: bool,
    timestamps: bool,
    search: Entity<InputState>,
    container_select: Entity<SelectState<SearchableVec<String>>>,
    /// Unwrapped rows.
    scroll: UniformListScrollHandle,
    /// Whether unwrapped rows stick to the end; wrapped rows ask `list`.
    following: bool,
    /// Wrapped rows.
    list: ListState,
    /// The selection's `(anchor, head)` carets, either order.
    selection: Option<(Pos, Pos)>,
    /// Scrolls while a drag-selection is held past the top or bottom edge.
    drag_scroll: DragScroll,
    /// The part of the rows' area last drawn on screen.
    viewport: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl LogsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        let container_select = cx
            .new(|cx| SelectState::new(SearchableVec::new(Vec::<String>::new()), None, window, cx));
        let subs = vec![
            cx.subscribe_in(
                &search,
                window,
                |this, input, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        let q = input.read(cx).value().to_string();
                        if let Some(s) = &mut this.session {
                            s.buffer.set_query(&q);
                            s.active = None;
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        this.step_match(!*shift, window, cx);
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &container_select,
                window,
                |this, _, ev: &SelectEvent<SearchableVec<String>>, window, cx| {
                    if let SelectEvent::Confirm(Some(name)) = ev {
                        this.switch(Some(name.clone()), None, window, cx);
                    }
                },
            ),
        ];
        let list = ListState::new(0, ListAlignment::Top, px(200.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            session: None,
            wrap: false,
            timestamps: false,
            search,
            container_select,
            scroll: UniformListScrollHandle::new(),
            following: true,
            list,
            selection: None,
            drag_scroll: DragScroll::default(),
            viewport: Rc::default(),
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    /// Show `container` (the first app container if `None`) of `pod`,
    /// whose containers are `containers`, from the last [`TAIL`] lines on.
    pub fn open(
        &mut self,
        target: LogTarget,
        containers: Vec<String>,
        previous: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = target
            .container
            .as_ref()
            .and_then(|c| containers.iter().position(|n| n == c));
        self.container_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(containers.clone()), window, cx);
            s.set_selected_index(selected.map(|i| IndexPath::default().row(i)), window, cx);
        });
        self.session = Some(LogSession {
            target,
            containers,
            previous,
            buffer: LogBuffer::default(),
            status: Status::Connecting,
            active: None,
            backoff: MIN_BACKOFF,
            downloading: false,
            stream: Task::ready(()),
            guard: None,
            reconnect: Task::ready(()),
            download_task: Task::ready(()),
        });
        let q = self.search.read(cx).value().to_string();
        if let Some(s) = &mut self.session {
            s.buffer.set_query(&q);
        }
        self.reset_view();
        self.set_following(true);
        self.start(tail(), cx);
        cx.notify();
    }

    /// Context of the open log.
    pub fn context(&self) -> Option<&str> {
        self.target().map(|t| t.context.as_str())
    }

    /// The pod container shown.
    pub fn target(&self) -> Option<&LogTarget> {
        self.session.as_ref().map(|s| &s.target)
    }

    /// Restart on another container and/or the previous instance.
    pub fn switch(
        &mut self,
        container: Option<String>,
        previous: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = &mut self.session else {
            return;
        };
        let container = container.or_else(|| s.target.container.clone());
        if let Some(c) = &container {
            self.container_select.update(cx, |sel, cx| {
                if sel.selected_value() != Some(c) {
                    sel.set_selected_value(c, window, cx);
                }
            });
        }
        let previous = previous.unwrap_or(s.previous);
        if container == s.target.container && previous == s.previous {
            return;
        }
        s.target.container = container;
        s.previous = previous;
        s.buffer.clear();
        s.active = None;
        s.backoff = MIN_BACKOFF;
        self.reset_view();
        self.set_following(true);
        self.start(tail(), cx);
        cx.notify();
    }

    /// (Re)open the stream with `opts`; `previous` comes from the session.
    fn start(&mut self, opts: LogOpts, cx: &Context<Self>) {
        let Some(s) = &mut self.session else {
            return;
        };
        let opts = LogOpts {
            previous: s.previous,
            ..opts
        };
        let backend = Backend::global(cx);
        let (rx, guard) = if demo::demo_pods().is_some() {
            let pod = s.target.pod.clone();
            backend.stream(move |_| logs::demo_stream(pod, demo_rate()))
        } else {
            let target = s.target.clone();
            backend.stream(move |pool| logs::stream(pool, target, opts))
        };
        s.status = Status::Connecting;
        s.reconnect = Task::ready(());
        s.guard = Some(guard);
        s.stream = bridge::spawn_batched(cx, rx, Self::on_events);
    }

    fn on_events(&mut self, events: Vec<LogEvent>, cx: &mut Context<Self>) {
        let Some(s) = &mut self.session else {
            return;
        };
        let mut lines = Vec::new();
        let mut end = None;
        for ev in events {
            match ev {
                LogEvent::Lines(l) => lines.extend(l),
                LogEvent::Ended => end = Some(None),
                LogEvent::Error { msg, retry } => end = Some(Some((msg, retry))),
            }
        }
        if matches!(s.status, Status::Connecting) {
            s.status = Status::Streaming;
        }
        if !lines.is_empty() {
            s.backoff = MIN_BACKOFF;
            let pushed = s.buffer.push(lines);
            self.on_pushed(pushed, cx);
        }
        if let Some(end) = end {
            self.on_end(end, cx);
        }
    }

    /// The stream closed: reconnect after a backoff while following a live
    /// container, unless the server said it cannot work.
    fn on_end(&mut self, err: Option<(String, bool)>, cx: &Context<Self>) {
        let Some(s) = &mut self.session else {
            return;
        };
        s.guard = None;
        match err {
            Some((msg, false)) => {
                s.status = Status::Error(msg);
                return;
            }
            _ if s.previous => {
                s.status = Status::Ended;
                return;
            }
            Some((msg, true)) if s.buffer.len() == 0 => {
                // Never got anything: show the error while retrying.
                s.status = Status::Error(msg);
            }
            _ => s.status = Status::Reconnecting(s.backoff),
        }
        let delay = s.backoff;
        s.backoff = (s.backoff * 2).min(MAX_BACKOFF);
        s.reconnect = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                let since = this.session.as_mut().and_then(|s| s.buffer.begin_resume());
                let opts = since.map_or_else(tail, |t| LogOpts {
                    since_time: Some(t),
                    ..LogOpts::default()
                });
                this.start(opts, cx);
                cx.notify();
            });
        });
    }

    /// Keep the list in step with lines added and evicted.
    fn on_pushed(&mut self, p: Pushed, cx: &App) {
        if self.wrap {
            if p.evicted > 0 {
                self.list.splice(0..p.evicted, 0);
            }
            let n = self.list.item_count();
            self.list.splice(n..n, p.added);
            return;
        }
        // Scrolled away from the end since the last batch: stop following;
        // scrolled back to it: follow again.
        match self.scroll.is_scrolled_to_end() {
            Some(false) => self.following = false,
            Some(true) => self.following = true,
            None => {}
        }
        if self.following {
            self.scroll.scroll_to_bottom();
        } else if p.evicted > 0 {
            // Keep the rows in view in place while older ones go.
            let base = &self.scroll.0.borrow().base_handle;
            let mut offset = base.offset();
            #[allow(clippy::cast_precision_loss)]
            let shift = px(ROW_H) * crate::ui::theme::zoom(cx) * p.evicted as f32;
            offset.y = (offset.y + shift).min(px(0.));
            base.set_offset(offset);
        }
    }

    fn len(&self) -> usize {
        self.session.as_ref().map_or(0, |s| s.buffer.len())
    }

    fn reset_view(&mut self) {
        self.selection = None;
        self.drag_scroll.stop();
        let len = self.len();
        self.list.reset(len);
        self.scroll = UniformListScrollHandle::new();
    }

    fn following(&self) -> bool {
        if self.wrap {
            self.list.is_following_tail()
        } else {
            self.following
        }
    }

    fn set_following(&mut self, on: bool) {
        self.following = on;
        if on {
            self.list.set_follow_mode(FollowMode::Tail);
            self.scroll.scroll_to_bottom();
        } else {
            self.list.pause_following_tail();
        }
    }

    fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        let follow = self.following();
        self.wrap = !self.wrap;
        self.reset_view();
        self.set_following(follow);
        cx.notify();
    }

    /// Move to the next (`forward`, newer) or previous search match.
    fn step_match(&mut self, forward: bool, _: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &mut self.session else {
            return;
        };
        let Some(seq) = s.buffer.next_match(s.active, forward) else {
            return;
        };
        s.active = Some(seq);
        let Some(ix) = s.buffer.index_of(seq) else {
            return;
        };
        self.set_following(false);
        if self.wrap {
            self.list.scroll_to_reveal_item(ix);
        } else {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// The selection's ends in order, clipped to the lines still held;
    /// None when it selects nothing.
    fn selection_span(&self) -> Option<(Pos, Pos)> {
        let s = self.session.as_ref()?;
        let (lo, hi) = selection::ordered(self.selection?.0, self.selection?.1);
        let first = s.buffer.seq(0);
        let last = (first + s.buffer.len() as u64).checked_sub(1)?;
        let lo = if lo.seq < first {
            Pos::new(first, 0)
        } else {
            lo
        };
        let hi = if hi.seq > last {
            Pos::new(last, usize::MAX)
        } else {
            hi
        };
        (lo < hi).then_some((lo, hi))
    }

    /// Row `line`'s selectable text: its timestamp and a space when shown,
    /// then the line; and where the line starts in it.
    fn selectable(&self, line: &LogLine) -> (String, usize) {
        if self.timestamps {
            let ts = ts_label(line);
            let offset = ts.len() + 1;
            (format!("{ts} {}", line.text), offset)
        } else {
            (line.text.to_string(), 0)
        }
    }

    /// Select every line still held.
    fn select_all(&mut self, cx: &mut Context<Self>) {
        let Some(s) = &self.session else {
            return;
        };
        if s.buffer.len() > 0 {
            let first = s.buffer.seq(0);
            let last = first + s.buffer.len() as u64 - 1;
            self.selection = Some((Pos::new(first, 0), Pos::new(last, usize::MAX)));
            cx.notify();
        }
    }

    /// Put the selected text on the clipboard.
    fn copy_selection(&self, cx: &App) {
        let (Some(s), Some((lo, hi))) = (&self.session, self.selection_span()) else {
            return;
        };
        let lines: Vec<String> = (lo.seq..=hi.seq)
            .filter_map(|seq| s.buffer.get(s.buffer.index_of(seq)?))
            .zip(lo.seq..)
            .map(|(line, seq)| {
                let (text, _) = self.selectable(line);
                let r = selection::row_span(lo, hi, seq, text.len()).unwrap_or_default();
                let start = selection::floor_boundary(&text, r.start);
                text[start..selection::floor_boundary(&text, r.end).max(start)].to_owned()
            })
            .collect();
        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.session {
            s.buffer.clear();
            s.active = None;
        }
        self.reset_view();
        self.set_following(true);
        cx.notify();
    }

    /// Ask where to save, then copy the container's whole log there.
    fn download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if demo::demo_pods().is_some() {
            window.push_notification(
                Notification::info("Downloading is not available in demo mode"),
                cx,
            );
            return;
        }
        let Some(s) = &mut self.session else {
            return;
        };
        let name = format!(
            "{}{}{}.log",
            s.target.pod,
            s.target
                .container
                .as_ref()
                .map_or_default(|c| format!("-{c}")),
            if s.previous { "-previous" } else { "" }
        );
        let picked = cx.prompt_for_new_path(&download_dir(), Some(&name));
        let (target, previous, timestamps) = (s.target.clone(), s.previous, self.timestamps);
        s.downloading = true;
        cx.notify();
        s.download_task = cx.spawn_in(window, async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(Some(path))) => Ok(path),
                Ok(Err(e)) => Err(e),
                // Cancelled.
                Ok(Ok(None)) | Err(_) => {
                    let _ = this.update(cx, Self::download_done);
                    return;
                }
            };
            let res = match path {
                Ok(path) => {
                    let Ok(fut) = this.update(cx, |_, cx| {
                        let p = path.clone();
                        Backend::global(cx).request(move |pool| {
                            logs::download(pool, target, previous, timestamps, p)
                        })
                    }) else {
                        return;
                    };
                    fut.await.map(|bytes| (bytes, path))
                }
                Err(e) => Err(e),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.download_done(cx);
                let note = match res {
                    Ok((bytes, path)) => Notification::success(format!(
                        "Saved {} to {}",
                        size(bytes),
                        path.display()
                    )),
                    Err(e) => Notification::error(format!("{e:#}")).title("Cannot download logs"),
                };
                window.push_notification(note, cx);
            });
        });
    }

    fn download_done(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.session {
            s.downloading = false;
        }
        cx.notify();
    }

    fn toolbar(&self, s: &LogSession, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let label = match &s.target.container {
            Some(c) if s.containers.len() <= 1 => {
                format!("{}/{} · {c}", s.target.namespace, s.target.pod)
            }
            _ => format!("{}/{}", s.target.namespace, s.target.pod),
        };
        h_flex()
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(t.separator)
            .text_size(zpx(12.))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(label),
            )
            .when(s.containers.len() > 1, |r| {
                r.child(
                    div()
                        .w(px(160.))
                        .flex_shrink_0()
                        .child(Select::new(&self.container_select).small()),
                )
            })
            .child(status(&t, &s.status))
            .child(div().flex_1())
            .child(self.switches(s, cx))
            .child(self.search_controls(s, cx))
            .child(
                Button::new("logs-follow")
                    .small()
                    .when_else(
                        self.following(),
                        ButtonVariants::primary,
                        ButtonVariants::ghost,
                    )
                    .label("Follow")
                    .tooltip("Stick to the newest lines")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let on = !this.following();
                        this.set_following(on);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("logs-clear")
                    .small()
                    .ghost()
                    .label("Clear")
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
            .child(
                Button::new("logs-download")
                    .small()
                    .ghost()
                    .label("Download")
                    .loading(s.downloading)
                    .tooltip("Save the container's whole log to a file")
                    .on_click(cx.listener(|this, _, window, cx| this.download(window, cx))),
            )
    }

    /// Previous, Timestamps and Wrap.
    fn switches(&self, s: &LogSession, cx: &Context<Self>) -> Div {
        h_flex()
            .gap_2()
            .child(
                Switch::new("logs-previous")
                    .small()
                    .label("Previous")
                    .checked(s.previous)
                    .tooltip("The previous, terminated instance of the container")
                    .on_click(cx.listener(|this, on: &bool, window, cx| {
                        this.switch(None, Some(*on), window, cx);
                    })),
            )
            .child(
                Switch::new("logs-timestamps")
                    .small()
                    .label("Timestamps")
                    .checked(self.timestamps)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.timestamps = *on;
                        // Carets count the timestamp in.
                        this.selection = None;
                        cx.notify();
                    })),
            )
            .child(
                Switch::new("logs-wrap")
                    .small()
                    .label("Wrap")
                    .checked(self.wrap)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_wrap(cx))),
            )
    }

    /// Search box, match count and previous/next buttons.
    fn search_controls(&self, s: &LogSession, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let matches = s.buffer.matches().len();
        let count = if s.buffer.query().is_empty() {
            String::new()
        } else {
            s.active
                .and_then(|a| s.buffer.match_position(a))
                .map_or_else(|| format!("{matches}"), |pos| format!("{pos}/{matches}"))
        };
        h_flex()
            .gap_1()
            .child(
                div()
                    .w(px(180.))
                    .child(Input::new(&self.search).small().cleanable(true)),
            )
            .child(
                div()
                    .min_w(px(40.))
                    .text_color(if matches == 0 && !count.is_empty() {
                        t.danger
                    } else {
                        t.text_muted
                    })
                    .child(count),
            )
            .child(
                Button::new("logs-prev-match")
                    .small()
                    .ghost()
                    .label("↑")
                    .tooltip("Previous match (Shift+Enter)")
                    .disabled(matches == 0)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_match(false, window, cx);
                    })),
            )
            .child(
                Button::new("logs-next-match")
                    .small()
                    .ghost()
                    .label("↓")
                    .tooltip("Next match (Enter)")
                    .disabled(matches == 0)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_match(true, window, cx);
                    })),
            )
    }

    /// Row `ix` of the buffer.
    fn row(&self, ix: usize, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(s) = &self.session else {
            return div().into_any_element();
        };
        let Some(line) = s.buffer.get(ix) else {
            return div().into_any_element();
        };
        let seq = s.buffer.seq(ix);
        let active = s.active == Some(seq);
        let hl = HighlightStyle {
            background_color: Some(if active {
                t.warning.opacity(0.6)
            } else {
                t.accent_bg
            }),
            ..HighlightStyle::default()
        };
        let sel_style = HighlightStyle {
            background_color: Some(t.accent.opacity(0.45)),
            ..HighlightStyle::default()
        };
        let ts = self.timestamps.then(|| ts_label(line));
        let offset = ts.as_ref().map_or(0, |ts| ts.len() + 1);
        let full_len = offset + line.text.len();
        let span = self
            .selection_span()
            .and_then(|(lo, hi)| selection::row_span(lo, hi, seq, full_len));
        let part =
            |start: usize, len: usize| span.as_ref().and_then(|r| selection::clip(r, start, len));
        let search = s
            .buffer
            .query()
            .ranges(&line.text)
            .into_iter()
            .map(|r| (r, hl))
            .collect();
        let text = StyledText::new(line.text.clone()).with_highlights(selection::overlay(
            search,
            part(offset, line.text.len()),
            sel_style,
        ));
        let ts = ts.map(|ts| {
            let sel = part(0, ts.len());
            StyledText::new(ts).with_highlights(selection::overlay(Vec::new(), sel, sel_style))
        });
        // Turns a pointer position into a caret in the row's selectable text.
        let (text_layout, ts_layout) = (
            text.layout().clone(),
            ts.as_ref().map(|t| t.layout().clone()),
        );
        let caret = move |p: Point<Pixels>| match &ts_layout {
            Some(tl) if p.x < text_layout.bounds().left() => selection::hit(tl, p),
            _ => offset + selection::hit(&text_layout, p),
        };
        let caret_move = caret.clone();
        h_flex()
            .id(("log-row", ix))
            .items_start()
            .px_3()
            .gap_3()
            .when(!self.wrap, |r| r.h(zpx(ROW_H)).whitespace_nowrap())
            .when(active, |r| r.bg(t.island_bg_hover))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.press(seq, caret(ev.position), ev, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                if ev.pressed_button == Some(MouseButton::Left)
                    && this.drag_scroll.is_held()
                    && let Some((a, h)) = this.selection
                {
                    let head = Pos::new(seq, caret_move(ev.position));
                    if h != head {
                        this.selection = Some((a, head));
                        cx.notify();
                    }
                }
            }))
            .when_some(ts, |r, ts| {
                r.child(div().flex_shrink_0().text_color(t.text_muted).child(ts))
            })
            .child(if self.wrap {
                div().flex_1().min_w_0().child(text)
            } else {
                div().flex_shrink_0().child(text)
            })
            .into_any_element()
    }

    /// A left press at caret `col` of row `seq`: a click places the caret
    /// (Shift extends the selection to it), a double-click selects the word
    /// and a triple-click the row.
    fn press(&mut self, seq: u64, col: usize, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let at = Pos::new(seq, col);
        let row = || {
            let s = self.session.as_ref()?;
            let line = s.buffer.get(s.buffer.index_of(seq)?)?;
            Some(self.selectable(line).0)
        };
        self.selection = match ev.click_count {
            2 => row().map(|text| {
                let w = selection::word_at(&text, col);
                (Pos::new(seq, w.start), Pos::new(seq, w.end))
            }),
            n if n >= 3 => Some((Pos::new(seq, 0), Pos::new(seq, usize::MAX))),
            _ => match self.selection {
                Some((a, _)) if ev.modifiers.shift => Some((a, at)),
                _ => Some((at, at)),
            },
        };
        self.drag_scroll.begin();
        cx.notify();
    }

    /// Records where the rows are drawn and, while a selection is dragged,
    /// follows the pointer window-wide so the drag can go past the edges.
    fn drag_overlay(&self, cx: &Context<Self>) -> impl IntoElement {
        let viewport = self.viewport.clone();
        let dragging = self.drag_scroll.is_held();
        let view = cx.entity().downgrade();
        canvas(
            // Only the part not clipped away: the rows may overflow it.
            move |b, window, _| viewport.set(b.intersect(&window.content_mask().bounds)),
            move |_, (), window, _| {
                if !dragging {
                    return;
                }
                let v = view.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let (pos, held) =
                            (ev.position, ev.pressed_button == Some(MouseButton::Left));
                        v.update(cx, |this, cx| this.drag_to(pos, held, cx)).ok();
                    }
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                        view.update(cx, Self::end_drag).ok();
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag_scroll.is_held() {
            self.drag_scroll.stop();
            cx.notify();
        }
    }

    /// Pointer moved during a drag-selection; rows under it extend the
    /// selection themselves, this scrolls while it is past an edge.
    fn drag_to(&mut self, pos: Point<Pixels>, held: bool, cx: &mut Context<Self>) {
        if !held {
            self.end_drag(cx);
            return;
        }
        self.drag_scroll.update(pos);
        if self.drag_speed(cx) != 0 {
            self.drag_scroll
                .ensure_running(cx, |v| &mut v.drag_scroll, Self::drag_tick);
        }
    }

    fn row_h(cx: &App) -> Pixels {
        px(ROW_H) * crate::ui::theme::zoom(cx)
    }

    /// Rows a held drag scrolls per tick (negative: up, to older lines).
    fn drag_speed(&self, cx: &App) -> i32 {
        match self.drag_scroll.pos() {
            Some(pos) if self.drag_scroll.is_held() => {
                edge_speed(self.viewport.get(), pos.y, Self::row_h(cx))
            }
            _ => 0,
        }
    }

    /// Extend the selection to the row at the edge being dragged past, then
    /// scroll on; false once there is nothing more to scroll.
    fn drag_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let speed = self.drag_speed(cx);
        let len = self.len();
        if speed == 0 || len == 0 {
            return false;
        }
        let row_h = Self::row_h(cx);
        #[allow(clippy::cast_precision_loss)]
        let distance = row_h * speed as f32;
        let (edge, moved) = if self.wrap {
            let top = self.list.logical_scroll_top();
            let edge = if speed < 0 {
                top.item_ix
            } else {
                let mut ix = top.item_ix;
                while ix + 1 < len && self.list.item_is_below_viewport(ix + 1) == Some(false) {
                    ix += 1;
                }
                ix
            };
            let moved = if speed < 0 {
                top.item_ix > 0 || top.offset_in_item > px(0.)
            } else {
                self.list.is_scrolled_to_end() != Some(true)
            };
            if moved {
                self.list.scroll_by(distance);
            }
            (edge, moved)
        } else {
            let base = &self.scroll.0.borrow().base_handle;
            let mut offset = base.offset();
            let max = base.max_offset().y;
            let height = self.viewport.get().size.height;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let edge = if speed < 0 {
                (-offset.y / row_h) as usize
            } else {
                ((((-offset.y + height) / row_h) as usize).max(1) - 1).min(len - 1)
            };
            let y = (offset.y - distance).clamp(-max, px(0.));
            let moved = y != offset.y;
            offset.y = y;
            base.set_offset(offset);
            (edge.min(len - 1), moved)
        };
        if speed < 0 {
            self.set_following(false);
        }
        if let (Some(s), Some((anchor, _))) = (&self.session, self.selection) {
            // Past the top edge the row is taken from its start, past the
            // bottom to its end.
            let col = if speed < 0 { 0 } else { usize::MAX };
            self.selection = Some((anchor, Pos::new(s.buffer.seq(edge), col)));
        }
        cx.notify();
        moved
    }

    fn body(&self, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let len = self.len();
        if len == 0 {
            let msg = match self.session.as_ref().map(|s| &s.status) {
                Some(Status::Error(e)) => return centered(t, e.clone().into(), t.danger),
                Some(Status::Connecting) => "Loading…",
                _ => "No log lines.",
            };
            return centered(t, msg.into(), t.text_muted);
        }
        let rows = if self.wrap {
            div()
                .size_full()
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, ix, _, cx| this.row(ix, cx)),
                    )
                    .size_full(),
                )
                .child(self.drag_overlay(cx))
                .vertical_scrollbar(&self.list)
                .into_any_element()
        } else {
            div()
                .size_full()
                .child(
                    uniform_list(
                        "log-rows",
                        len,
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                    .with_width_from_item(self.session.as_ref().and_then(|s| s.buffer.longest()))
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .child(self.drag_overlay(cx))
                .vertical_scrollbar(&self.scroll)
                .horizontal_scrollbar(&self.scroll)
                .into_any_element()
        };
        let view = cx.entity().downgrade();
        let has_selection = self.selection_span().is_some();
        div()
            .id("log-body")
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| this.focus.focus(window, cx)),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                let k = &ev.keystroke;
                if k.key == "c" && (k.modifiers.platform || k.modifiers.control) {
                    this.copy_selection(cx);
                    cx.stop_propagation();
                } else if k.key == "escape" && this.selection.take().is_some() {
                    cx.notify();
                }
            }))
            .flex_1()
            .min_h_0()
            .py_1()
            .font_family(t.font_mono)
            .text_size(zpx(12.))
            .context_menu(move |menu, _, _| {
                let (select_view, copy_view) = (view.clone(), view.clone());
                menu.item(PopupMenuItem::new("Select All").on_click(move |_, _, cx| {
                    select_view.update(cx, Self::select_all).ok();
                }))
                .separator()
                .item(
                    PopupMenuItem::new("Copy")
                        .disabled(!has_selection)
                        .on_click(move |_, _, cx| {
                            copy_view
                                .update(cx, |this, cx| this.copy_selection(cx))
                                .ok();
                        }),
                )
            })
            .child(rows)
            .into_any_element()
    }
}

/// One pod's log open in the dock.
pub struct LogTab {
    pub id: u64,
    pub view: Entity<LogsView>,
}

impl AppShell {
    /// Show the logs of pod `uid` (a row of the Pods view) in the dock:
    /// `container`, or its first app container; the previous instance if
    /// `previous`. A pod already open keeps its tab, which switches to
    /// `container`/`previous` if given; any other pod gets a new tab once its
    /// containers are read (unless the drawer has them).
    pub fn open_logs(
        &mut self,
        uid: &Uid,
        container: Option<String>,
        previous: bool,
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
        let target = LogTarget {
            context: context.to_string(),
            namespace: pod.namespace,
            pod: pod.name,
            container,
        };
        self.dock_open = true;
        cx.notify();
        let open = self.logs.iter().find(|tab| {
            tab.view.read(cx).target().is_some_and(|t| {
                t.context == target.context
                    && t.namespace == target.namespace
                    && t.pod == target.pod
            })
        });
        if let Some(tab) = open {
            let (id, view) = (tab.id, tab.view.clone());
            self.show_dock_tab(DockTab::Logs(id), window, cx);
            let switch_to = target.container.clone();
            view.update(cx, |v, cx| {
                // From the context menu (no container): just show the tab.
                if switch_to.is_some() || previous {
                    v.switch(switch_to, Some(previous), window, cx);
                }
            });
            return;
        }
        if let (Some(sel), FullObject::Loaded(extra)) = (&self.selected_row, &self.full_object)
            && sel == uid
        {
            let containers = containers(Some(&**extra));
            self.add_log_tab(target, containers, previous, window, cx);
            return;
        }
        let fetch = (demo::demo_pods().is_none())
            .then(|| self.view.fetch_extra(uid, &target.context, cx))
            .flatten();
        let Some(fetch) = fetch else {
            self.add_log_tab(target, Vec::new(), previous, window, cx);
            return;
        };
        bridge::spawn_request_in(cx, window, fetch, move |this, res, window, cx| {
            // The context changed meanwhile.
            if this.active_context.as_deref() != Some(target.context.as_str()) {
                return;
            }
            let containers = containers(res.ok().as_ref());
            this.add_log_tab(target, containers, previous, window, cx);
        })
        .detach();
    }

    /// Open `target` in a new tab and show it; without a container, the
    /// first app container of `containers` (`(name, init)`, in pod order).
    fn add_log_tab(
        &mut self,
        mut target: LogTarget,
        containers: Vec<(String, bool)>,
        previous: bool,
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
        let names = containers.into_iter().map(|(name, _)| name).collect();
        let view = cx.new(|cx| {
            let mut v = LogsView::new(window, cx);
            v.open(target, names, previous, window, cx);
            v
        });
        self.next_tab_id += 1;
        let id = self.next_tab_id;
        self.logs.push(LogTab { id, view });
        self.add_dock_tab(DockTab::Logs(id), cx);
    }

    /// Close log tab `id`, showing its neighbour if it was shown. Dropping
    /// its view stops the stream.
    pub fn close_log_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.logs.iter().position(|t| t.id == id) else {
            return;
        };
        self.forget_dock_tab(DockTab::Logs(id), cx);
        self.logs.remove(ix);
        cx.notify();
    }

    /// Close every log tab whose context fails `keep`.
    pub fn close_logs(&mut self, keep: impl Fn(&str) -> bool, cx: &mut Context<Self>) {
        let gone: Vec<u64> = self
            .logs
            .iter()
            .filter(|t| !t.view.read(cx).context().is_some_and(&keep))
            .map(|t| t.id)
            .collect();
        for id in gone {
            self.close_log_tab(id, cx);
        }
    }
}

impl Render for LogsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(s) = &self.session else {
            return v_flex().size_full().child(centered(
                &t,
                "Open logs from a pod's details or context menu.".into(),
                t.text_muted,
            ));
        };
        v_flex()
            .size_full()
            .child(self.toolbar(s, cx))
            .child(self.body(&t, cx))
    }
}

/// A pod's containers as `(name, init)`.
pub fn containers(pod: Option<&Extra>) -> Vec<(String, bool)> {
    pod.map_or_default(|e| {
        e.details
            .containers
            .iter()
            .map(|c| (c.name.clone(), c.init))
            .collect()
    })
}

fn status(t: &Tokens, s: &Status) -> Div {
    let (text, color) = match s {
        Status::Connecting => ("Connecting…".to_owned(), t.text_muted),
        Status::Streaming => ("● Live".to_owned(), t.success),
        Status::Reconnecting(d) => (format!("Reconnecting in {}s…", d.as_secs()), t.warning),
        Status::Ended => ("Ended".to_owned(), t.text_muted),
        Status::Error(e) => (e.clone(), t.danger),
    };
    div()
        .min_w_0()
        .flex_shrink(1.)
        .truncate()
        .text_color(color)
        .child(text)
}

/// Line `line`'s timestamp as shown, or blanks as wide when it has none.
fn ts_label(line: &LogLine) -> String {
    line.ts.map_or_else(
        || " ".repeat(24),
        |ts| ts.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
    )
}

fn centered(t: &Tokens, msg: SharedString, color: Hsla) -> AnyElement {
    v_flex()
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .px_3()
        .font_family(t.font_ui)
        .text_color(color)
        .child(msg)
        .into_any_element()
}

const fn tail() -> LogOpts {
    LogOpts {
        previous: false,
        tail_lines: Some(TAIL),
        since_time: None,
    }
}

/// Demo log lines per second, from `ORLENS_DEMO_LOG_RATE` (default 200).
fn demo_rate() -> u32 {
    std::env::var("ORLENS_DEMO_LOG_RATE")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(200)
}

/// `~/Downloads` if it exists, else the home folder, else the working one.
fn download_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    match home {
        Some(h) if h.join("Downloads").is_dir() => h.join("Downloads"),
        Some(h) => h,
        None => PathBuf::from("."),
    }
}

/// `512 B`, `1.5 KiB`, `12.3 MiB`.
fn size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KiB", b / 1024.0)
    } else {
        format!("{:.1} MiB", b / (1024.0 * 1024.0))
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

    // The scenario is a plain fn: `#[gpui::test]` overflows rustc's stack on
    // long bodies.
    #[gpui::test]
    async fn log_tab_follows_wraps_searches_and_clears(cx: &mut gpui::TestAppContext) {
        use_the_log_tab(cx).await;
    }

    #[gpui::test]
    fn drags_and_clicks_select_characters(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};

        use crate::backend::ClientPool;
        use crate::backend::logs::RawLine;
        use crate::ui::testutil;

        cx.executor().allow_parking();
        cx.update(|cx| {
            testutil::init(cx, ClientPool::default(), testutil::settings_dir("logsel"));
        });
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
                        None,
                        gpui::size(px(900.), px(400.)),
                        cx,
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| gpui::AppContext::new(cx, |cx| super::LogsView::new(window, cx)),
            )
            .expect("open log window")
        });
        let mut vcx = gpui::VisualTestContext::from_window(window, cx);
        view.update(&mut vcx, |v, cx| {
            let mut buffer = super::LogBuffer::new(100, 1 << 20);
            buffer.push(
                ["alpha beta gamma", "second line here"]
                    .map(|t| RawLine {
                        ts: None,
                        text: t.into(),
                    })
                    .into(),
            );
            v.session = Some(super::LogSession {
                target: crate::backend::logs::LogTarget {
                    context: String::new(),
                    namespace: String::new(),
                    pod: String::new(),
                    container: None,
                },
                containers: Vec::new(),
                previous: false,
                buffer,
                status: super::Status::Ended,
                active: None,
                backoff: super::MIN_BACKOFF,
                downloading: false,
                stream: gpui::Task::ready(()),
                guard: None,
                reconnect: gpui::Task::ready(()),
                download_task: gpui::Task::ready(()),
            });
            v.reset_view();
            cx.notify();
        });
        vcx.run_until_parked();
        let vp = view.read_with(&vcx, |v, _| v.viewport.get());
        let row_y = |row: f32| vp.top() + px(super::ROW_H) * (row + 0.5);
        let copied = |vcx: &mut gpui::VisualTestContext| {
            view.update(vcx, |v, cx| v.copy_selection(cx));
            vcx.read_from_clipboard()
                .and_then(|c| c.text())
                .unwrap_or_default()
        };
        let press = |vcx: &mut gpui::VisualTestContext, x, row, clicks| {
            let position = point(x, row_y(row));
            vcx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count: clicks,
                first_mouse: false,
            });
            vcx.simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count: clicks,
            });
        };

        // From the row's left edge into the middle of the next row.
        let left = vp.left() + px(2.);
        let mid = vp.left() + px(60.);
        vcx.simulate_mouse_down(point(left, row_y(0.)), MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(mid, row_y(1.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        vcx.simulate_mouse_up(point(mid, row_y(1.)), MouseButton::Left, Modifiers::none());
        let text = copied(&mut vcx);
        let (first, second) = text.split_once('\n').expect("two lines");
        assert_eq!(first, "alpha beta gamma");
        assert!(
            !second.is_empty() && "second line here".starts_with(second) && second.len() < 16,
            "partial second line: {second:?}"
        );

        // A click alone selects nothing.
        press(&mut vcx, mid, 0., 1);
        assert_eq!(view.read_with(&vcx, |v, _| v.selection_span()), None);

        // A double-click selects the word under it, a triple-click the row.
        press(&mut vcx, vp.left() + px(20.), 0., 2);
        assert_eq!(copied(&mut vcx), "alpha");
        press(&mut vcx, mid, 1., 3);
        assert_eq!(copied(&mut vcx), "second line here");
    }

    #[gpui::test]
    async fn dragging_a_selection_past_an_edge_scrolls(cx: &mut gpui::TestAppContext) {
        drag_past_edges(cx).await;
    }

    async fn drag_past_edges(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, MouseButton, point, px};
        let script = "i=0; while [ $i -lt 500 ]; do echo \"line $i\"; i=$((i+1)); done; sleep 3600";
        let Some((mut vcx, app, uid)) = shell_on_pod(cx, "logdrag", "logdrag-pod", script).await
        else {
            return;
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_logs(&uid, None, false, window, cx)
        });
        settle(&mut vcx, 3000).await;
        let (target, containers) = app.read_with(&vcx, |shell, cx| {
            let v = shell.logs[0].view.read(cx);
            let s = v.session.as_ref().expect("log open");
            (s.target.clone(), s.containers.clone())
        });
        // The same log alone in a window, so it shows plenty of rows.
        let (window, view) = cx.update(|cx| {
            gpui_kit::open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
                        None,
                        gpui::size(px(900.), px(600.)),
                        cx,
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| gpui::AppContext::new(cx, |cx| super::LogsView::new(window, cx)),
            )
            .expect("open log window")
        });
        let mut vcx = gpui::VisualTestContext::from_window(window, cx);
        view.update_in(&mut vcx, |v, window, cx| {
            v.open(target, containers, false, window, cx);
        });
        settle(&mut vcx, 4000).await;
        // Start from the top, so there is room to scroll down.
        view.update(&mut vcx, |v, cx| {
            assert!(v.len() >= 500, "{} lines", v.len());
            v.set_following(false);
            let base = &v.scroll.0.borrow().base_handle;
            base.set_offset(point(px(0.), px(0.)));
            cx.notify();
        });
        settle(&mut vcx, 300).await;
        let vp = view.read_with(&vcx, |v, _| v.viewport.get());
        let offset = |vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |v, _| v.scroll.0.borrow().base_handle.offset().y)
        };
        let head = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, _| v.selection);
        let x = vp.left() + px(40.);
        let mid = vp.top() + vp.size.height / 2.;

        // A drag inside the view does not scroll.
        vcx.simulate_mouse_down(point(x, mid), MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(x, vp.top() + px(2.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        settle(&mut vcx, 300).await;
        assert_eq!(
            offset(&mut vcx),
            px(0.),
            "scrolled inside the view; vp {vp:?}"
        );
        let (anchor, _) = head(&mut vcx).expect("selection");

        // Below the view: scrolls down and the selection follows.
        vcx.simulate_mouse_move(
            point(x, vp.bottom() + px(5.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        settle(&mut vcx, 600).await;
        let down = offset(&mut vcx);
        let (_, h) = head(&mut vcx).expect("selection");
        assert!(down < px(0.), "did not scroll down; vp {vp:?}");
        assert!(
            h.seq > anchor.seq + 5,
            "selection {anchor:?}..{h:?} did not follow"
        );

        // Above the view: scrolls back up.
        vcx.simulate_mouse_move(
            point(x, vp.top() - px(5.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        settle(&mut vcx, 300).await;
        assert!(offset(&mut vcx) > down, "did not scroll up");
        vcx.simulate_mouse_up(
            point(x, vp.top() - px(5.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        settle(&mut vcx, 300).await;
        let after = offset(&mut vcx);
        settle(&mut vcx, 300).await;
        assert_eq!(offset(&mut vcx), after, "kept scrolling after release");

        // Wrapped rows: the same from the top.
        view.update(&mut vcx, |v, cx| {
            v.toggle_wrap(cx);
            v.set_following(false);
            v.list.scroll_to(gpui::ListOffset::default());
        });
        settle(&mut vcx, 300).await;
        let vp = view.read_with(&vcx, |v, _| v.viewport.get());
        let top = |vcx: &mut gpui::VisualTestContext| {
            view.read_with(vcx, |v, _| v.list.logical_scroll_top().item_ix)
        };
        let mid = vp.top() + vp.size.height / 2.;
        vcx.simulate_mouse_down(point(x, mid), MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(x, vp.bottom() - px(2.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        settle(&mut vcx, 300).await;
        assert_eq!(top(&mut vcx), 0, "wrapped: scrolled inside the view");
        let (anchor, _) = head(&mut vcx).expect("selection");
        vcx.simulate_mouse_move(
            point(x, vp.bottom() + px(5.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        settle(&mut vcx, 600).await;
        let (_, h) = head(&mut vcx).expect("selection");
        assert!(top(&mut vcx) > 0, "wrapped: did not scroll down");
        assert!(
            h.seq > anchor.seq + 5,
            "wrapped: selection {anchor:?}..{h:?} did not follow"
        );
        vcx.simulate_mouse_move(
            point(x, vp.top() - px(5.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        let down = top(&mut vcx);
        settle(&mut vcx, 300).await;
        assert!(top(&mut vcx) < down, "wrapped: did not scroll up");
        vcx.simulate_mouse_up(
            point(x, vp.top() - px(5.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        settle(&mut vcx, 100).await;
    }

    async fn use_the_log_tab(cx: &mut gpui::TestAppContext) {
        let script = "for i in 1 2 3 4 5 6 7 8 9 10; do echo \"line $i\"; done; sleep 3600";
        let Some((mut vcx, app, uid)) = shell_on_pod(cx, "logs", "logs-pod", script).await else {
            return;
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_logs(&uid, None, false, window, cx)
        });
        settle(&mut vcx, 4000).await;
        let view = app.read_with(&vcx, |shell, _| shell.logs[0].view.clone());
        view.read_with(&vcx, |v, _| assert!(v.len() >= 10, "{} lines", v.len()));

        view.update_in(&mut vcx, |v, window, cx| {
            v.toggle_wrap(cx);
            v.toggle_wrap(cx);
            v.set_following(false);
            assert!(!v.following());
            v.set_following(true);
            v.step_match(true, window, cx);
            v.step_match(false, window, cx);
        });
        settle(&mut vcx, 300).await;
        // The previous instance of a container that never restarted: an error, shown in the tab.
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_logs(&uid, None, true, window, cx)
        });
        settle(&mut vcx, 2000).await;
        view.update(&mut vcx, |v, cx| v.clear(cx));
        view.read_with(&vcx, |v, _| assert_eq!(v.len(), 0));
        app.update_in(&mut vcx, |shell, _, cx| {
            let id = shell.logs[0].id;
            shell.close_log_tab(id, cx);
        });
    }
}
