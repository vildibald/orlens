//! List and watch any resource as server-side Tables (`meta.k8s.io/v1`), the
//! rendering kubectl prints: the API server computes the columns, so
//! built-in resources without a view of their own get kubectl's columns.
//!
//! kube's watcher only decodes objects, so this runs its own list + watch
//! loop: paginated list, watch from its resource version, re-watch when the
//! server closes the stream, re-list on `410 Gone`, back off on errors.

use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::{SinkExt as _, Stream, StreamExt as _, TryStreamExt as _, future, stream};
use k8s_openapi::serde_json::Value;
use kube::api::{ApiResource, DynamicObject, ListParams, WatchEvent};
use kube::core::Request;
use kube::{Client, Resource};

use super::intern::Interner;
use super::rows::{DynamicRow, PrinterColumn, table_columns, table_row_ids};
use super::table::RowEvent;
use super::watch::Selectors;
use crate::backend::ClientPool;
use crate::backend::clients::is_auth_error;
use crate::backend::timing;

/// Ask for a Table; servers that can't render one send the plain list.
const TABLE_ACCEPT: &str = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json";
/// Page size of the initial list, as for the object watcher.
const PAGE_SIZE: u32 = 500;
/// Server-side watch timeout; the watch is resumed after it.
const WATCH_TIMEOUT_SECS: u32 = 290;
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Rows buffered towards the UI before the loop waits.
const CHANNEL: usize = 64;

/// The URL path of `ar`'s collection in `ns`; `None` (or a cluster-scoped
/// resource) means all.
fn url(ar: &ApiResource, namespaced: bool, ns: Option<&str>) -> String {
    DynamicObject::url_path(ar, ns.filter(|ns| namespaced && !ns.is_empty()))
}

/// `req` with the Table `Accept` header.
fn as_table(
    req: Result<http::Request<Vec<u8>>, kube::core::request::Error>,
) -> kube::Result<http::Request<Vec<u8>>> {
    let mut req = req.map_err(kube::Error::BuildRequest)?;
    req.headers_mut().insert(
        http::header::ACCEPT,
        http::HeaderValue::from_static(TABLE_ACCEPT),
    );
    Ok(req)
}

/// The Table columns of `ar` in `ns`, read from a one-row list. Empty if the
/// server doesn't render Tables for it, or has nothing beyond name and age.
///
/// # Errors
/// If the list request fails.
pub async fn fetch_columns(
    client: &Client,
    ar: &ApiResource,
    namespaced: bool,
    ns: Option<&str>,
) -> kube::Result<Vec<PrinterColumn>> {
    let req =
        as_table(Request::new(url(ar, namespaced, ns)).list(&ListParams::default().limit(1)))?;
    let table: Value = client.request(req).await?;
    Ok(table_columns(&table).unwrap_or_default())
}

/// Turns the rows of a Table into rows of type `R`.
pub trait TableConv<R>: Send {
    /// Called with each Table before its rows. Watch events leave out the
    /// column definitions, so keep the last ones seen.
    fn table(&mut self, _table: &Value) {}

    /// The row for one Table row, `None` if it has no uid.
    fn row(&mut self, row: &Value, strings: &mut Interner) -> Option<R>;
}

impl<R, C: TableConv<R> + ?Sized> TableConv<R> for Box<C> {
    fn table(&mut self, table: &Value) {
        (**self).table(table);
    }

    fn row(&mut self, row: &Value, strings: &mut Interner) -> Option<R> {
        (**self).row(row, strings)
    }
}

/// The printer columns of a dynamic resource.
struct Dynamic(Arc<[PrinterColumn]>);

impl TableConv<DynamicRow> for Dynamic {
    fn row(&mut self, row: &Value, strings: &mut Interner) -> Option<DynamicRow> {
        DynamicRow::from_table_row(row, &self.0, strings)
    }
}

/// Watch `ar` in `context` as Tables, keeping `cols` (from
/// [`fetch_columns`]) of each row. Must be polled on the tokio runtime.
/// Retries with backoff forever; drop the stream to stop.
pub fn watch_table(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
    ar: ApiResource,
    namespaced: bool,
    cols: Arc<[PrinterColumn]>,
    sel: Selectors,
) -> impl Stream<Item = RowEvent<DynamicRow>> + Send {
    watch_conv(pool, context, namespace, ar, namespaced, sel, move || {
        Dynamic(cols.clone())
    })
}

/// Like [`watch_table`], converting rows with the converter `make` builds
/// for each client.
pub fn watch_conv<R, C>(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
    ar: ApiResource,
    namespaced: bool,
    sel: Selectors,
    make: impl Fn() -> C + Clone + Send + 'static,
) -> impl Stream<Item = RowEvent<R>> + Send
where
    R: Send + 'static,
    C: TableConv<R> + 'static,
{
    crate::backend::stats::counted_watch(pool.resilient(
        context,
        move |client| {
            let url = url(&ar, namespaced, namespace.as_deref());
            with_client(client, url, sel.clone(), make())
        },
        RowEvent::Error,
    ))
}

