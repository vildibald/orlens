//! Live resource tables: a gpui-component `DataTable` over a [`RowStore`] fed
//! by a watcher, plus per-kind columns (in [`kinds`]).
//!
//! Each [`ResourceView`] variant owns a table entity, which owns its watch
//! (task + stream guard); dropping it, e.g. on a view, namespace or context
//! switch, stops the watch on the backend. The last few are kept alive in
//! [`warm::WarmViews`].
//!
//! [`RowStore`]: crate::backend::store::RowStore

pub mod delegate;
mod kinds;
pub mod metrics;
pub mod model;
pub mod warm;

use std::cmp::Ordering;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui_kit::component::table::{Column, TableState};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use k8s_openapi::api::core::v1::Event;
use k8s_openapi::serde::Serialize;
use k8s_openapi::serde::de::DeserializeOwned;
use k8s_openapi::serde_json;
use kube::api::{ApiResource, DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, Client, Resource};

use super::theme::Tokens;
use crate::backend::apply::{ApplyError, ApplyOpts, FIELD_MANAGER};
use crate::backend::discovery::ApiResourceInfo;
use crate::backend::filters::ObjectFilter;
use crate::backend::metrics::{MetricsTarget, Usage, poll_metrics};
use crate::backend::store::details::{self, EventInfo, ObjectDetails};
use crate::backend::store::rows::{self, PrinterColumn, qualified};
use crate::backend::store::watch::dynamic_api;
use crate::backend::store::{
    ConfigMapRow, CrdRow, CronJobRow, DaemonSetRow, DeploymentRow, DynamicRow, EndpointSliceRow,
    EventRow, HpaRow, IngressRow, JobRow, NamespaceRow, NetworkPolicyRow, NodeRow, PodRow, PvRow,
    PvcRow, ReplicaSetRow, ResourceQuotaRow, Row, RowKey, SecretRow, ServiceRow, StatefulSetRow,
    StorageClassRow, Uid, demo,
};
use crate::backend::{Backend, actions, store};
pub use delegate::ResourceTable;
use metrics::{Capacity, MetricsStatus, UsageSpec};
use model::contains_ci;

/// Key/value data of a fetched config map or secret.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Data {
    /// Secret values: shown masked until the user reveals them.
    pub secret: bool,
    pub entries: Vec<(String, String)>,
}

/// What the details drawer fetches on demand from the full object.
#[derive(Debug)]
pub struct Extra {
    pub details: ObjectDetails,
    pub data: Option<Data>,
    /// Events about the object, newest first, or why they could not be listed.
    pub events: Result<Vec<EventInfo>, String>,
    /// The whole object, for the YAML tab.
    pub object: serde_json::Value,
}

/// How a cell's text is drawn.
pub enum CellStyle {
    Plain,
    Muted,
    Color(Hsla),
    /// A status: dot plus text, colored by [`status_color`].
    Status,
}

/// A row kind the main table can display. Its columns come from the table's
/// [`ViewSpec`].
pub trait TableRow: RowKey {
    /// Plain text of a cell, for display, copying and screen readers.
    fn cell_text(&self, col: usize, now: i64) -> String;
    /// How column `col` is drawn.
    fn style(&self, _col: usize, _t: &Tokens) -> CellStyle {
        CellStyle::Plain
    }
    /// The cell for column `col` of the view's columns.
    fn cell(&self, col: usize, now: i64, t: &Tokens) -> AnyElement {
        let s = self.cell_text(col, now);
        match self.style(col, t) {
            CellStyle::Plain => text(s),
            CellStyle::Muted => colored(s, t.text_muted),
            CellStyle::Color(c) => colored(s, c),
            CellStyle::Status => status_cell(s, t),
        }
    }
    /// Order of `self` and `other` by column `col`, ascending.
    fn compare(&self, other: &Self, col: usize) -> Ordering;
    /// The order without a sorted column, and the tiebreak with one.
    fn default_order(&self, other: &Self) -> Ordering {
        (self.namespace(), self.name()).cmp(&(other.namespace(), other.name()))
    }
    /// Key/value pairs for the details panel: the kind, then every column
    /// but the first.
    fn details(&self, spec: &ViewSpec, now: i64) -> Vec<(SharedString, SharedString)> {
        std::iter::once(("Kind".into(), spec.kind.clone().into()))
            .chain(
                spec.columns
                    .iter()
                    .enumerate()
                    .skip(1)
                    .map(|(i, c)| (c.name.clone(), self.cell_text(i, now).into())),
            )
            .collect()
    }
    /// Whether the row passes the text filter `q` (ASCII case-insensitive).
    fn matches(&self, q: &str) -> bool {
        contains_ci(self.name(), q) || contains_ci(self.namespace(), q)
    }
    /// Maximum that usage is shown against: a node's allocatable,
    /// a pod's limits.
    fn allocatable(&self, _caps: &Capacity) -> Option<Usage> {
        None
    }
}

