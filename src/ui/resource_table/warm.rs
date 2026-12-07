//! Recently shown views, kept watching so that going back to one is
//! instant. Dropping a view (on eviction or invalidation) stops its watch.

use std::collections::VecDeque;
use std::sync::Arc;

use super::ResourceView;
use crate::backend::filters::ObjectFilter;

/// How many views stay alive besides the shown one.
pub const WARM_VIEWS: usize = 8;

/// What a view shows: its context, nav item, namespace (`None` for all
/// namespaces or a cluster-scoped kind) and custom filter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ViewKey {
    pub context: String,
    pub nav: String,
    pub namespace: Option<String>,
    pub filter: Option<Arc<ObjectFilter>>,
}

/// Up to [`WARM_VIEWS`] views, most recently shown first.
pub struct WarmViews<V = ResourceView> {
    views: VecDeque<(ViewKey, V)>,
}

impl<V> Default for WarmViews<V> {
    fn default() -> Self {
        Self {
            views: VecDeque::new(),
        }
    }
}

impl<V> WarmViews<V> {
    /// Remove and return the view kept for `key`.
    pub fn take(&mut self, key: &ViewKey) -> Option<V> {
        let ix = self.views.iter().position(|(k, _)| k == key)?;
        self.views.remove(ix).map(|(_, v)| v)
    }

    /// Keep `view` as the most recent, dropping the oldest past the cap.
    pub fn put(&mut self, key: ViewKey, view: V) {
        drop(self.take(&key));
        self.views.push_front((key, view));
        self.views.truncate(WARM_VIEWS);
    }

    /// Drop the views of contexts for which `keep` is false.
    pub fn retain_contexts(&mut self, keep: impl Fn(&str) -> bool) {
        self.views.retain(|(k, _)| keep(&k.context));
    }

    #[cfg(test)]
    fn keys(&self) -> Vec<&str> {
        self.views.iter().map(|(k, _)| k.nav.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(ctx: &str, nav: &str) -> ViewKey {
        ViewKey {
            context: ctx.into(),
            nav: nav.into(),
            ..ViewKey::default()
        }
    }

    #[test]
    fn take_returns_and_removes() {
        let mut w = WarmViews::default();
        w.put(key("a", "Pods"), 1);
        assert_eq!(w.take(&key("a", "Pods")), Some(1));
        assert_eq!(w.take(&key("a", "Pods")), None);
        assert_eq!(w.take(&key("b", "Pods")), None);
    }

    #[test]
    fn namespace_is_part_of_the_key() {
        let mut w = WarmViews::default();
        w.put(key("a", "Pods"), 1);
        let scoped = ViewKey {
            namespace: Some("default".into()),
            ..key("a", "Pods")
        };
        assert_eq!(w.take(&scoped), None);
    }

    #[test]
    fn oldest_is_evicted_past_the_cap() {
        let mut w = WarmViews::default();
        for i in 0..=WARM_VIEWS {
            w.put(key("a", &i.to_string()), i);
        }
        assert_eq!(w.keys().len(), WARM_VIEWS);
        assert_eq!(w.take(&key("a", "0")), None);
        assert_eq!(w.take(&key("a", "1")), Some(1));
    }

    #[test]
    fn put_again_makes_most_recent() {
        let mut w = WarmViews::default();
        w.put(key("a", "x"), 1);
        w.put(key("a", "y"), 2);
        w.put(key("a", "x"), 3);
        assert_eq!(w.keys(), ["x", "y"]);
        assert_eq!(w.take(&key("a", "x")), Some(3));
    }

    #[test]
    fn retain_contexts_drops_others() {
        let mut w = WarmViews::default();
        w.put(key("a", "x"), 1);
        w.put(key("b", "y"), 2);
        w.retain_contexts(|c| c != "a");
        assert_eq!(w.keys(), ["y"]);
    }
}
