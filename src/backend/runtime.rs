//! A tokio runtime living on its own OS thread, usable from any executor.

use std::future::Future;
use std::thread::JoinHandle;

use anyhow::{Context as _, Result, anyhow};
use futures::{FutureExt as _, Stream, StreamExt as _};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

/// Bound for stream bridges; a full channel suspends the producer (backpressure).
pub const STREAM_CAPACITY: usize = 1024;

const WORKER_THREADS: usize = 2;

/// Owns the thread running the tokio runtime. Shutting down (or dropping)
/// stops the runtime and joins the thread.
pub struct TokioThread {
    handle: Handle,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl TokioThread {
    /// # Errors
    /// If the runtime cannot be built or the thread cannot be spawned.
    pub fn spawn() -> Result<Self> {
        let (handle_tx, handle_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("orlens-tokio".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(WORKER_THREADS)
                    .thread_name("orlens-tokio-worker")
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = handle_tx.send(Err(e));
                        return;
                    }
                };
                let _ = handle_tx.send(Ok(rt.handle().clone()));
                // Resolves on an explicit shutdown or when the sender is dropped.
                let _ = rt.block_on(shutdown_rx);
                rt.shutdown_background();
            })
            .context("spawning tokio thread")?;
        let handle = handle_rx
            .recv()
            .context("tokio thread exited before starting")?
            .context("building tokio runtime")?;
        Ok(Self {
            handle,
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        })
    }

    /// Run `fut` on the runtime. The returned future is runtime-agnostic and
    /// resolves to `Err` if the task panics or the runtime shuts down first.
    pub fn request<T, F>(&self, fut: F) -> impl Future<Output = Result<T>> + use<T, F>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.handle.spawn(async move {
            let res = std::panic::AssertUnwindSafe(fut).catch_unwind().await;
            let _ = tx.send(res.map_err(|p| anyhow!("backend task panicked: {}", panic_msg(&*p))));
        });
        async move { rx.await.map_err(|_| anyhow!("backend runtime shut down"))? }
    }

    /// Run `fut` on the runtime and block the calling thread until it
    /// finishes or `timeout` passes; for work that must end before quitting.
    pub fn block_on<F>(&self, fut: F, timeout: std::time::Duration)
    where
        F: Future + Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        self.handle.spawn(async move {
            fut.await;
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(timeout);
    }

    /// Forward `stream` into a bounded channel. The producer task is aborted
    /// when the returned guard is dropped.
    pub fn stream<T, S>(&self, stream: S) -> (mpsc::Receiver<T>, StreamGuard)
    where
        S: Stream<Item = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = mpsc::channel(STREAM_CAPACITY);
        let task = self.handle.spawn(async move {
            let mut stream = std::pin::pin!(stream);
            while let Some(item) = stream.next().await {
                if tx.send(item).await.is_err() {
                    break;
                }
            }
        });
        (rx, StreamGuard(task.abort_handle()))
    }

    /// Stop the runtime and join its thread. Idempotent.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for TokioThread {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Aborts the stream's producer task on drop.
#[must_use = "dropping the guard stops the stream"]
pub struct StreamGuard(AbortHandle);

impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn panic_msg(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic")
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn request_returns_value_to_foreign_executor() {
        let rt = TokioThread::spawn().unwrap();
        let fut = rt.request(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            42
        });
        assert_eq!(block_on(fut).unwrap(), 42);
    }

    #[test]
    fn request_panic_becomes_error() {
        let rt = TokioThread::spawn().unwrap();
        let fut = rt.request(async {
            panic!("boom");
        });
        let err = block_on(fut).unwrap_err();
        assert!(err.to_string().contains("boom"), "{err}");
    }

    #[test]
    fn request_after_shutdown_errors() {
        let mut rt = TokioThread::spawn().unwrap();
        assert_eq!(block_on(rt.request(async { 1 })).unwrap(), 1);
        rt.shutdown();
        rt.shutdown(); // idempotent
        assert!(block_on(rt.request(async { 1 })).is_err());
    }

    #[test]
    fn stream_delivers_burst_in_order() {
        let rt = TokioThread::spawn().unwrap();
        let (mut rx, _guard) = rt.stream(futures::stream::iter(0..10_000));
        let got: Vec<i32> = block_on(async {
            let mut v = Vec::new();
            while let Some(x) = rx.recv().await {
                v.push(x);
            }
            v
        });
        assert_eq!(got, (0..10_000).collect::<Vec<_>>());
    }

    #[test]
    fn dropping_guard_stops_producer() {
        let rt = TokioThread::spawn().unwrap();
        let produced = Arc::new(AtomicUsize::new(0));
        let counter = produced.clone();
        let infinite = futures::stream::unfold((), move |()| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1)).await;
                Some(((), ()))
            }
        });
        let (mut rx, guard) = rt.stream(infinite);
        block_on(rx.recv()).unwrap();
        drop(guard);
        // Channel closes once the aborted task drops its sender.
        block_on(async { while rx.recv().await.is_some() {} });
        let after = produced.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(produced.load(Ordering::SeqCst), after);
    }
}