/// A kind with its own row type: fixed columns, read through its
/// k8s-openapi type.
pub trait TypedRow: Row + TableRow {
    /// Usage columns among [`Self::columns`], filled from metrics-server.
    const USAGE: Option<UsageSpec> = None;
    fn columns() -> Vec<Column>;
    /// Data to show in the details drawer, from the fetched object.
    fn data(_obj: &Self::Object) -> Option<Data> {
        None
    }
}

/// Requests a table makes about its objects, by (namespace, name).
pub trait ObjectOps: Send + Sync {
    /// Delete `targets` in `context`; resolves to the failures.
    fn delete(
        &self,
        backend: &Backend,
        context: String,
        targets: Vec<(String, String)>,
    ) -> BoxFuture<'static, Result<Vec<String>>>;
    /// Fetch the full object, for the details drawer.
    fn fetch(
        &self,
        backend: &Backend,
        context: String,
        namespace: String,
        name: String,
    ) -> BoxFuture<'static, Result<Extra>>;
    /// Merge-patch the object with `body`; resolves to the result.
    fn patch(
        &self,
        backend: &Backend,
        context: String,
        namespace: String,
        name: String,
        body: serde_json::Value,
        opts: ApplyOpts,
    ) -> BoxFuture<'static, Result<serde_json::Value, ApplyError>>;
}

/// What a table shows and how it reaches its objects, fixed when it starts.
pub struct ViewSpec {
    /// Kind, singular and plural (`Pod`, `pods`).
    pub kind: String,
    pub plural: String,
    pub columns: Vec<Column>,
    /// Usage columns, for kinds with metrics.
    pub usage: Option<UsageSpec>,
    ops: Arc<dyn ObjectOps>,
}

impl ViewSpec {
    fn typed<R: TypedRow>() -> Self {
        Self {
            kind: R::Object::kind(&()).into_owned(),
            plural: R::Object::plural(&()).into_owned(),
            columns: R::columns(),
            usage: R::USAGE,
            ops: Arc::new(TypedOps::<R>(PhantomData)),
        }
    }

    fn dynamic(info: &ApiResourceInfo, cols: &[PrinterColumn]) -> Self {
        Self {
            kind: info.kind.clone(),
            plural: info.plural.clone(),
            columns: kinds::dynamic_columns(cols, info.namespaced),
            usage: None,
            ops: Arc::new(DynamicOps {
                ar: info.api_resource(),
                namespaced: info.namespaced,
            }),
        }
    }
}

struct TypedOps<R>(PhantomData<fn() -> R>);

impl<R: TypedRow> ObjectOps for TypedOps<R> {
    fn delete(
        &self,
        backend: &Backend,
        context: String,
        targets: Vec<(String, String)>,
    ) -> BoxFuture<'static, Result<Vec<String>>> {
        delete_with(backend, context, targets, |c, ns| {
            rows::api::<R::Object>(c, Some(ns))
        })
    }

    fn fetch(
        &self,
        backend: &Backend,
        context: String,
        namespace: String,
        name: String,
    ) -> BoxFuture<'static, Result<Extra>> {
        fetch_with(
            backend,
            context,
            namespace,
            name,
            |c, ns| rows::api::<R::Object>(c, Some(ns)),
            R::data,
        )
    }

    fn patch(
        &self,
        backend: &Backend,
        context: String,
        namespace: String,
        name: String,
        body: serde_json::Value,
        opts: ApplyOpts,
    ) -> BoxFuture<'static, Result<serde_json::Value, ApplyError>> {
        let target = (context, namespace, name);
        patch_with(backend, target, body, opts, |c, ns| {
            rows::api::<R::Object>(c, Some(ns))
        })
    }
}

/// Any resource, through `DynamicObject`.
struct DynamicOps {
    ar: ApiResource,
    namespaced: bool,
}