/// The list + watch loop on `client`; ends when `client` is no longer
/// accepted.
fn with_client<R: Send + 'static, C: TableConv<R> + 'static>(
    client: Client,
    url: String,
    sel: Selectors,
    conv: C,
) -> impl Stream<Item = RowEvent<R>> + Send {
    let (tx, rx) = mpsc::channel(CHANNEL);
    let driver = async move {
        let (mut tx, mut conv) = (tx, conv);
        run(&client, &url, &sel, &mut conv, &mut tx).await;
    };
    // The driver runs as part of the stream, so dropping it stops the loop.
    stream::select(
        rx,
        stream::once(driver).filter_map(|()| future::ready(None)),
    )
}

/// Why a watch stopped.
enum End {
    /// The resource version expired: list again.
    Relist,
    /// The stream's receiver is gone.
    Closed,
    Failed(String),
    /// The credentials were rejected or could not be refreshed.
    Unauthorized(String),
}

/// `e` as a failed watch.
fn failed(e: &kube::Error) -> End {
    if is_auth_error(e) {
        End::Unauthorized(e.to_string())
    } else {
        End::Failed(e.to_string())
    }
}

type Tx<R> = mpsc::Sender<RowEvent<R>>;

/// List then watch, forever, until the receiver is dropped or the
/// credentials stop working.
async fn run<R, C: TableConv<R>>(
    client: &Client,
    url: &str,
    sel: &Selectors,
    conv: &mut C,
    tx: &mut Tx<R>,
) {
    let mut strings = Interner::default();
    let mut backoff = MIN_BACKOFF;
    // Only the first list goes out page by page; a re-list replaces the rows at once.
    let mut initial = true;
    loop {
        let started = std::time::Instant::now();
        let end = match list(client, url, sel, conv, &mut strings, tx, initial).await {
            Ok((rows, rv, paged)) => {
                timing::log(format_args!("{url}: table list done"), started);
                let ev = if paged {
                    RowEvent::Page {
                        rows,
                        first: false,
                        last: true,
                    }
                } else {
                    RowEvent::Reset(rows)
                };
                if tx.send(ev).await.is_err() {
                    return;
                }
                initial = false;
                backoff = MIN_BACKOFF;
                watch(client, url, sel, conv, rv, &mut strings, tx).await
            }
            Err(end) => end,
        };
        match end {
            End::Relist => {}
            End::Closed => return,
            End::Unauthorized(e) => {
                let _ = tx.send(RowEvent::Error(e)).await;
                return;
            }
            End::Failed(e) => {
                if tx.send(RowEvent::Error(e)).await.is_err() {
                    return;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// The rows not yet sent, paginated, the list's resource version, and whether
/// earlier pages went out as [`RowEvent::Page`]s (when `page_out`), so the
/// table can paint before the list is complete.
async fn list<R, C: TableConv<R>>(
    client: &Client,
    url: &str,
    sel: &Selectors,
    conv: &mut C,
    strings: &mut Interner,
    tx: &mut Tx<R>,
    page_out: bool,
) -> Result<(Vec<R>, String, bool), End> {
    let started = std::time::Instant::now();
    let mut rows = Vec::new();
    let mut token: Option<String> = None;
    let mut paged = false;
    loop {
        let mut lp = sel.list_params().limit(PAGE_SIZE);
        if let Some(t) = &token {
            lp = lp.continue_token(t);
        }
        let req = as_table(Request::new(url).list(&lp)).map_err(|e| failed(&e))?;
        let table: Value = client.request(req).await.map_err(|e| failed(&e))?;
        if token.is_none() {
            timing::log(format_args!("{url}: first table page"), started);
        }
        conv.table(&table);
        rows.extend(
            table_rows(&table)
                .iter()
                .filter_map(|r| conv.row(r, strings)),
        );
        let meta = table.get("metadata");
        let field = |k: &str| {
            meta.and_then(|m| m.get(k))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        token = field("continue");
        if token.is_none() {
            return Ok((rows, field("resourceVersion").unwrap_or_default(), paged));
        }
        if page_out {
            let ev = RowEvent::Page {
                rows: std::mem::take(&mut rows),
                first: !paged,
                last: false,
            };
            if tx.send(ev).await.is_err() {
                return Err(End::Closed);
            }
            paged = true;
        }
    }
}

/// Watch from `rv`, sending row changes, until the version expires, the
/// receiver goes away or the watch fails. Resumes after server timeouts.
async fn watch<R, C: TableConv<R>>(
    client: &Client,
    url: &str,
    sel: &Selectors,
    conv: &mut C,
    mut rv: String,
    strings: &mut Interner,
    tx: &mut Tx<R>,
) -> End {
    loop {
        let mut wp = sel.watch_params().timeout(WATCH_TIMEOUT_SECS);
        // A bookmark's object would be rendered as a Table too; the resource
        // version of every row event is enough to resume.
        wp.bookmarks = false;
        let req = match as_table(Request::new(url).watch(&wp, &rv)) {
            Ok(r) => r,
            Err(e) => return End::Failed(e.to_string()),
        };
        let events = match client.request_events::<Value>(req).await {
            Ok(ev) => ev,
            Err(kube::Error::Api(s)) if s.code == 410 => return End::Relist,
            Err(e) => return failed(&e),
        };
        let mut events = std::pin::pin!(events);
        loop {
            let ev = match events.try_next().await {
                Ok(Some(ev)) => ev,
                // The server closed the watch (timeout): resume from `rv`.
                Ok(None) => break,
                Err(e) => return failed(&e),
            };
            let out: Vec<RowEvent<R>> = match &ev {
                WatchEvent::Added(t) | WatchEvent::Modified(t) => {
                    conv.table(t);
                    table_rows(t)
                        .iter()
                        .filter_map(|r| conv.row(r, strings))
                        .map(RowEvent::Upsert)
                        .collect()
                }
                WatchEvent::Deleted(t) => table_rows(t)
                    .iter()
                    .filter_map(|r| table_row_ids(r).0)
                    .map(RowEvent::Remove)
                    .collect(),
                WatchEvent::Bookmark(b) => {
                    rv.clone_from(&b.metadata.resource_version);
                    Vec::new()
                }
                WatchEvent::Error(s) if s.code == 410 => return End::Relist,
                WatchEvent::Error(s) if s.code == 401 => {
                    return End::Unauthorized(s.message.clone());
                }
                WatchEvent::Error(s) => return End::Failed(s.message.clone()),
            };
            if let WatchEvent::Added(t) | WatchEvent::Modified(t) | WatchEvent::Deleted(t) = &ev
                && let Some(v) = table_rows(t).iter().rev().find_map(|r| table_row_ids(r).1)
            {
                v.clone_into(&mut rv);
            }
            for e in out {
                if tx.send(e).await.is_err() {
                    return End::Closed;
                }
            }
        }
    }
}

/// The `rows` of a Table, empty if there are none.
fn table_rows(table: &Value) -> &[Value] {
    table
        .get("rows")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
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
    use super::*;
    use kube::api::GroupVersionKind;

    #[test]
    fn urls_follow_scope() {
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("coordination.k8s.io", "v1", "Lease"),
            "leases",
        );
        assert_eq!(
            url(&ar, true, Some("kube-system")),
            "/apis/coordination.k8s.io/v1/namespaces/kube-system/leases"
        );
        assert_eq!(url(&ar, true, None), "/apis/coordination.k8s.io/v1/leases");
        assert_eq!(
            url(&ar, false, Some("x")),
            "/apis/coordination.k8s.io/v1/leases"
        );
    }

    #[test]
    fn table_requests_ask_for_a_table() {
        let req = as_table(Request::new("/api/v1/pods").list(&ListParams::default())).unwrap();
        assert_eq!(req.headers()[http::header::ACCEPT], TABLE_ACCEPT);
    }

    use crate::backend::testutil;
    use k8s_openapi::api::core::v1::ConfigMap;
    use kube::api::{Api, DeleteParams, PostParams};
    use tokio::time::timeout;

    const WAIT: Duration = Duration::from_secs(30);

    #[test]
    fn table_rows_of_a_plain_list_is_empty() {
        let v = k8s_openapi::serde_json::json!({"items": []});
        assert!(matches!(table_rows(&v), []));
    }

    #[tokio::test]
    async fn lists_then_follows_changes_on_a_real_cluster() {
        let Some(client) = testutil::client().await else {
            return;
        };
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("", "v1", "ConfigMap"),
            "configmaps",
        );
        let cols = fetch_columns(&client, &ar, true, Some("default"))
            .await
            .unwrap();
        assert!(cols.iter().any(|c| c.name == "Data"));
        let all = fetch_columns(&client, &ar, true, None).await.unwrap();
        assert_eq!(cols.len(), all.len());

        let path = url(&ar, true, Some("default"));
        let mut events = Box::pin(with_client(
            client.clone(),
            path,
            Selectors::default(),
            Dynamic(cols.into()),
        ));
        match timeout(WAIT, events.next()).await.unwrap().unwrap() {
            RowEvent::Reset(_) => {}
            _ => panic!("first event is the initial list"),
        }

        let api = Api::<ConfigMap>::namespaced(client, "default");
        let cm: ConfigMap = k8s_openapi::serde_json::from_value(k8s_openapi::serde_json::json!({
            "metadata": {"name": "orlens-table-watch"}, "data": {"a": "b"}
        }))
        .unwrap();
        api.create(&PostParams::default(), &cm).await.unwrap();
        loop {
            match timeout(WAIT, events.next()).await.unwrap().unwrap() {
                RowEvent::Upsert(row) if &*row.name == "orlens-table-watch" => break,
                RowEvent::Error(e) => panic!("watch error: {e}"),
                _ => {}
            }
        }
        api.delete("orlens-table-watch", &DeleteParams::default())
            .await
            .unwrap();
        loop {
            match timeout(WAIT, events.next()).await.unwrap().unwrap() {
                RowEvent::Remove(_) => break,
                RowEvent::Error(e) => panic!("watch error: {e}"),
                _ => {}
            }
        }
    }
}
