//! Which dock pane each tab sits in, and which tab each pane shows.
//!
//! The tabs themselves live in `AppShell` (the YAML tab, then editor, log
//! and shell tabs); callers pass their current order as `all`. Tabs are in
//! the left pane unless moved right. The split is open exactly while both
//! panes have tabs: emptying either pane folds everything back left.

use crate::app::DockTab;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Left,
    Right,
}

impl Pane {
    pub const fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    const fn ix(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }
}

#[derive(Debug)]
pub struct DockLayout {
    /// Tabs moved to the right pane.
    right: Vec<DockTab>,
    /// The tab each pane shows.
    active: [DockTab; 2],
    /// The pane new tabs open in and keyboard actions act on.
    focused: Pane,
}

impl Default for DockLayout {
    fn default() -> Self {
        Self {
            right: Vec::new(),
            active: [DockTab::Yaml; 2],
            focused: Pane::Left,
        }
    }
}

impl DockLayout {
    pub const fn is_split(&self) -> bool {
        !self.right.is_empty()
    }

    pub const fn focused(&self) -> Pane {
        self.focused
    }

    pub fn focus(&mut self, pane: Pane) {
        if pane == Pane::Left || self.is_split() {
            self.focused = pane;
        }
    }

    pub fn pane_of(&self, tab: DockTab) -> Pane {
        if self.right.contains(&tab) {
            Pane::Right
        } else {
            Pane::Left
        }
    }

    /// The tabs of `pane`, in `all`'s order.
    pub fn tabs(&self, all: &[DockTab], pane: Pane) -> Vec<DockTab> {
        all.iter()
            .copied()
            .filter(|t| self.pane_of(*t) == pane)
            .collect()
    }

    /// The tab `pane` shows.
    pub const fn active(&self, pane: Pane) -> DockTab {
        self.active[pane.ix()]
    }

    /// The tab the focused pane shows.
    pub const fn current(&self) -> DockTab {
        self.active(self.focused)
    }

    /// Show `tab` in its pane and focus that pane.
    pub fn show(&mut self, tab: DockTab) {
        let pane = self.pane_of(tab);
        self.active[pane.ix()] = tab;
        self.focused = pane;
    }

    /// A tab just opened: it joins the focused pane and is shown.
    pub fn add(&mut self, tab: DockTab) {
        if self.focused == Pane::Right && self.is_split() && !self.right.contains(&tab) {
            self.right.push(tab);
        }
        self.show(tab);
    }

    /// `tab` is about to close; `all` still holds it. Its pane shows its
    /// neighbour instead (the next tab, else the previous one).
    pub fn remove(&mut self, tab: DockTab, all: &[DockTab]) {
        let pane = self.pane_of(tab);
        if self.active[pane.ix()] == tab {
            let list = self.tabs(all, pane);
            let ix = list.iter().position(|t| *t == tab).unwrap_or(0);
            let next = list
                .get(ix + 1)
                .or_else(|| ix.checked_sub(1).and_then(|i| list.get(i)))
                .copied();
            if let Some(next) = next {
                self.active[pane.ix()] = next;
            }
        }
        self.right.retain(|t| *t != tab);
        let remaining: Vec<DockTab> = all.iter().copied().filter(|t| *t != tab).collect();
        self.retain(&remaining);
    }

    /// Move `tab` to the other pane and show it there. Moving a pane's last
    /// tab folds the split.
    pub fn move_to_other(&mut self, tab: DockTab, all: &[DockTab]) {
        let from = self.pane_of(tab);
        let list = self.tabs(all, from);
        if self.active[from.ix()] == tab {
            let ix = list.iter().position(|t| *t == tab).unwrap_or(0);
            if let Some(next) = list
                .get(ix + 1)
                .or_else(|| ix.checked_sub(1).and_then(|i| list.get(i)))
            {
                self.active[from.ix()] = *next;
            }
        }
        match from {
            Pane::Left => self.right.push(tab),
            Pane::Right => self.right.retain(|t| *t != tab),
        }
        self.retain(all);
        self.show(tab);
    }

    /// Show the focused pane's tab `delta` places along (wrapping).
    pub fn cycle(&mut self, all: &[DockTab], delta: isize) {
        let list = self.tabs(all, self.focused);
        if list.is_empty() {
            return;
        }
        let ix = list.iter().position(|t| *t == self.current()).unwrap_or(0);
        let n = isize::try_from(list.len()).unwrap_or(isize::MAX);
        let next = (isize::try_from(ix).unwrap_or(0) + delta).rem_euclid(n);
        self.show(list[usize::try_from(next).unwrap_or(0)]);
    }