impl ObjectOps for DynamicOps {
    fn delete(
        &self,
        backend: &Backend,
        context: String,
        targets: Vec<(String, String)>,
    ) -> BoxFuture<'static, Result<Vec<String>>> {
        let (ar, namespaced) = (self.ar.clone(), self.namespaced);
        delete_with(backend, context, targets, move |c, ns| {
            dynamic_api(c, &ar, namespaced, Some(ns))
        })
    }

    fn fetch(
        &self,
        backend: &Backend,
        context: String,
        namespace: String,
        name: String,
    ) -> BoxFuture<'static, Result<Extra>> {
        let (ar, namespaced) = (self.ar.clone(), self.namespaced);
        fetch_with(
            backend,
            context,
            namespace,
            name,
            move |c, ns| dynamic_api(c, &ar, namespaced, Some(ns)),
            |_| None,
        )
    }

    fn patch(
        &self,
        backend: &Backend,
        context: String,
        namespace: String,
        name: String,
        body: serde_json::Value,
        opts: ApplyOpts,
    ) -> BoxFuture<'static, Result<serde_json::Value, ApplyError>> {
        let (ar, namespaced) = (self.ar.clone(), self.namespaced);
        let target = (context, namespace, name);
        patch_with(backend, target, body, opts, move |c, ns| {
            dynamic_api(c, &ar, namespaced, Some(ns))
        })
    }
}

/// Selected objects, captured when the user asks for an action and acted
/// on once they confirm.
#[derive(Clone)]
pub struct TargetRequest {
    /// Kind, singular and plural (`Pod`, `pods`).
    pub kind: String,
    pub plural: String,
    /// (namespace, name), in display order; namespace is empty for
    /// cluster-scoped kinds.
    pub targets: Vec<(String, String)>,
    ops: Arc<dyn ObjectOps>,
}

impl TargetRequest {
    fn new(spec: &ViewSpec, targets: Vec<(String, String)>) -> Self {
        Self {
            kind: spec.kind.clone(),
            plural: spec.plural.clone(),
            targets,
            ops: spec.ops.clone(),
        }
    }

    /// `1 pod`, `3 pods`.
    pub fn count_label(&self) -> String {
        match self.targets.len() {
            1 => format!("1 {}", self.kind.to_lowercase()),
            n => format!("{n} {}", self.plural),
        }
    }

    /// Delete every target in `context`. Resolves to one message per
    /// object that failed; objects already gone count as deleted.
    pub fn delete(&self, context: String, cx: &App) -> BoxFuture<'static, Result<Vec<String>>> {
        self.ops
            .delete(Backend::global(cx), context, self.targets.clone())
    }

    /// Run `op(client, namespace, name)` on every target in `context`.
    /// Resolves to one message per object that failed; objects already
    /// gone count as done.
    pub fn for_each<F, Fut>(
        &self,
        context: String,
        cx: &App,
        op: F,
    ) -> BoxFuture<'static, Result<Vec<String>>>
    where
        F: Fn(Client, String, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = kube::Result<()>> + Send + 'static,
    {
        let targets = self.targets.clone();
        Backend::global(cx)
            .request(async move |pool| {
                let client = pool.client(Some(&context)).await?;
                Ok(actions::for_each_target(client, targets, op).await)
            })
            .boxed()
    }
}

/// Delete `targets` through the `Api` that `api(client, namespace)` builds
/// (background propagation, like kubectl).
fn delete_with<K>(
    backend: &Backend,
    context: String,
    targets: Vec<(String, String)>,
    api: impl Fn(Client, &str) -> Api<K> + Send + Sync + 'static,
) -> BoxFuture<'static, Result<Vec<String>>>
where
    K: Resource + Clone + DeserializeOwned + fmt::Debug + Send + Sync + 'static,
{
    backend
        .request(async move |pool| {
            let client = pool.client(Some(&context)).await?;
            let failures = actions::for_each_target(client, targets, |c, ns, name| {
                let api = api(c, &ns);
                async move {
                    api.delete(&name, &DeleteParams::background())
                        .await
                        .map(drop)
                }
            })
            .await;
            Ok(failures)
        })
        .boxed()
}

/// One object open in the YAML editor, and how to reach it.
#[derive(Clone)]
pub struct ApplyTarget {
    /// Kind, singular (`Deployment`).
    pub kind: String,
    /// Empty for cluster-scoped kinds.
    pub namespace: String,
    pub name: String,
    ops: Arc<dyn ObjectOps>,
}

impl ApplyTarget {
    /// `Deployment default/web`.
    pub fn label(&self) -> String {
        format!("{} {}", self.kind, qualified(&self.namespace, &self.name))
    }

    /// Merge-patch the object with `body` in `context`.
    pub fn patch(
        &self,
        context: String,
        body: serde_json::Value,
        opts: ApplyOpts,
        cx: &App,
    ) -> BoxFuture<'static, Result<serde_json::Value, ApplyError>> {
        self.ops.patch(
            Backend::global(cx),
            context,
            self.namespace.clone(),
            self.name.clone(),
            body,
            opts,
        )
    }

    /// Fetch the object again, e.g. to restart an edit from the live state.
    pub fn fetch(&self, context: String, cx: &App) -> BoxFuture<'static, Result<Extra>> {
        self.ops.fetch(
            Backend::global(cx),
            context,
            self.namespace.clone(),
            self.name.clone(),
        )
    }
}

