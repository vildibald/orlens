//! String interning for values repeated across many rows.

use std::collections::HashSet;
use std::sync::Arc;

/// Deduplicates strings such as namespaces, node names and phases so every
/// row referencing the same value shares one allocation.
#[derive(Default)]
pub struct Interner(HashSet<Arc<str>>);

impl Interner {
    pub fn intern(&mut self, s: &str) -> Arc<str> {
        if let Some(existing) = self.0.get(s) {
            return existing.clone();
        }
        let arc: Arc<str> = Arc::from(s);
        self.0.insert(arc.clone());
        arc
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_string_shares_allocation() {
        let mut i = Interner::default();
        let a = i.intern("kube-system");
        let b = i.intern(&String::from("kube-system"));
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(i.len(), 1);
        i.intern("default");
        assert_eq!(i.len(), 2);
    }
}
