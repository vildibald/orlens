//! Live list of a cluster's namespace names, for the namespace selector.
//!
//! Uses a metadata-only watch, so only names (not specs or statuses) cross
//! the wire. Runs while its context is active; drop the stream to stop.

use futures::{Stream, StreamExt as _, future};
use k8s_openapi::api::core::v1::Namespace;
use kube::Api;
use kube::core::PartialObjectMeta;
use kube::runtime::{WatchStreamExt as _, watcher};

use crate::backend::ClientPool;
use crate::backend::clients::until_auth_failure;

#[derive(Debug, PartialEq, Eq)]
pub enum NsEvent {
    /// The full set after an initial list or a re-list.
    Reset(Vec<String>),
    Add(String),
    Remove(String),
    /// A watch error; the watcher retries with backoff.
    Error(String),
}

/// Watch namespace names in `context`. Must be polled on the tokio runtime.
/// Rebuilds the client when its credentials stop working.
pub fn watch_namespaces(pool: ClientPool, context: String) -> impl Stream<Item = NsEvent> + Send {
    crate::backend::stats::counted_watch(pool.resilient(
        context,
        |client| {
            // `PartialObjectMeta` makes the API issue metadata-only requests.
            let api: Api<Meta> = Api::all(client);
            events(until_auth_failure(
                watcher(api, watcher::Config::default()).default_backoff(),
            ))
        },
        NsEvent::Error,
    ))
}

type Meta = PartialObjectMeta<Namespace>;

fn name(m: Meta) -> Option<String> {
    m.metadata.name
}

/// Convert raw watcher events, buffering the initial list into one `Reset`.
fn events(
    raw: impl Stream<Item = Result<watcher::Event<Meta>, watcher::Error>> + Send,
) -> impl Stream<Item = NsEvent> + Send {
    let mut init: Vec<String> = Vec::new();
    raw.filter_map(move |ev| {
        let out = match ev {
            Ok(watcher::Event::Init) => {
                init.clear();
                None
            }
            Ok(watcher::Event::InitApply(m)) => {
                init.extend(name(m));
                None
            }
            Ok(watcher::Event::InitDone) => Some(NsEvent::Reset(std::mem::take(&mut init))),
            Ok(watcher::Event::Apply(m)) => name(m).map(NsEvent::Add),
            Ok(watcher::Event::Delete(m)) => name(m).map(NsEvent::Remove),
            Err(e) => Some(NsEvent::Error(e.to_string())),
        };
        future::ready(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use futures::stream;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
    use watcher::Event;

    fn ns(n: &str) -> Meta {
        PartialObjectMeta {
            types: None,
            metadata: ObjectMeta {
                name: Some(n.to_owned()),
                ..Default::default()
            },
            _phantom: std::marker::PhantomData,
        }
    }

    #[test]
    fn initial_list_becomes_one_reset() {
        let raw = stream::iter(vec![
            Ok(Event::Init),
            Ok(Event::InitApply(ns("default"))),
            Ok(Event::InitApply(ns("kube-system"))),
            Ok(Event::InitDone),
            Ok(Event::Apply(ns("team"))),
            Ok(Event::Delete(ns("default"))),
        ]);
        let out: Vec<NsEvent> = block_on(events(raw).collect());
        assert_eq!(
            out,
            [
                NsEvent::Reset(vec!["default".into(), "kube-system".into()]),
                NsEvent::Add("team".into()),
                NsEvent::Remove("default".into()),
            ]
        );
    }
}