/// JSON merge-patch `body` into `(context, namespace, name)` through the
/// `Api` that `api(client, namespace)` builds, as [`FIELD_MANAGER`], with
/// strict field validation.
fn patch_with<K>(
    backend: &Backend,
    (context, namespace, name): (String, String, String),
    body: serde_json::Value,
    opts: ApplyOpts,
    api: impl FnOnce(Client, &str) -> Api<K> + Send + 'static,
) -> BoxFuture<'static, Result<serde_json::Value, ApplyError>>
where
    K: Resource + Clone + DeserializeOwned + Serialize + fmt::Debug + Send + Sync + 'static,
{
    let fut = backend.request(async move |pool| {
        let client = pool.client(Some(&context)).await?;
        let mut pp = PatchParams {
            field_manager: Some(FIELD_MANAGER.to_owned()),
            ..PatchParams::default()
        }
        .validation_strict();
        if opts.dry_run {
            pp = pp.dry_run();
        }
        let obj = api(client, &namespace)
            .patch(&name, &pp, &Patch::Merge(body))
            .await?;
        Ok(serde_json::to_value(&obj)?)
    });
    async move { fut.await.map_err(ApplyError::from) }.boxed()
}

/// Fetch one object through the `Api` that `api(client, namespace)` builds,
/// plus the events about it: its details, YAML, and `data(obj)`.
fn fetch_with<K>(
    backend: &Backend,
    context: String,
    namespace: String,
    name: String,
    api: impl FnOnce(Client, &str) -> Api<K> + Send + 'static,
    data: impl FnOnce(&K) -> Option<Data> + Send + 'static,
) -> BoxFuture<'static, Result<Extra>>
where
    K: Resource + Clone + DeserializeOwned + Serialize + fmt::Debug + Send + Sync + 'static,
{
    backend
        .request(async move |pool| {
            let client = pool.client(Some(&context)).await?;
            let obj = api(client.clone(), &namespace).get(&name).await?;
            let uid = obj.meta().uid.clone().unwrap_or_default();
            let events = list_events(client, &namespace, &uid);
            let object = serde_json::to_value(&obj)?;
            let data = data(&obj);
            drop(obj);
            let details = ObjectDetails::from_value(&object);
            Ok(Extra {
                details,
                data,
                events: events.await,
                object,
            })
        })
        .boxed()
}

/// Events whose involved object is `uid`, in `namespace` (all namespaces
/// for cluster-scoped objects).
async fn list_events(
    client: Client,
    namespace: &str,
    uid: &str,
) -> std::result::Result<Vec<EventInfo>, String> {
    if uid.is_empty() {
        return Ok(Vec::new());
    }
    let api: Api<Event> = if namespace.is_empty() {
        Api::all(client)
    } else {
        Api::namespaced(client, namespace)
    };
    let lp = ListParams::default().fields(&format!("involvedObject.uid={uid}"));
    api.list(&lp)
        .await
        .map(|l| details::events(&l.items))
        .map_err(|e| format!("Cannot list events: {e}"))
}

/// `rows` narrowed by the parts of `filter` the server can't apply, if any.
fn filtered<R: RowKey>(
    rows: impl futures::Stream<Item = store::table::RowEvent<R>> + Send,
    filter: Option<Arc<ObjectFilter>>,
) -> impl futures::Stream<Item = store::table::RowEvent<R>> + Send {
    use futures::StreamExt as _;
    match filter.filter(|f| f.filters_rows()) {
        Some(f) => store::filter_rows(rows, move |ns, name| f.keeps(ns, name)).left_stream(),
        None => rows.right_stream(),
    }
}

/// The server-side selectors of `filter`.
fn selectors(filter: Option<&Arc<ObjectFilter>>) -> store::Selectors {
    filter.map_or_default(|f| f.selectors.clone())
}

fn start_table<R: TypedRow>(
    context: &str,
    namespace: Option<&str>,
    filter: Option<&Arc<ObjectFilter>>,
    window: &mut Window,
    cx: &mut App,
) -> ResourceTable<R> {
    let (ctx, ns) = (context.to_owned(), namespace.map(str::to_owned));
    let metrics = R::USAGE.map(|u| {
        let (ctx, ns) = (ctx.clone(), ns.clone());
        Backend::global(cx).stream(move |pool| poll_metrics(pool, ctx, u.target, ns))
    });
    let caps = R::USAGE
        .filter(|u| u.target == MetricsTarget::Pods)
        .map(|_| {
            let (limits_ctx, limits_ns) = (ctx.clone(), ns.clone());
            let nodes_ctx = ctx.clone();
            let backend = Backend::global(cx);
            delegate::CapacityStreams {
                limits: backend.stream(move |pool| {
                    store::watch_rows::<store::PodLimitsRow>(pool, limits_ctx, limits_ns)
                }),
                nodes: backend
                    .stream(move |pool| store::watch_rows::<NodeRow>(pool, nodes_ctx, None)),
            }
        });
    let (sel, filter) = (selectors(filter), filter.cloned());
    let (rx, guard) = Backend::global(cx)
        .stream(move |pool| filtered(store::watch_rows_with::<R>(pool, ctx, ns, sel), filter));
    delegate::create(
        rx,
        guard,
        delegate::UsageStreams { metrics, caps },
        ViewSpec::typed::<R>(),
        context,
        window,
        cx,
    )
}

