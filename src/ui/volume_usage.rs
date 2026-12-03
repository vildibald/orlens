//! What the details drawer knows of the usage of the claims behind its
//! PVC or pod: the poller feeding it and the samples it kept. Lives while
//! the drawer shows the object.

use std::collections::{HashMap, VecDeque};

use gpui_kit::Task;

use crate::backend::StreamGuard;
use crate::backend::volumes::{VolumeEvent, VolumeUsage};

/// Samples kept per claim: an hour of 15 s polls, or the Prometheus
/// backfill (one point a minute) plus the polls since.
pub const HISTORY: usize = 240;

/// Where the drawer's volume stats stand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VolumeStatus {
    /// No poll answered yet.
    Pending,
    Live,
    /// No kubelet has stats for the claim: why.
    NotMounted(String),
    /// Volume stats cannot be read: why.
    Unavailable(String),
}

pub struct VolumeUsageState {
    /// Claims shown, in the pod's volume order (one for a PVC).
    pub claims: Vec<String>,
    /// Whether claim names link to their PVC (in a pod's drawer).
    pub links: bool,
    pub status: VolumeStatus,
    /// Last failed poll, if the latest one failed.
    pub error: Option<String>,
    /// Node of the latest sample.
    pub node: Option<String>,
    /// Unix second of the latest sample.
    latest: i64,
    /// Kept samples per claim, oldest first.
    history: HashMap<String, VecDeque<(i64, VolumeUsage)>>,
    /// Feeds the samples; dropping it stops the poller.
    pub poll: Option<(Task<()>, StreamGuard)>,
    /// Reads the Prometheus history, once; dropping it stops the read.
    pub backfill: Option<(Task<()>, StreamGuard)>,
}

impl VolumeUsageState {
    pub fn new(claims: Vec<String>, links: bool) -> Self {
        Self {
            claims,
            links,
            status: VolumeStatus::Pending,
            error: None,
            node: None,
            latest: 0,
            history: HashMap::new(),
            poll: None,
            backfill: None,
        }
    }

    /// Take in one poller event.
    pub fn apply(&mut self, ev: VolumeEvent) {
        match ev {
            VolumeEvent::Sample { at, node, usage } => {
                self.status = VolumeStatus::Live;
                self.error = None;
                self.node = Some(node);
                self.latest = at;
                for (claim, u) in usage {
                    let h = self.history.entry(claim).or_default();
                    if h.back().is_some_and(|&(t, _)| t >= at) {
                        continue;
                    }
                    h.push_back((at, u));
                    while h.len() > HISTORY {
                        h.pop_front();
                    }
                }
            }
            VolumeEvent::NotMounted(why) => {
                self.status = VolumeStatus::NotMounted(why);
                self.error = None;
            }
            VolumeEvent::Unavailable(why) => {
                self.status = VolumeStatus::Unavailable(why);
                self.error = None;
            }
            VolumeEvent::Error(e) => self.error = Some(e),
        }
    }

    /// Add Prometheus history of `claim`: the points older than the first
    /// kept sample, so polled samples win.
    pub fn add_history(&mut self, claim: &str, mut points: Vec<(i64, VolumeUsage)>) {
        let h = self.history.entry(claim.to_owned()).or_default();
        let first = h.front().map_or(i64::MAX, |&(t, _)| t);
        points.retain(|&(t, _)| t < first);
        points.sort_by_key(|&(t, _)| t);
        points.dedup_by_key(|&mut (t, _)| t);
        let keep = HISTORY.saturating_sub(h.len()).min(points.len());
        for p in points.into_iter().rev().take(keep) {
            h.push_front(p);
        }
    }

    /// Kept samples of `claim`, oldest first.
    pub fn series(&self, claim: &str) -> Vec<(i64, VolumeUsage)> {
        self.history
            .get(claim)
            .map_or_else(Vec::new, |h| h.iter().copied().collect())
    }

    /// `claim`'s usage in the latest sample; `None` if the kubelet did not
    /// report it then.
    pub fn current(&self, claim: &str) -> Option<VolumeUsage> {
        self.history
            .get(claim)?
            .back()
            .filter(|&&(t, _)| t == self.latest)
            .map(|&(_, u)| u)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(n: u64) -> VolumeUsage {
        VolumeUsage {
            used: n,
            capacity: 100,
            ..VolumeUsage::default()
        }
    }

    fn sample(at: i64, usage: Vec<(&str, u64)>) -> VolumeEvent {
        VolumeEvent::Sample {
            at,
            node: "n1".into(),
            usage: usage
                .into_iter()
                .map(|(c, n)| (c.to_owned(), used(n)))
                .collect(),
        }
    }

    fn times(s: &VolumeUsageState, claim: &str) -> Vec<i64> {
        s.series(claim).into_iter().map(|(t, _)| t).collect()
    }

    #[test]
    fn samples_are_capped_and_current_tracks_the_latest() {
        let mut s = VolumeUsageState::new(vec!["a".into(), "b".into()], true);
        assert_eq!(s.status, VolumeStatus::Pending);
        for i in 0..300 {
            s.apply(sample(i, vec![("a", 1)]));
        }
        assert_eq!(s.series("a").len(), HISTORY);
        assert_eq!(times(&s, "a")[0], 300 - i64::try_from(HISTORY).unwrap());
        assert_eq!(s.status, VolumeStatus::Live);
        assert_eq!(s.node.as_deref(), Some("n1"));
        assert_eq!(s.current("a"), Some(used(1)));
        // "b" was never reported; "a" drops out of the next sample.
        s.apply(sample(400, vec![("b", 2)]));
        assert_eq!(s.current("a"), None);
        assert_eq!(s.current("b"), Some(used(2)));
        s.apply(VolumeEvent::Error("boom".into()));
        assert_eq!(s.error.as_deref(), Some("boom"));
        assert_eq!(s.status, VolumeStatus::Live);
        s.apply(VolumeEvent::Unavailable("forbidden".into()));
        assert_eq!(s.status, VolumeStatus::Unavailable("forbidden".into()));
        assert_eq!(s.error, None);
    }

    #[test]
    fn backfill_goes_before_polled_samples() {
        let mut s = VolumeUsageState::new(vec!["a".into()], false);
        s.apply(sample(100, vec![("a", 5)]));
        s.apply(sample(115, vec![("a", 6)]));
        s.add_history(
            "a",
            vec![(110, used(9)), (40, used(1)), (40, used(1)), (70, used(2))],
        );
        assert_eq!(times(&s, "a"), [40, 70, 100, 115]);
        assert_eq!(s.current("a"), Some(used(6)));
        // Before any poll, the backfill alone is charted.
        let mut s = VolumeUsageState::new(vec!["a".into()], false);
        s.add_history("a", (0..300).map(|i| (i, used(1))).collect());
        assert_eq!(s.series("a").len(), HISTORY);
        assert_eq!(*times(&s, "a").last().unwrap(), 299);
        assert_eq!(s.current("a"), None);
    }
}
