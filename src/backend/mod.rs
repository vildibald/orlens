//! Async k8s layer: a tokio runtime on a background thread, a per-context
//! `kube::Client` pool, and helpers that bridge results back into gpui.

pub mod actions;
pub mod apply;
pub mod bridge;
pub mod clients;
pub mod context_tabs;
pub mod custom_namespaces;
pub mod discovery;
pub mod exec;
pub mod filters;
pub mod freelens;
pub mod gateway;
pub mod kubeconfig;
pub mod kubeconfig_edit;
pub mod kubeconfig_store;
pub mod local_shell;
pub mod login;
pub mod logs;
pub mod metrics;
pub mod namespaces;
pub mod node_command;
pub mod overview;
pub mod path_pattern;
pub mod portforward;
pub mod prometheus;
pub mod runtime;
pub mod sections;
pub mod stats;
pub mod store;
pub mod template;
#[cfg(test)]
pub mod testutil;
pub mod timing;
pub mod trust;
pub mod tty_command;
pub mod volumes;

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use futures::future::BoxFuture;
use gpui_kit::{App, Global};

pub use clients::ClientPool;
use futures::Stream;
pub use runtime::{StreamGuard, TokioThread};
use tokio::sync::mpsc;

/// Longest the app waits on quit for [`Backend::on_quit`] cleanups.
const QUIT_CLEANUP: Duration = Duration::from_secs(3);

/// Work to finish before the app quits (e.g. deleting a node-shell pod).
type Cleanup = Box<dyn FnOnce(ClientPool) -> BoxFuture<'static, ()> + Send>;

/// App-wide handle to the async backend, stored as a gpui global.
pub struct Backend {
    rt: TokioThread,
    pool: ClientPool,
    cleanups: RefCell<HashMap<u64, Cleanup>>,
    next_cleanup: std::cell::Cell<u64>,
}

impl Global for Backend {}

impl Backend {
    /// Start the tokio thread and register the backend as a global.
    ///
    /// # Panics
    /// If the tokio runtime cannot be created (e.g. the OS refuses to spawn threads).
    pub fn init(cx: &mut App) {
        Self::init_with(
            kubeconfig_store::Store::default_location()
                .map_or_else(ClientPool::default, ClientPool::with_store),
            cx,
        );
    }

    /// [`Self::init`] with `pool` (tests serve their own cluster).
    ///
    /// # Panics
    /// If the tokio runtime cannot be created.
    pub fn init_with(pool: ClientPool, cx: &mut App) {
        let rt = TokioThread::spawn().expect("failed to start tokio runtime");
        cx.set_global(Self {
            rt,
            pool,
            cleanups: RefCell::default(),
            next_cleanup: std::cell::Cell::new(0),
        });
        cx.on_app_quit(|cx| {
            let this = cx.global_mut::<Self>();
            let pending: Vec<_> = this.cleanups.get_mut().drain().map(|(_, f)| f).collect();
            if !pending.is_empty() {
                let pool = this.pool.clone();
                let all = futures::future::join_all(pending.into_iter().map(|f| f(pool.clone())));
                this.rt.block_on(all, QUIT_CLEANUP);
            }
            this.rt.shutdown();
            async {}
        })
        .detach();
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    /// Run `f(pool)` on the tokio runtime; the returned future can be awaited
    /// from the gpui executor.
    pub fn request<T, F, Fut>(&self, f: F) -> impl Future<Output = Result<T>> + use<T, F, Fut>
    where
        F: FnOnce(ClientPool) -> Fut,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        let fut = f(self.pool.clone());
        let pending = self.rt.request(fut);
        async move { pending.await? }
    }

    /// Run `f(pool)` when the app quits, unless [`Self::take_quit`] takes
    /// it back first. Returns its key.
    pub fn on_quit<F, Fut>(&self, f: F) -> u64
    where
        F: FnOnce(ClientPool) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let key = self.next_cleanup.get() + 1;
        self.next_cleanup.set(key);
        let f: Cleanup = Box::new(move |pool| Box::pin(f(pool)));
        self.cleanups.borrow_mut().insert(key, f);
        key
    }

    /// Unregister quit cleanup `key` and run it now, in the background.
    pub fn run_quit_cleanup(&self, key: u64) {
        let Some(f) = self.cleanups.borrow_mut().remove(&key) else {
            return;
        };
        drop(self.rt.request(f(self.pool.clone())));
    }

    /// Run the stream built by `f(pool)` on the tokio runtime, forwarding its
    /// items into a bounded channel; feed the receiver to
    /// [`bridge::spawn_batched`]. Dropping the guard stops the stream.
    pub fn stream<T, S, F>(&self, f: F) -> (mpsc::Receiver<T>, StreamGuard)
    where
        F: FnOnce(ClientPool) -> S,
        S: Stream<Item = T> + Send + 'static,
        T: Send + 'static,
    {
        self.rt.stream(f(self.pool.clone()))
    }
}