/// Declares [`ResourceView`] (one variant per supported kind), the
/// `each_table!` macro over its variants, and the nav-id dispatch. `$d` is a
/// literal `$`, so the generated macro can have its own metavariables.
macro_rules! resource_views {
    ($d:tt $($variant:ident($row:ty) => $nav:literal),* $(,)?) => {
        /// The table currently shown, if its kind is supported.
        #[derive(Default)]
        pub enum ResourceView {
            #[default]
            None,
            $($variant(ResourceTable<$row>),)*
            /// Any discovered resource, through `DynamicObject`.
            Dynamic(ResourceTable<DynamicRow>),
        }

        /// Evaluate `$body` with `$t` bound to the table entity of any variant.
        macro_rules! each_table {
            ($d view:expr, $d t:ident => $d body:expr, $d none:expr) => {
                match $d view {
                    ResourceView::None => $d none,
                    $(ResourceView::$variant($d t) => $d body,)*
                    ResourceView::Dynamic($d t) => $d body,
                }
            };
        }
        pub(crate) use each_table;

        /// Start a watch of the kind behind `nav_id`, if supported.
        fn start_view(
            nav_id: &str,
            context: &str,
            namespace: Option<&str>,
            filter: Option<&Arc<ObjectFilter>>,
            window: &mut Window,
            cx: &mut App,
        ) -> ResourceView {
            match nav_id {
                $($nav => ResourceView::$variant(start_table::<$row>(context, namespace, filter, window, cx)),)*
                _ => ResourceView::None,
            }
        }

        /// Whether the kind behind `nav_id` is namespaced; unknown ids count
        /// as namespaced.
        pub fn nav_namespaced(nav_id: &str) -> bool {
            match nav_id {
                $($nav => rows::namespaced::<<$row as Row>::Object>(),)*
                crate::ui::overview::CLUSTER_NAV => false,
                _ => true,
            }
        }

        /// The nav id of the built-in view of resource (`group`, `plural`).
        pub fn builtin_nav(group: &str, plural: &str) -> Option<&'static str> {
            [$(($nav, <<$row as Row>::Object as Resource>::group(&()), <<$row as Row>::Object as Resource>::plural(&())),)*]
                .into_iter()
                .find(|(_, g, p)| g == group && p == plural)
                .map(|(nav, _, _)| nav)
        }

        /// Nav ids with a table.
        #[cfg(test)]
        const NAV_IDS: &[&str] = &[$($nav),*];
    };
}

resource_views! {$
    Pods(PodRow) => "Pods",
    Deployments(DeploymentRow) => "Deployments",
    DaemonSets(DaemonSetRow) => "DaemonSets",
    StatefulSets(StatefulSetRow) => "StatefulSets",
    ReplicaSets(ReplicaSetRow) => "ReplicaSets",
    Jobs(JobRow) => "Jobs",
    CronJobs(CronJobRow) => "CronJobs",
    ConfigMaps(ConfigMapRow) => "ConfigMaps",
    Secrets(SecretRow) => "Secrets",
    ResourceQuotas(ResourceQuotaRow) => "Resource Quotas",
    Hpas(HpaRow) => "HPA",
    Services(ServiceRow) => "Services",
    EndpointSlices(EndpointSliceRow) => "Endpoint Slices",
    Ingresses(IngressRow) => "Ingresses",
    NetworkPolicies(NetworkPolicyRow) => "Network Policies",
    Pvcs(PvcRow) => "Persistent Volume Claims",
    Pvs(PvRow) => "Persistent Volumes",
    StorageClasses(StorageClassRow) => "Storage Classes",
    Crds(CrdRow) => "Definitions",
    Nodes(NodeRow) => "Nodes",
    Namespaces(NamespaceRow) => "Namespaces",
    Events(EventRow) => "Events",
}

