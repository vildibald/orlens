//! The UI-side row store and the events that mutate it.

use indexmap::IndexMap;

use super::rows::{RowKey, Uid};

/// A change produced by a watcher, already converted to rows.
#[derive(Debug)]
pub enum RowEvent<R> {
    /// The full set after an initial list or a re-list; replaces everything.
    Reset(Vec<R>),
    /// A slice of the very first list, sent while it is still loading so the table can paint early.
    /// `first` drops what the store held; `last` completes the sync.
    Page {
        rows: Vec<R>,
        first: bool,
        last: bool,
    },
    Upsert(R),
    Remove(Uid),
    /// A watch error; the watcher retries with backoff.
    Error(String),
}

/// Rows keyed by uid, in arrival order (views sort as they need).
pub struct RowStore<R> {
    rows: IndexMap<Uid, R>,
    /// Whether the initial list has completed.
    synced: bool,
    /// Last watch error; cleared by the next successful event.
    error: Option<String>,
    /// Bumped on every change, so views can cache derived data.
    generation: u64,
}

impl<R> Default for RowStore<R> {
    fn default() -> Self {
        Self {
            rows: IndexMap::new(),
            synced: false,
            error: None,
            generation: 0,
        }
    }
}

impl<R: RowKey> RowStore<R> {
    pub fn apply(&mut self, events: impl IntoIterator<Item = RowEvent<R>>) {
        for ev in events {
            match ev {
                RowEvent::Reset(rows) => {
                    self.rows = rows.into_iter().map(|r| (r.uid().clone(), r)).collect();
                    self.rows.shrink_to_fit();
                    self.synced = true;
                    self.error = None;
                }
                RowEvent::Page { rows, first, last } => {
                    if first {
                        self.rows.clear();
                    }
                    self.rows
                        .extend(rows.into_iter().map(|r| (r.uid().clone(), r)));
                    if last {
                        self.rows.shrink_to_fit();
                        self.synced = true;
                    }
                    self.error = None;
                }
                RowEvent::Upsert(r) => {
                    self.rows.insert(r.uid().clone(), r);
                    self.error = None;
                }
                RowEvent::Remove(uid) => {
                    self.rows.swap_remove(&uid);
                    self.error = None;
                }
                RowEvent::Error(e) => self.error = Some(e),
            }
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn get(&self, uid: &Uid) -> Option<&R> {
        self.rows.get(uid)
    }

    pub const fn rows(&self) -> &IndexMap<Uid, R> {
        &self.rows
    }

    pub const fn synced(&self) -> bool {
        self.synced
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store::rows::test_support::pod_row;

    #[test]
    fn reset_upsert_remove() {
        let mut s = RowStore::default();
        s.apply([RowEvent::Upsert(pod_row(1, "old"))]);
        s.apply([RowEvent::Reset(vec![pod_row(2, "a"), pod_row(3, "b")])]);
        assert!(s.synced());
        assert_eq!(s.rows().len(), 2);
        assert!(s.get(&Uid::Uuid(1)).is_none());

        s.apply([
            RowEvent::Upsert(pod_row(2, "a2")),
            RowEvent::Upsert(pod_row(4, "c")),
            RowEvent::Remove(Uid::Uuid(3)),
        ]);
        assert_eq!(s.rows().len(), 2);
        assert_eq!(&*s.get(&Uid::Uuid(2)).unwrap().name, "a2");
        assert!(s.get(&Uid::Uuid(3)).is_none());
    }

    #[test]
    fn pages_fill_the_store_before_it_is_synced() {
        let mut s = RowStore::default();
        s.apply([RowEvent::Upsert(pod_row(9, "stale"))]);
        s.apply([RowEvent::Page {
            rows: vec![pod_row(1, "a")],
            first: true,
            last: false,
        }]);
        assert!(!s.synced());
        assert_eq!(s.rows().len(), 1);
        s.apply([RowEvent::Page {
            rows: vec![pod_row(2, "b")],
            first: false,
            last: true,
        }]);
        assert!(s.synced());
        assert_eq!(s.rows().len(), 2);
    }

    #[test]
    fn error_is_cleared_by_next_event() {
        let mut s = RowStore::default();
        s.apply([RowEvent::Error("boom".into())]);
        assert_eq!(s.error(), Some("boom"));
        s.apply([RowEvent::Upsert(pod_row(1, "a"))]);
        assert_eq!(s.error(), None);
    }

    #[test]
    fn many_upserts_then_removes() {
        let mut s = RowStore::default();
        s.apply((0..10_000).map(|i| RowEvent::Upsert(pod_row(i, "p"))));
        assert_eq!(s.rows().len(), 10_000);
        s.apply((0..5_000).map(|i| RowEvent::Remove(Uid::Uuid(i * 2))));
        assert_eq!(s.rows().len(), 5_000);
        assert!(
            s.rows()
                .keys()
                .all(|k| matches!(k, Uid::Uuid(n) if n % 2 == 1))
        );
    }
}
