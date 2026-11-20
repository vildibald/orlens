//! Turn a kube watcher into a stream of [`RowEvent`]s.

use std::fmt;
use std::sync::Arc;

use futures::{Stream, StreamExt as _, future};
use k8s_openapi::serde::de::DeserializeOwned;
use kube::api::{ApiResource, DynamicObject};
use kube::runtime::{WatchStreamExt as _, watcher};
use kube::{Api, Client, Resource};

use super::intern::Interner;
use super::rows::{DynamicRow, PrinterColumn, Row, Uid};
use super::table::RowEvent;
use crate::backend::ClientPool;
use crate::backend::clients::until_auth_failure;

/// Page size for the initial list; keeps peak memory of a re-list bounded.
const PAGE_SIZE: u32 = 500;

/// Watch `R::Object`s in `context` (all namespaces when `namespace` is `None`;
/// ignored for cluster-scoped kinds),
/// converting each object to a row as it arrives. Must be polled on the tokio
/// runtime. Retries with backoff forever; drop the stream to stop.
pub fn watch_rows<R: Row>(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
) -> impl Stream<Item = RowEvent<R>> + Send {
    watch_rows_with(pool, context, namespace, None)
}

/// Like [`watch_rows`], listing only objects that match field selector
/// `fields` (e.g. `type=Warning`).
pub fn watch_rows_with<R: Row>(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
    fields: Option<&'static str>,
) -> impl Stream<Item = RowEvent<R>> + Send {
    watch_with(
        pool,
        context,
        move |client| super::rows::api(client, namespace.as_deref()),
        fields,
        R::from_object,
    )
}

/// Like [`watch_rows`], for any resource `ar`, projected onto `cols`: as
/// server-side Tables when `cols` are Table cells, else as `DynamicObject`s.
pub fn watch_dynamic(
    pool: ClientPool,
    context: String,
    namespace: Option<String>,
    ar: ApiResource,
    namespaced: bool,
    cols: Arc<[PrinterColumn]>,
) -> impl Stream<Item = RowEvent<DynamicRow>> + Send {
    if cols.iter().any(PrinterColumn::is_table_cell) {
        return super::table_watch::watch_table(pool, context, namespace, ar, namespaced, cols)
            .left_stream();
    }
    watch_with(
        pool,
        context,
        move |client| dynamic_api(client, &ar, namespaced, namespace.as_deref()),
        None,
        move |o, strings| DynamicRow::from_dynamic(&o, &cols, strings),
    )
    .right_stream()
}

/// An `Api` for `ar` in `ns`; `None` (or a cluster-scoped resource) means all.
pub fn dynamic_api(
    client: Client,
    ar: &ApiResource,
    namespaced: bool,
    ns: Option<&str>,
) -> Api<DynamicObject> {
    match ns.filter(|ns| namespaced && !ns.is_empty()) {
        Some(ns) => Api::namespaced_with(client, ns, ar),
        None => Api::all_with(client, ar),
    }
}

/// Watch the `Api` that `api` builds once the client is ready, converting
/// objects with `convert`.
fn watch_with<K, R>(
    pool: ClientPool,
    context: String,
    api: impl Fn(Client) -> Api<K> + Send + 'static,
    fields: Option<&'static str>,
    convert: impl FnMut(K, &mut Interner) -> Option<R> + Clone + Send + 'static,
) -> impl Stream<Item = RowEvent<R>> + Send
where
    K: Resource + Clone + DeserializeOwned + fmt::Debug + Send + 'static,
    R: Send + 'static,
{
    crate::backend::stats::counted_watch(pool.resilient(
        context,
        move |client| {
            let mut cfg = watcher::Config::default().page_size(PAGE_SIZE);
            if let Some(fields) = fields {
                cfg = cfg.fields(fields);
            }
            let events = until_auth_failure(watcher(api(client), cfg).default_backoff());
            rows(events, convert.clone())
        },
        RowEvent::Error,
    ))
}