impl ResourceView {
    /// Start watching the kind behind nav item `nav_id`, through `filter`
    /// if given. `namespace` is ignored for cluster-scoped kinds.
    pub fn start(
        nav_id: &str,
        context: &str,
        namespace: Option<&str>,
        filter: Option<&Arc<ObjectFilter>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        if let ("Pods", Some(n)) = (nav_id, demo::demo_pods()) {
            let ns = namespace.map(str::to_owned);
            let metrics_ns = ns.clone();
            // Demo pods have no labels: only the namespaces and name apply.
            let filter = filter.cloned();
            let (rx, guard) =
                Backend::global(cx).stream(move |_| filtered(demo::demo_rows(n, ns), filter));
            let metrics =
                Some(Backend::global(cx).stream(move |_| demo::demo_metrics(n, metrics_ns)));
            let spec = ViewSpec::typed::<PodRow>();
            return Self::Pods(delegate::create(
                rx,
                guard,
                delegate::UsageStreams {
                    metrics,
                    caps: None,
                },
                spec,
                context,
                window,
                cx,
            ));
        }
        start_view(nav_id, context, namespace, filter, window, cx)
    }

    /// Start watching discovered resource `info`, showing name, namespace,
    /// age and `cols`. `namespace` is ignored for cluster-scoped resources.
    pub fn start_dynamic(
        info: &ApiResourceInfo,
        cols: Vec<PrinterColumn>,
        context: &str,
        namespace: Option<&str>,
        filter: Option<&Arc<ObjectFilter>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let spec = ViewSpec::dynamic(info, &cols);
        let (ctx, ns) = (context.to_owned(), namespace.map(str::to_owned));
        let (ar, namespaced, cols) = (info.api_resource(), info.namespaced, cols.into());
        let (sel, filter) = (selectors(filter), filter.cloned());
        let (rx, guard) = Backend::global(cx).stream(move |pool| {
            filtered(
                store::watch_dynamic(pool, ctx, ns, ar, namespaced, cols, sel),
                filter,
            )
        });
        Self::Dynamic(delegate::create(
            rx,
            guard,
            delegate::UsageStreams::default(),
            spec,
            context,
            window,
            cx,
        ))
    }

    pub fn set_query(&self, query: &str, cx: &mut App) {
        each_table!(self, t => t.update(cx, |t, cx| {
            t.delegate_mut().model.set_query(query);
            delegate::sync(t, cx);
        }), ());
    }

    /// The focused row, shown in the details drawer.
    pub fn cursor(&self, cx: &App) -> Option<Uid> {
        each_table!(self, t => t.read(cx).delegate().model.cursor().cloned(), None)
    }

    /// The shown kind (e.g. `Pod`).
    pub fn kind(&self, cx: &App) -> Option<String> {
        each_table!(self, t => Some(t.read(cx).delegate().spec.kind.clone()), None)
    }

    /// Up to `limit` rows of the table, filtered out or not, as
    /// (uid, namespace, name).
    pub fn palette_rows(&self, limit: usize, cx: &App) -> Vec<(Uid, String, String)> {
        each_table!(self, t => t
            .read(cx)
            .delegate()
            .model
            .store
            .rows()
            .values()
            .take(limit)
            .map(|r| (r.uid().clone(), r.namespace().to_owned(), r.name().to_owned()))
            .collect(), Vec::new())
    }

    /// The uid of the row named `name` in `namespace`, filtered out or not.
    pub fn find_uid(&self, namespace: &str, name: &str, cx: &App) -> Option<Uid> {
        each_table!(self, t => t
            .read(cx)
            .delegate()
            .model
            .store
            .rows()
            .values()
            .find(|r| r.namespace() == namespace && r.name() == name)
            .map(|r| r.uid().clone()), None)
    }

    /// Whether the table's initial list has arrived.
    pub fn synced(&self, cx: &App) -> bool {
        each_table!(self, t => t.read(cx).delegate().model.store.synced(), false)
    }

    /// Make `uid` the only selected row and the cursor, scrolled into view.
    /// False if it is gone or filtered out.
    pub fn select_uid(&self, uid: &Uid, cx: &mut App) -> bool {
        each_table!(self, t => t.update(cx, |t, cx| {
            let Some(ix) = t.delegate().model.index_of(uid) else {
                return false;
            };
            delegate::update_selection(t, cx, |m| m.select_only(ix));
            t.scroll_to_row(ix, cx);
            true
        }), false)
    }

    /// (visible rows, selected rows), once the initial list has arrived.
    pub fn counts(&self, cx: &App) -> Option<(usize, usize)> {
        each_table!(self, t => {
            let m = &t.read(cx).delegate().model;
            m.store.synced().then(|| (m.len(), m.selected_count()))
        }, None)
    }

    pub fn clear_selection(&self, cx: &mut App) {
        each_table!(self, t => t.update(cx, TableState::clear_selection), ());
    }

