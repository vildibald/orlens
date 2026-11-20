//! Workload rows: deployments, stateful sets, daemon sets, replica sets, jobs
//! and cron jobs.

use std::sync::Arc;

use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};

use super::{Row, Uid, created, name, namespace, owner_kind, sat_u32, secs};
use crate::backend::store::intern::Interner;

#[derive(Clone, Debug)]
pub struct DeploymentRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub desired: u32,
    pub ready: u32,
    pub updated: u32,
    pub available: u32,
    pub created: i64,
}

impl Row for DeploymentRow {
    type Object = Deployment;

    fn from_object(d: Deployment, strings: &mut Interner) -> Option<Self> {
        let meta = &d.metadata;
        let st = d.status.as_ref();
        let field = |f: fn(&k8s_openapi::api::apps::v1::DeploymentStatus) -> Option<i32>| {
            st.and_then(f).map_or(0, sat_u32)
        };
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            desired: d.spec.replicas.map_or(1, sat_u32),
            ready: field(|s| s.ready_replicas),
            updated: field(|s| s.updated_replicas),
            available: field(|s| s.available_replicas),
            created: created(meta),
        })
    }
}

row_ids!(DeploymentRow);

#[derive(Clone, Debug)]
pub struct StatefulSetRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub desired: u32,
    pub ready: u32,
    pub created: i64,
}

impl Row for StatefulSetRow {
    type Object = StatefulSet;

    fn from_object(s: StatefulSet, strings: &mut Interner) -> Option<Self> {
        let meta = &s.metadata;
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            desired: s.spec.replicas.map_or(1, sat_u32),
            ready: s
                .status
                .as_ref()
                .and_then(|s| s.ready_replicas)
                .map_or(0, sat_u32),
            created: created(meta),
        })
    }
}

row_ids!(StatefulSetRow);

#[derive(Clone, Debug)]
pub struct DaemonSetRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub desired: u32,
    pub current: u32,
    pub ready: u32,
    pub updated: u32,
    pub available: u32,
    pub created: i64,
}

impl Row for DaemonSetRow {
    type Object = DaemonSet;

    fn from_object(d: DaemonSet, strings: &mut Interner) -> Option<Self> {
        let meta = &d.metadata;
        let st = d.status.unwrap_or_default();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            desired: sat_u32(st.desired_number_scheduled),
            current: sat_u32(st.current_number_scheduled),
            ready: sat_u32(st.number_ready),
            updated: st.updated_number_scheduled.map_or(0, sat_u32),
            available: st.number_available.map_or(0, sat_u32),
            created: created(meta),
        })
    }
}

row_ids!(DaemonSetRow);

#[derive(Clone, Debug)]
pub struct ReplicaSetRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub desired: u32,
    pub current: u32,
    pub ready: u32,
    pub owner_kind: Option<Arc<str>>,
    pub created: i64,
}

impl Row for ReplicaSetRow {
    type Object = ReplicaSet;

    fn from_object(r: ReplicaSet, strings: &mut Interner) -> Option<Self> {
        let meta = &r.metadata;
        let st = r.status.as_ref();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            desired: r.spec.replicas.map_or(1, sat_u32),
            current: st.map_or(0, |s| sat_u32(s.replicas)),
            ready: st.and_then(|s| s.ready_replicas).map_or(0, sat_u32),
            owner_kind: owner_kind(meta, strings),
            created: created(meta),
        })
    }
}

row_ids!(ReplicaSetRow);

#[derive(Clone, Debug)]
pub struct JobRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub succeeded: u32,
    pub completions: u32,
    /// `Complete`, `Failed`, `Suspended`, `Terminating` or `Running`.
    pub status: Arc<str>,
    /// Unix seconds; 0 if not started / not finished.
    pub start: i64,
    pub finish: i64,
    pub created: i64,
}

impl JobRow {
    /// Run time in seconds: until completion, or until `now` while running.
    pub fn duration(&self, now: i64) -> Option<i64> {
        (self.start != 0).then(|| {
            let end = if self.finish == 0 { now } else { self.finish };
            (end - self.start).max(0)
        })
    }
}

impl Row for JobRow {
    type Object = Job;