    /// Keep the invariants for tabs `all`: both panes non-empty or no
    /// split, and every pane's active tab one of its own. Drops tabs that
    /// closed while the layout was put away.
    pub fn retain(&mut self, all: &[DockTab]) {
        self.right.retain(|t| all.contains(t));
        if self.tabs(all, Pane::Left).is_empty() || self.right.is_empty() {
            self.right.clear();
            if self.focused == Pane::Right {
                self.active[0] = self.active[1];
            }
            self.focused = Pane::Left;
        }
        for pane in [Pane::Left, Pane::Right] {
            let list = self.tabs(all, pane);
            if !list.contains(&self.active[pane.ix()]) {
                self.active[pane.ix()] = list.first().copied().unwrap_or(DockTab::Yaml);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L1: DockTab = DockTab::Logs(1);
    const L2: DockTab = DockTab::Logs(2);
    const S3: DockTab = DockTab::Shell(3);

    #[test]
    fn opens_in_focused_pane() {
        let mut d = DockLayout::default();
        d.add(L1);
        assert_eq!(d.current(), L1);
        assert!(!d.is_split());
        let all = [DockTab::Yaml, L1];
        d.move_to_other(L1, &all);
        assert!(d.is_split());
        assert_eq!(d.focused(), Pane::Right);
        d.add(L2);
        assert_eq!(d.pane_of(L2), Pane::Right);
        assert_eq!(d.active(Pane::Right), L2);
        assert_eq!(d.active(Pane::Left), DockTab::Yaml);
    }

    #[test]
    fn close_shows_neighbour() {
        let mut d = DockLayout::default();
        let all = [DockTab::Yaml, L1, L2, S3];
        d.show(L2);
        d.remove(L2, &all);
        assert_eq!(d.current(), S3);
        let all = [DockTab::Yaml, L1, S3];
        d.remove(S3, &all);
        assert_eq!(d.current(), L1);
    }

    #[test]
    fn emptying_a_pane_folds_split() {
        let mut d = DockLayout::default();
        let all = [DockTab::Yaml, L1, L2];
        d.move_to_other(L1, &all);
        d.move_to_other(L2, &all);
        assert_eq!(d.tabs(&all, Pane::Right), [L1, L2]);
        d.remove(L2, &all);
        assert!(d.is_split());
        assert_eq!(d.active(Pane::Right), L1);
        d.remove(L1, &[DockTab::Yaml, L1]);
        assert!(!d.is_split());
        assert_eq!(d.focused(), Pane::Left);
        assert_eq!(d.current(), DockTab::Yaml);
    }

    #[test]
    fn moving_last_left_tab_folds_split() {
        let mut d = DockLayout::default();
        let all = [DockTab::Yaml, L1];
        d.move_to_other(L1, &all);
        // YAML is the left pane's last tab: moving it leaves no split.
        d.move_to_other(DockTab::Yaml, &all);
        assert!(!d.is_split());
        assert_eq!(d.tabs(&all, Pane::Left), all);
        assert_eq!(d.current(), DockTab::Yaml);
        // Moving back from the right pane re-joins the left one.
        d.move_to_other(L1, &all);
        d.move_to_other(L1, &all);
        assert!(!d.is_split());
        assert_eq!(d.current(), L1);
    }

    #[test]
    fn retain_drops_closed_tabs() {
        let mut d = DockLayout::default();
        let all = [DockTab::Yaml, L1, L2];
        d.move_to_other(L2, &all);
        assert_eq!(d.current(), L2);
        // L2 closed while the layout was put away.
        d.retain(&[DockTab::Yaml, L1]);
        assert!(!d.is_split());
        assert_eq!(d.focused(), Pane::Left);
        assert_eq!(
            d.tabs(&[DockTab::Yaml, L1], Pane::Left),
            [DockTab::Yaml, L1]
        );
        assert!([DockTab::Yaml, L1].contains(&d.current()));
    }

    #[test]
    fn cycle_wraps_within_pane() {
        let mut d = DockLayout::default();
        let all = [DockTab::Yaml, L1, L2, S3];
        d.move_to_other(S3, &all);
        d.focus(Pane::Left);
        d.cycle(&all, 1);
        assert_eq!(d.current(), L1);
        d.cycle(&all, -2);
        assert_eq!(d.current(), L2);
        d.cycle(&all, 1);
        assert_eq!(d.current(), DockTab::Yaml);
    }
}