    pub fn select_all(&self, cx: &mut App) {
        each_table!(self, t => t.update(cx, |t, cx| {
            delegate::update_selection(t, cx, model::TableModel::select_all);
        }), ());
    }

    /// Selected rows as `name` or `namespace/name`, one per line.
    pub fn copy_selection(&self, qualify: bool, cx: &App) -> Option<String> {
        each_table!(self, t => {
            let lines: Vec<String> = t
                .read(cx)
                .delegate()
                .model
                .selected_rows()
                .map(|r| if qualify {
                    qualified(r.namespace(), r.name())
                } else {
                    r.name().to_owned()
                })
                .collect();
            (!lines.is_empty()).then(|| lines.join("\n"))
        }, None)
    }

    /// The selected objects, ready to act on after confirmation.
    pub fn selected_targets(&self, cx: &App) -> Option<TargetRequest> {
        fn go<R: TableRow>(t: &ResourceTable<R>, cx: &App) -> Option<TargetRequest> {
            let d = t.read(cx).delegate();
            let targets: Vec<(String, String)> = d
                .model
                .selected_rows()
                .map(|r| (r.namespace().to_owned(), r.name().to_owned()))
                .collect();
            (!targets.is_empty()).then(|| TargetRequest::new(&d.spec, targets))
        }
        each_table!(self, t => go(t, cx), None)
    }

    /// The desired replicas of the cursor row, for deployments and
    /// stateful sets.
    pub fn selected_replicas(&self, cx: &App) -> Option<u32> {
        match self {
            Self::Deployments(t) => {
                let m = &t.read(cx).delegate().model;
                m.store.get(m.cursor()?).map(|r| r.desired)
            }
            Self::StatefulSets(t) => {
                let m = &t.read(cx).delegate().model;
                m.store.get(m.cursor()?).map(|r| r.desired)
            }
            _ => None,
        }
    }

    /// Fetch the full object behind `uid` (on demand) and return its labels
    /// and, for config maps and secrets, its data.
    pub fn fetch_extra(
        &self,
        uid: &Uid,
        context: &str,
        cx: &App,
    ) -> Option<impl Future<Output = Result<Extra>> + use<>> {
        fn go<R: TableRow>(
            t: &ResourceTable<R>,
            uid: &Uid,
            context: &str,
            cx: &App,
        ) -> Option<BoxFuture<'static, Result<Extra>>> {
            let d = t.read(cx).delegate();
            let r = d.model.store.get(uid)?;
            Some(d.spec.ops.fetch(
                Backend::global(cx),
                context.to_owned(),
                r.namespace().to_owned(),
                r.name().to_owned(),
            ))
        }
        each_table!(self, t => go(t, uid, context, cx), None)
    }

    /// The object behind `uid`, to edit as YAML.
    pub fn apply_target(&self, uid: &Uid, cx: &App) -> Option<ApplyTarget> {
        each_table!(self, t => {
            let d = t.read(cx).delegate();
            let r = d.model.store.get(uid)?;
            Some(ApplyTarget {
                kind: d.spec.kind.clone(),
                namespace: r.namespace().to_owned(),
                name: r.name().to_owned(),
                ops: d.spec.ops.clone(),
            })
        }, None)
    }

    /// The internal IP of node `uid`, in the Nodes view.
    pub fn node_ip(&self, uid: &Uid, cx: &App) -> Option<String> {
        let Self::Nodes(t) = self else {
            return None;
        };
        let row = t.read(cx).delegate().model.store.get(uid)?;
        row.internal_ip.as_deref().map(str::to_owned)
    }

    /// Usage of the row behind `uid`, for kinds with metrics.
    pub fn usage(&self, uid: &Uid, cx: &App) -> Option<UsageView> {
        each_table!(self, t => {
            let m = &t.read(cx).delegate().model;
            let metrics = m.metrics.as_ref()?;
            let r = m.store.get(uid)?;
            Some(UsageView {
                status: metrics.status.clone(),
                error: metrics.error.clone(),
                samples: metrics.series(uid),
                allocatable: r.allocatable(&m.caps),
            })
        }, None)
    }

    /// (namespace, name) of the row behind `uid`, if it still exists.
    pub fn ident(&self, uid: &Uid, cx: &App) -> Option<(String, String)> {
        each_table!(self, t => {
            let r = t.read(cx).delegate().model.store.get(uid)?;
            Some((r.namespace().to_owned(), r.name().to_owned()))
        }, None)
    }

    /// Namespace of the row behind `uid`; empty for cluster-scoped kinds.
    pub fn namespace(&self, uid: &Uid, cx: &App) -> Option<String> {
        each_table!(self, t => {
            let r = t.read(cx).delegate().model.store.get(uid)?;
            Some(r.namespace().to_owned())
        }, None)
    }

    pub fn details(
        &self,
        uid: &Uid,
        cx: &App,
    ) -> Option<(SharedString, Vec<(SharedString, SharedString)>)> {
        each_table!(self, t => {
            let d = t.read(cx).delegate();
            let r = d.model.store.get(uid)?;
            Some((r.name().to_owned().into(), r.details(&d.spec, now())))
        }, None)
    }
}

