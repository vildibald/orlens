//! The Workloads › Overview and Cluster pages, modelled on Freelens's.
//!
//! Each page is an entity owning its watches; dropping it (on a nav,
//! namespace or context switch) stops them. Pages ask the shell to open a
//! view or reveal an object through [`OverviewEvent`].

pub mod cluster;
mod widgets;

pub use widgets::fmt_bytes;
pub mod workloads;

use gpui_kit::*;

use crate::app::AppShell;
use crate::backend::overview::WarningTarget;
use crate::backend::store::{self, Row, RowStore, Uid};
use crate::backend::{Backend, StreamGuard, bridge};
use cluster::ClusterOverview;
use workloads::WorkloadsOverview;

/// Nav id of Workloads › Overview.
pub const WORKLOADS_NAV: &str = "Overview";
/// Nav id of the Cluster page.
pub const CLUSTER_NAV: &str = "Cluster";

/// What a page asks of the shell.
#[derive(Clone, Debug)]
pub enum OverviewEvent {
    /// Open the view with this nav id.
    Open(&'static str),
    /// Open the view of a warning's object and select the object.
    Reveal(WarningTarget),
    /// Open the Events view and select this event.
    RevealEvent(Uid),
}

/// The open overview page.
pub enum OverviewPage {
    Workloads(Entity<WorkloadsOverview>),
    Cluster(Entity<ClusterOverview>),
}

impl OverviewPage {
    /// Whether `nav_id` is an overview page.
    pub fn is_page(nav_id: &str) -> bool {
        nav_id == WORKLOADS_NAV || nav_id == CLUSTER_NAV
    }

    /// Start the page behind `nav_id` for `context` (and `namespace`, for
    /// the workloads), with the shell subscribed to its requests.
    pub fn start(
        nav_id: &str,
        context: &str,
        namespace: Option<&str>,
        window: &Window,
        cx: &mut Context<AppShell>,
    ) -> Option<(Self, Subscription)> {
        let on_event = |shell: &mut AppShell,
                        ev: &OverviewEvent,
                        window: &mut Window,
                        cx: &mut Context<AppShell>| {
            shell.on_overview_event(ev, window, cx);
        };
        match nav_id {
            WORKLOADS_NAV => {
                let page = cx.new(|cx| WorkloadsOverview::new(context, namespace, cx));
                let sub =
                    cx.subscribe_in(&page, window, move |s, _, ev, w, cx| on_event(s, ev, w, cx));
                Some((Self::Workloads(page), sub))
            }
            CLUSTER_NAV => {
                let page = cx.new(|cx| ClusterOverview::new(context, cx));
                let sub =
                    cx.subscribe_in(&page, window, move |s, _, ev, w, cx| on_event(s, ev, w, cx));
                Some((Self::Cluster(page), sub))
            }
            _ => None,
        }
    }

    pub fn element(&self) -> AnyElement {
        match self {
            Self::Workloads(p) => p.clone().into_any_element(),
            Self::Cluster(p) => p.clone().into_any_element(),
        }
    }
}

/// A running watch of a page; dropping it stops the watch.
pub struct Watch {
    _task: Task<()>,
    _guard: StreamGuard,
}

/// Watch `R`s of `context` in `namespace` (all when `None`), matching
/// field selector `fields`, into the store `store` picks; `after` runs
/// after each batch.
pub fn watch<E: 'static, R: Row>(
    cx: &Context<E>,
    context: &str,
    namespace: Option<String>,
    fields: Option<&'static str>,
    store: fn(&mut E) -> &mut RowStore<R>,
    after: fn(&mut E, &mut Context<E>),
) -> Watch {
    let ctx = context.to_owned();
    let sel = fields.map_or_else(store::Selectors::default, store::Selectors::fields);
    let (rx, guard) = Backend::global(cx)
        .stream(move |pool| store::watch_rows_with::<R>(pool, ctx, namespace, sel));
    let task = bridge::spawn_batched(cx, rx, move |this: &mut E, batch, cx| {
        store(this).apply(batch);
        after(this, cx);
    });
    Watch {
        _task: task,
        _guard: guard,
    }
}