    fn from_object(j: Job, strings: &mut Interner) -> Option<Self> {
        let meta = &j.metadata;
        let st = j.status.as_ref();
        let condition = |kind: &str| {
            st.and_then(|s| s.conditions.as_deref())
                .unwrap_or_default()
                .iter()
                .any(|c| c.type_ == kind && c.status == "True")
        };
        let suspended = j.spec.as_ref().and_then(|s| s.suspend) == Some(true);
        let status = if meta.deletion_timestamp.is_some() {
            "Terminating"
        } else if condition("Complete") {
            "Complete"
        } else if condition("Failed") {
            "Failed"
        } else if suspended {
            "Suspended"
        } else {
            "Running"
        };
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            succeeded: st.and_then(|s| s.succeeded).map_or(0, sat_u32),
            completions: j
                .spec
                .as_ref()
                .and_then(|s| s.completions)
                .map_or(1, sat_u32),
            status: strings.intern(status),
            start: secs(st.and_then(|s| s.start_time.as_ref())),
            finish: secs(st.and_then(|s| s.completion_time.as_ref())),
            created: created(meta),
        })
    }
}

row_ids!(JobRow);

#[derive(Clone, Debug)]
pub struct CronJobRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub schedule: Arc<str>,
    pub suspend: bool,
    pub active: u32,
    /// Unix seconds; 0 if never scheduled.
    pub last_schedule: i64,
    pub created: i64,
}

impl Row for CronJobRow {
    type Object = CronJob;

    fn from_object(c: CronJob, strings: &mut Interner) -> Option<Self> {
        let meta = &c.metadata;
        let spec = &c.spec;
        let st = c.status.as_ref();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            schedule: strings.intern(&spec.schedule),
            suspend: spec.suspend == Some(true),
            active: st
                .and_then(|s| s.active.as_ref())
                .map_or(0, |a| u32::try_from(a.len()).unwrap_or(u32::MAX)),
            last_schedule: secs(st.and_then(|s| s.last_schedule_time.as_ref())),
            created: created(meta),
        })
    }
}

row_ids!(CronJobRow);

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::batch::v1::{JobCondition, JobSpec, JobStatus};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use k8s_openapi::jiff::Timestamp;

    fn meta(name: &str) -> ObjectMeta {
        ObjectMeta {
            name: Some(name.to_owned()),
            namespace: Some("default".to_owned()),
            uid: Some("u1".to_owned()),
            ..Default::default()
        }
    }

    fn time(s: i64) -> Time {
        Time(Timestamp::from_second(s).unwrap())
    }

    fn job(conditions: &[&str], suspend: bool) -> Job {
        Job {
            metadata: meta("j"),
            spec: Some(JobSpec {
                completions: Some(3),
                suspend: Some(suspend),
                ..Default::default()
            }),
            status: Some(JobStatus {
                succeeded: Some(2),
                start_time: Some(time(100)),
                conditions: Some(
                    conditions
                        .iter()
                        .map(|c| JobCondition {
                            type_: (*c).to_owned(),
                            status: "True".to_owned(),
                            ..Default::default()
                        })
                        .collect(),
                ),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn job_status_and_duration() {
        let mut s = Interner::default();
        let running = JobRow::from_object(job(&[], false), &mut s).unwrap();
        assert_eq!(&*running.status, "Running");
        assert_eq!((running.succeeded, running.completions), (2, 3));
        assert_eq!(running.duration(160), Some(60));
        assert_eq!(
            &*JobRow::from_object(job(&["Complete"], false), &mut s)
                .unwrap()
                .status,
            "Complete"
        );
        assert_eq!(
            &*JobRow::from_object(job(&["Failed"], false), &mut s)
                .unwrap()
                .status,
            "Failed"
        );
        assert_eq!(
            &*JobRow::from_object(job(&[], true), &mut s).unwrap().status,
            "Suspended"
        );
        let mut done = job(&["Complete"], false);
        done.status.as_mut().unwrap().completion_time = Some(time(130));
        let done = JobRow::from_object(done, &mut s).unwrap();
        assert_eq!(done.duration(999), Some(30));
    }

    #[test]
    fn daemon_set_without_status_is_zero() {
        let d = DaemonSet {
            metadata: meta("ds"),
            ..Default::default()
        };
        let row = DaemonSetRow::from_object(d, &mut Interner::default()).unwrap();
        assert_eq!((row.desired, row.ready, row.available), (0, 0, 0));
    }
}
