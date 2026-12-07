//! Scrolling a view while a drag-selection is held at or past its top or
//! bottom edge, so the selection can grow past what is on screen.

use std::time::Duration;

use gpui_kit::*;

/// How often a held drag scrolls.
const TICK: Duration = Duration::from_millis(50);
/// The most rows one tick scrolls.
const MAX_ROWS: i32 = 10;
/// How far past the edge (in rows) each extra row per tick takes.
const ROWS_PER_STEP: f32 = 3.;

/// Rows to scroll per tick for a pointer at `y` over a view in `bounds`:
/// negative above the view, positive below it, 0 while over it. One row per
/// tick just past the edge, more the further past.
pub fn edge_speed(bounds: Bounds<Pixels>, y: Pixels, row_h: Pixels) -> i32 {
    if row_h <= px(0.) || bounds.size.height <= row_h {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation)]
    let rows = |past: Pixels| (1 + (past / (row_h * ROWS_PER_STEP)) as i32).min(MAX_ROWS);
    if y < bounds.top() {
        -rows(bounds.top() - y)
    } else if y >= bounds.bottom() {
        rows(y - bounds.bottom())
    } else {
        0
    }
}

/// The pointer of a drag-selection and the task scrolling for it.
#[derive(Default)]
pub struct DragScroll {
    pos: Option<Point<Pixels>>,
    held: bool,
    running: bool,
    task: Option<Task<()>>,
}

impl DragScroll {
    /// A drag started: [`Self::is_held`] until [`Self::stop`].
    pub const fn begin(&mut self) {
        self.held = true;
    }

    pub const fn is_held(&self) -> bool {
        self.held
    }

    /// The last pointer position of the drag.
    pub const fn pos(&self) -> Option<Point<Pixels>> {
        self.pos
    }

    pub const fn update(&mut self, pos: Point<Pixels>) {
        self.pos = Some(pos);
    }

    /// Call `tick` every [`TICK`] until it returns false or [`Self::stop`].
    /// `field` finds this `DragScroll` in the view.
    pub fn ensure_running<V: 'static>(
        &mut self,
        cx: &Context<V>,
        field: fn(&mut V) -> &mut Self,
        tick: fn(&mut V, &mut Context<V>) -> bool,
    ) {
        if self.running {
            return;
        }
        self.running = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let more = this
                    .update(cx, |v, cx| {
                        let more = field(v).running && tick(v, cx);
                        if !more {
                            field(v).running = false;
                        }
                        more
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        }));
    }

    /// End the drag.
    pub fn stop(&mut self) {
        self.held = false;
        self.running = false;
        self.task = None;
        self.pos = None;
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's `test` macro would shadow the built-in one.
    use super::{MAX_ROWS, edge_speed};
    use gpui_kit::{Bounds, Pixels, point, px, size};

    fn view() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(100.)), size(px(400.), px(200.)))
    }

    #[test]
    fn inside_is_still() {
        assert_eq!(edge_speed(view(), px(150.), px(20.)), 0);
        // Right at the edges, still over the view.
        assert_eq!(edge_speed(view(), px(100.), px(20.)), 0);
        assert_eq!(edge_speed(view(), px(299.), px(20.)), 0);
    }

    #[test]
    fn just_past_the_edge_is_slow() {
        assert_eq!(edge_speed(view(), px(99.), px(20.)), -1);
        assert_eq!(edge_speed(view(), px(300.), px(20.)), 1);
        assert_eq!(edge_speed(view(), px(45.), px(20.)), -1);
    }

    #[test]
    fn further_past_is_faster() {
        assert_eq!(edge_speed(view(), px(30.), px(20.)), -2);
        assert_eq!(edge_speed(view(), px(430.), px(20.)), 3);
    }

    #[test]
    fn speed_is_capped() {
        assert_eq!(edge_speed(view(), px(-5000.), px(20.)), -MAX_ROWS);
        assert_eq!(edge_speed(view(), px(5000.), px(20.)), MAX_ROWS);
    }

    #[test]
    fn tiny_view_never_scrolls() {
        let b = Bounds::new(point(px(0.), px(0.)), size(px(10.), px(10.)));
        assert_eq!(edge_speed(b, px(-50.), px(20.)), 0);
    }
}
