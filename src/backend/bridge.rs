//! UI-side helpers: deliver backend results into gpui entities.

use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use gpui_kit::{Context, Task, Window};
use tokio::sync::mpsc;

/// Minimum spacing between batched UI updates (~one frame at 60 Hz).
pub const FRAME: Duration = Duration::from_millis(16);
/// Upper bound on items applied in a single update.
pub const MAX_BATCH: usize = 4096;

/// Await `fut` off the UI thread's critical path and hand its result to
/// `on_done` on the entity, followed by a notify. Dropping the task cancels it.
pub fn spawn_request<E, T, Fut>(
    cx: &Context<E>,
    fut: Fut,
    on_done: impl FnOnce(&mut E, Result<T>, &mut Context<E>) + 'static,
) -> Task<()>
where
    E: 'static,
    T: 'static,
    Fut: Future<Output = Result<T>> + 'static,
{
    cx.spawn(async move |this, cx| {
        let res = fut.await;
        let _ = this.update(cx, |e, cx| {
            on_done(e, res, cx);
            cx.notify();
        });
    })
}

/// Like [`spawn_request`], for results that need the window (e.g. setting
/// an editor's text).
pub fn spawn_request_in<E, T, Fut>(
    cx: &Context<E>,
    window: &Window,
    fut: Fut,
    on_done: impl FnOnce(&mut E, Result<T>, &mut Window, &mut Context<E>) + 'static,
) -> Task<()>
where
    E: 'static,
    T: 'static,
    Fut: Future<Output = Result<T>> + 'static,
{
    cx.spawn_in(window, async move |this, cx| {
        let res = fut.await;
        let _ = this.update_in(cx, |e, window, cx| {
            on_done(e, res, window, cx);
            cx.notify();
        });
    })
}

/// Consume `rx`, coalescing everything that arrives within a frame into one
/// `apply` call (and one notify). Ends when the channel closes or the entity
/// is released.
pub fn spawn_batched<E, T>(
    cx: &Context<E>,
    mut rx: mpsc::Receiver<T>,
    apply: impl Fn(&mut E, Vec<T>, &mut Context<E>) + 'static,
) -> Task<()>
where
    E: 'static,
    T: 'static,
{
    cx.spawn(async move |this, cx| {
        let mut buf = Vec::new();
        while let Some(first) = rx.recv().await {
            buf.push(first);
            drain_ready(&mut rx, &mut buf, MAX_BATCH);
            let batch = std::mem::take(&mut buf);
            let alive = this
                .update(cx, |e, cx| {
                    apply(e, batch, cx);
                    cx.notify();
                })
                .is_ok();
            if !alive {
                break;
            }
            cx.background_executor().timer(FRAME).await;
        }
    })
}

/// Like [`spawn_batched`], for updates that need the window (e.g. updating
/// a `SelectState`'s items).
pub fn spawn_batched_in<E, T>(
    cx: &Context<E>,
    window: &Window,
    mut rx: mpsc::Receiver<T>,
    apply: impl Fn(&mut E, Vec<T>, &mut Window, &mut Context<E>) + 'static,
) -> Task<()>
where
    E: 'static,
    T: 'static,
{
    cx.spawn_in(window, async move |this, cx| {
        let mut buf = Vec::new();
        while let Some(first) = rx.recv().await {
            buf.push(first);
            drain_ready(&mut rx, &mut buf, MAX_BATCH);
            let batch = std::mem::take(&mut buf);
            let alive = this
                .update_in(cx, |e, window, cx| {
                    apply(e, batch, window, cx);
                    cx.notify();
                })
                .is_ok();
            if !alive {
                break;
            }
            cx.background_executor().timer(FRAME).await;
        }
    })
}

/// Move already-queued items from `rx` into `buf` without waiting, until the
/// channel is empty/closed or `buf` holds `cap` items. Returns the number moved.
pub fn drain_ready<T>(rx: &mut mpsc::Receiver<T>, buf: &mut Vec<T>, cap: usize) -> usize {
    let start = buf.len();
    while buf.len() < cap {
        match rx.try_recv() {
            Ok(item) => buf.push(item),
            Err(_) => break,
        }
    }
    buf.len() - start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drains_everything_queued() {
        let (tx, mut rx) = mpsc::channel(16);
        for i in 0..5 {
            tx.try_send(i).unwrap();
        }
        let mut buf = vec![];
        assert_eq!(drain_ready(&mut rx, &mut buf, 100), 5);
        assert_eq!(buf, vec![0, 1, 2, 3, 4]);
        assert_eq!(drain_ready(&mut rx, &mut buf, 100), 0);
    }

    #[test]
    fn respects_cap_including_existing_items() {
        let (tx, mut rx) = mpsc::channel(16);
        for i in 0..10 {
            tx.try_send(i).unwrap();
        }
        let mut buf = vec![-1];
        assert_eq!(drain_ready(&mut rx, &mut buf, 4), 3);
        assert_eq!(buf, vec![-1, 0, 1, 2]);
        buf.clear();
        assert_eq!(drain_ready(&mut rx, &mut buf, 100), 7);
    }

    #[test]
    fn returns_on_closed_channel() {
        let (tx, mut rx) = mpsc::channel(4);
        tx.try_send(1).unwrap();
        drop(tx);
        let mut buf = vec![];
        assert_eq!(drain_ready(&mut rx, &mut buf, 100), 1);
        assert_eq!(drain_ready(&mut rx, &mut buf, 100), 0);
    }
}