/// What the details drawer shows of a row's usage.
pub struct UsageView {
    pub status: MetricsStatus,
    /// Last failed poll, if the latest one failed.
    pub error: Option<String>,
    /// Kept samples (Unix seconds, usage), oldest first.
    pub samples: Vec<(i64, Usage)>,
    pub allocatable: Option<Usage>,
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// kubectl-style duration: `45s`, `12m`, `3h`, `21d`.
pub fn duration(s: i64) -> String {
    let s = s.max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86_400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

/// kubectl-style age of a timestamp; `-` if unknown (0).
pub fn age(now: i64, created: i64) -> String {
    if created == 0 {
        return "-".into();
    }
    duration(now - created)
}

pub fn status_color(t: &Tokens, status: &str) -> Hsla {
    match status {
        "Running" | "Ready" | "Bound" | "Active" | "Available" => t.success,
        "Succeeded" | "Completed" | "Complete" | "Released" | "Suspended" | "Normal" => {
            t.text_muted
        }
        "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" | "Unknown"
        | "Warning" => t.warning,
        s if s.starts_with("Ready,") => t.warning,
        // An init container still running, as `Init:0/2`; `Init:Error` and the like are failures.
        s if s
            .strip_prefix("Init:")
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit())) =>
        {
            t.warning
        }
        _ => t.danger,
    }
}

fn text(s: impl Into<SharedString>) -> AnyElement {
    div().truncate().child(s.into()).into_any_element()
}

fn colored(s: impl Into<SharedString>, color: Hsla) -> AnyElement {
    div()
        .truncate()
        .text_color(color)
        .child(s.into())
        .into_any_element()
}

/// A colored dot and the status text.
fn status_cell(s: String, t: &Tokens) -> AnyElement {
    let color = status_color(t, &s);
    h_flex()
        .gap_2()
        .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(color))
        .child(div().truncate().text_color(color).child(s))
        .into_any_element()
}

fn col(key: impl Into<SharedString>, width: f32) -> Column {
    let key = key.into();
    Column::new(key.clone(), key)
        .width(px(width))
        .min_width(px(40.))
        .sortable()
}

/// The Name column every kind starts with, pinned to the left.
fn name_col() -> Column {
    col("Name", 320.).min_width(px(120.)).fixed_left()
}

/// The Namespace column of namespaced kinds.
fn ns_col() -> Column {
    col("Namespace", 140.)
}

/// The Age column.
fn age_col() -> Column {
    col("Age", 60.)
}

/// Ascending age is youngest first, i.e. newest creation time first.
fn by_age(a: i64, b: i64) -> Ordering {
    b.cmp(&a)
}

/// `-` for a missing value.
fn or_dash(s: Option<&str>) -> String {
    s.filter(|s| !s.is_empty()).unwrap_or("-").to_owned()
}

#[cfg(test)]
mod tests {
    use super::{NAV_IDS, age, duration, nav_namespaced, qualified};

    #[test]
    fn ages() {
        assert_eq!(age(100, 0), "-");
        assert_eq!(age(100, 55), "45s");
        assert_eq!(age(10_000, 10_000 - 720), "12m");
        assert_eq!(age(100_000, 100_000 - 3 * 3600), "3h");
        assert_eq!(age(10_000_000, 10_000_000 - 21 * 86_400), "21d");
        assert_eq!(duration(-5), "0s");
    }

    #[test]
    fn every_nav_id_is_in_the_sidebar() {
        let nav = crate::ui::sidebar::nav_ids();
        for id in NAV_IDS {
            assert!(nav.contains(id), "{id} missing from the sidebar");
        }
    }

    #[test]
    fn cluster_scoped_nav_ids() {
        for id in [
            "Nodes",
            "Namespaces",
            "Persistent Volumes",
            "Storage Classes",
            "Cluster",
        ] {
            assert!(!nav_namespaced(id), "{id}");
        }
        for id in [
            "Pods",
            "Secrets",
            "Events",
            "Persistent Volume Claims",
            "Overview",
        ] {
            assert!(nav_namespaced(id), "{id}");
        }
    }

    #[test]
    fn qualified_name_omits_empty_namespace() {
        assert_eq!(qualified("", "node-1"), "node-1");
        assert_eq!(qualified("default", "web"), "default/web");
    }
}