/// Convert raw watcher events, buffering the initial list into one `Reset`.
fn rows<K: Resource, R>(
    events: impl Stream<Item = Result<watcher::Event<K>, watcher::Error>> + Send,
    mut convert: impl FnMut(K, &mut Interner) -> Option<R> + Send,
) -> impl Stream<Item = RowEvent<R>> + Send
where
    R: Send,
{
    let mut strings = Interner::default();
    let mut init: Vec<R> = Vec::new();
    events.filter_map(move |ev| {
        let out = match ev {
            Ok(watcher::Event::Init) => {
                init.clear();
                None
            }
            Ok(watcher::Event::InitApply(o)) => {
                init.extend(convert(o, &mut strings));
                None
            }
            Ok(watcher::Event::InitDone) => Some(RowEvent::Reset(std::mem::take(&mut init))),
            Ok(watcher::Event::Apply(o)) => convert(o, &mut strings).map(RowEvent::Upsert),
            Ok(watcher::Event::Delete(o)) => o
                .meta()
                .uid
                .as_deref()
                .map(|u| RowEvent::Remove(Uid::parse(u))),
            Err(e) => Some(RowEvent::Error(e.to_string())),
        };
        future::ready(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::rows::test_support::fat_pod;
    use crate::backend::store::rows::{ColType, PodRow};
    use futures::executor::block_on;
    use futures::stream;
    use k8s_openapi::serde_json::json;
    use kube::api::GroupVersionKind;
    use watcher::Event;

    #[test]
    fn initial_list_becomes_one_reset() {
        let events = stream::iter(vec![
            Ok(Event::Init),
            Ok(Event::InitApply(fat_pod(1, 1, 1))),
            Ok(Event::InitApply(fat_pod(2, 1, 1))),
            Ok(Event::InitDone),
            Ok(Event::Apply(fat_pod(3, 1, 1))),
            Ok(Event::Delete(fat_pod(1, 1, 1))),
            Ok(Event::Init),
            Ok(Event::InitApply(fat_pod(9, 1, 1))),
            Ok(Event::InitDone),
        ]);
        let out: Vec<RowEvent<PodRow>> = block_on(rows(events, PodRow::from_object).collect());
        assert_eq!(out.len(), 4);
        assert!(matches!(&out[0], RowEvent::Reset(v) if v.len() == 2));
        assert!(matches!(&out[1], RowEvent::Upsert(r) if r.uid == Uid::Uuid(3)));
        assert!(matches!(&out[2], RowEvent::Remove(Uid::Uuid(1))));
        assert!(matches!(&out[3], RowEvent::Reset(v) if v.len() == 1));
    }

    #[test]
    fn dynamic_objects_become_rows() {
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("example.com", "v1", "Widget"),
            "widgets",
        );
        let widget = |i: u32, phase: &str| {
            let mut o =
                DynamicObject::new(&format!("w{i}"), &ar).data(json!({"status": {"phase": phase}}));
            o.metadata.uid = Some(format!("00000000-0000-0000-0000-{i:012x}"));
            o
        };
        let cols: Arc<[PrinterColumn]> = vec![PrinterColumn::new(
            "Phase",
            ".status.phase",
            ColType::String,
        )]
        .into();
        let events = stream::iter(vec![
            Ok(Event::Init),
            Ok(Event::InitApply(widget(1, "Ready"))),
            Ok(Event::InitDone),
            Ok(Event::Apply(widget(2, "Pending"))),
        ]);
        let out: Vec<RowEvent<DynamicRow>> =
            block_on(rows(events, |o, s| DynamicRow::from_dynamic(&o, &cols, s)).collect());
        assert!(matches!(&out[0], RowEvent::Reset(v) if &*v[0].name == "w1"));
        assert!(matches!(
            &out[1],
            RowEvent::Upsert(r) if r.cells[0] == crate::backend::store::rows::Cell::Text("Pending".into())
        ));
    }
}
