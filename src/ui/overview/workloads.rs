//! Workloads › Overview: how many of each workload kind there are in the
//! selected namespaces and in what state, plus the newest events.

use gpui_kit::component::tooltip::Tooltip;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use k8s_openapi::api::apps::v1::{DaemonSet, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::Job;

use super::widgets::{section_title, status_card, status_pie};
use super::{OverviewEvent, Watch, watch};
use crate::backend::overview::{
    Counts, by_owner, controller_counts, cronjob_counts, deployment_counts, job_counts, pod_counts,
};
use crate::backend::store::RowStore;
use crate::backend::store::rows::overview::{OvCronJob, OvDeployment, OvEvent, OvOwned, OvPod};
use crate::settings::{AppSettings, OverviewStyle};
use crate::ui::resource_table::{age, now};
use crate::ui::theme::tokens;

/// The kinds counted, in Freelens's order: (title, nav id).
const KINDS: [(&str, &str); 7] = [
    ("Pods", "Pods"),
    ("Deployments", "Deployments"),
    ("Daemon Sets", "DaemonSets"),
    ("Stateful Sets", "StatefulSets"),
    ("Replica Sets", "ReplicaSets"),
    ("Jobs", "Jobs"),
    ("Cron Jobs", "CronJobs"),
];

/// Events shown, newest first.
const EVENTS_SHOWN: usize = 10;

/// A sortable column of the events list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EventCol {
    Type,
    Namespace,
    Object,
    Count,
    Age,
    LastSeen,
}

pub struct WorkloadsOverview {
    pods: RowStore<OvPod>,
    deployments: RowStore<OvDeployment>,
    daemon_sets: RowStore<OvOwned<DaemonSet>>,
    stateful_sets: RowStore<OvOwned<StatefulSet>>,
    replica_sets: RowStore<OvOwned<ReplicaSet>>,
    jobs: RowStore<OvOwned<Job>>,
    cron_jobs: RowStore<OvCronJob>,
    events: RowStore<OvEvent>,
    /// Per kind of [`KINDS`]: (items, counts).
    counts: [(usize, Counts); 7],
    /// Sorted column and whether ascending.
    sort: (EventCol, bool),
    _watches: Vec<Watch>,
}

impl EventEmitter<OverviewEvent> for WorkloadsOverview {}

impl WorkloadsOverview {
    /// Watch every workload kind and the events in `namespace` (all when
    /// `None`) of `context`.
    pub fn new(context: &str, namespace: Option<&str>, cx: &Context<Self>) -> Self {
        let ns = namespace.map(str::to_owned);
        let w = |cx: &Context<Self>| -> Vec<Watch> {
            vec![
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.pods,
                    |s, _| s.recount(),
                ),
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.deployments,
                    |s, _| s.recount(),
                ),
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.daemon_sets,
                    |s, _| s.recount(),
                ),
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.stateful_sets,
                    |s, _| s.recount(),
                ),
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.replica_sets,
                    |s, _| s.recount(),
                ),
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.jobs,
                    |s, _| s.recount(),
                ),
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.cron_jobs,
                    |s, _| s.recount(),
                ),
                watch(
                    cx,
                    context,
                    ns.clone(),
                    None,
                    |s: &mut Self| &mut s.events,
                    |_, _| {},
                ),
            ]
        };
        let watches = w(cx);
        Self {
            pods: RowStore::default(),
            deployments: RowStore::default(),
            daemon_sets: RowStore::default(),
            stateful_sets: RowStore::default(),
            replica_sets: RowStore::default(),
            jobs: RowStore::default(),
            cron_jobs: RowStore::default(),
            events: RowStore::default(),
            counts: Default::default(),
            sort: (EventCol::Age, true),
            _watches: watches,
        }
    }

    /// Recount every kind's statuses from the stores.
    fn recount(&mut self) {
        let pods: Vec<&OvPod> = self.pods.rows().values().collect();
        let owners = by_owner(pods.iter().copied());
        let ds: Vec<_> = uids_of(&self.daemon_sets);
        let ss: Vec<_> = uids_of(&self.stateful_sets);
        let rs: Vec<_> = uids_of(&self.replica_sets);
        let jobs: Vec<_> = uids_of(&self.jobs);
        self.counts = [
            (pods.len(), pod_counts(pods.iter().copied())),
            (
                self.deployments.rows().len(),
                deployment_counts(self.deployments.rows().values(), &pods),
            ),
            (ds.len(), controller_counts(&ds, &owners)),
            (ss.len(), controller_counts(&ss, &owners)),
            (rs.len(), controller_counts(&rs, &owners)),
            (jobs.len(), job_counts(&jobs, &owners)),
            (
                self.cron_jobs.rows().len(),
                cronjob_counts(self.cron_jobs.rows().values()),
            ),
        ];
    }

    /// Watch errors, one line each.
    fn load_errors(&self) -> Vec<String> {
        [
            ("Pods", self.pods.error()),
            ("Deployments", self.deployments.error()),
            ("Daemon Sets", self.daemon_sets.error()),
            ("Stateful Sets", self.stateful_sets.error()),
            ("Replica Sets", self.replica_sets.error()),
            ("Jobs", self.jobs.error()),
            ("Cron Jobs", self.cron_jobs.error()),
            ("Events", self.events.error()),
        ]
        .into_iter()
        .filter_map(|(k, e)| e.map(|e| format!("{k}: {e}")))
        .collect()
    }

    /// The events list's rows: sorted, then the first [`EVENTS_SHOWN`].
    fn shown_events(&self) -> Vec<&OvEvent> {
        let mut events: Vec<&OvEvent> = self.events.rows().values().collect();
        let (col, asc) = self.sort;
        events.sort_by(|a, b| {
            let o = match col {
                EventCol::Type => a.warning.cmp(&b.warning),
                EventCol::Namespace => a.namespace.cmp(&b.namespace),
                EventCol::Object => a.involved.name.cmp(&b.involved.name),
                EventCol::Count => a.count.cmp(&b.count),
                // Ascending age is newest first.
                EventCol::Age => b.created.cmp(&a.created),
                EventCol::LastSeen => b.last_seen.cmp(&a.last_seen),
            };
            if asc { o } else { o.reverse() }
        });
        events.truncate(EVENTS_SHOWN);
        events
    }

    fn statuses(&self, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let style = AppSettings::get(cx).overview.style;
        let mut grid = h_flex().flex_wrap().gap_4().items_start();
        for (i, ((title, nav), (n, counts))) in KINDS.iter().zip(&self.counts).enumerate() {
            let nav: &'static str = nav;
            let open = cx.listener(move |_, _, _, cx| cx.emit(OverviewEvent::Open(nav)));
            grid = grid.child(match style {
                OverviewStyle::Cards => {
                    status_card(("workload-card", i), (*title).into(), counts, &t)
                        .on_click(open)
                        .into_any_element()
                }
                OverviewStyle::Charts => v_flex()
                    .w(px(170.))
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id(("workload-title", i))
                            .text_color(t.accent)
                            .cursor_pointer()
                            .hover(Styled::underline)
                            .child(format!("{title} ({n})"))
                            .on_click(open),
                    )
                    .child(status_pie(("workload-pie", i), counts, &t))
                    .into_any_element(),
            });
        }
        grid.into_any_element()
    }

    #[allow(clippy::too_many_lines)]
    fn events_list(&self, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let now = now();
        let header_cell = |label: &'static str, col: Option<EventCol>, width: Option<f32>| {
            let sorted = col.filter(|c| *c == self.sort.0);
            let arrow = sorted
                .map(|_| if self.sort.1 { " ▲" } else { " ▼" })
                .unwrap_or_default();
            let cell = div()
                .id(label)
                .truncate()
                .when_some(width, |d, w| d.w(px(w)).flex_shrink_0())
                .when(width.is_none(), |d| d.flex_1().min_w(px(120.)))
                .child(format!("{label}{arrow}"));
            match col {
                Some(col) => cell
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sort = if this.sort.0 == col {
                            (col, !this.sort.1)
                        } else {
                            (col, true)
                        };
                        cx.notify();
                    })),
                None => cell,
            }
        };
        let header = h_flex()
            .h(px(28.))
            .px_2()
            .gap_2()
            .text_color(t.text_muted)
            .border_b_1()
            .border_color(t.separator)
            .child(header_cell("Type", Some(EventCol::Type), Some(70.)))
            .child(header_cell("Message", None, None))
            .child(header_cell(
                "Namespace",
                Some(EventCol::Namespace),
                Some(120.),
            ))
            .child(header_cell(
                "Involved Object",
                Some(EventCol::Object),
                Some(180.),
            ))
            .child(header_cell("Source", None, Some(140.)))
            .child(header_cell("Count", Some(EventCol::Count), Some(50.)))
            .child(header_cell("Age", Some(EventCol::Age), Some(50.)))
            .child(header_cell(
                "Last Seen",
                Some(EventCol::LastSeen),
                Some(70.),
            ));
        let cell = |s: String, w: Option<f32>| {
            div()
                .truncate()
                .when_some(w, |d, w| d.w(px(w)).flex_shrink_0())
                .when(w.is_none(), |d| d.flex_1().min_w(px(120.)))
                .child(s)
        };
        let rows = self.shown_events().into_iter().map(|e| {
            let uid = e.uid.clone();
            let kind = if e.warning { "Warning" } else { "Normal" };
            h_flex()
                .id(SharedString::from(format!("event-{:?}", e.uid)))
                .h(px(28.))
                .px_2()
                .gap_2()
                .border_b_1()
                .border_color(t.separator)
                .cursor_pointer()
                .hover(|d| d.bg(t.island_bg_hover))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(OverviewEvent::RevealEvent(uid.clone()));
                }))
                .child(cell(kind.into(), Some(70.)).when(e.warning, |d| d.text_color(t.warning)))
                .child(cell(e.message.to_string(), None))
                .child(cell(e.namespace.to_string(), Some(120.)))
                .child(cell(
                    format!("{}: {}", e.involved.kind, e.involved.name),
                    Some(180.),
                ))
                .child(cell(e.source.to_string(), Some(140.)))
                .child(cell(e.count.to_string(), Some(50.)))
                .child(cell(age(now, e.created), Some(50.)))
                .child(cell(age(now, e.last_seen), Some(70.)))
        });
        let empty = self.events.rows().is_empty();
        v_flex()
            .gap_2()
            .child(
                h_flex().gap_3().child(section_title(&t, "Events")).child(
                    div()
                        .id("all-events")
                        .text_color(t.accent)
                        .cursor_pointer()
                        .hover(Styled::underline)
                        .child("Show all")
                        .on_click(
                            cx.listener(|_, _, _, cx| cx.emit(OverviewEvent::Open("Events"))),
                        ),
                ),
            )
            .child(v_flex().child(header).children(rows).when(empty, |d| {
                d.child(
                    div()
                        .p_3()
                        .text_color(t.text_muted)
                        .child(if self.events.synced() {
                            "No events"
                        } else {
                            "Loading…"
                        }),
                )
            }))
    }
}

fn uids_of<K: 'static>(s: &RowStore<OvOwned<K>>) -> Vec<crate::backend::store::Uid> {
    s.rows().keys().cloned().collect()
}

impl Render for WorkloadsOverview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let errors = self.load_errors();
        v_flex()
            .id("workloads-overview")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_6()
            .when(!errors.is_empty(), |d| {
                let tip = errors.join("\n");
                d.child(
                    h_flex().child(
                        div()
                            .id("load-errors")
                            .text_color(t.warning)
                            .child(format!("⚠ {} failed to load", errors.len()))
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                    ),
                )
            })
            .child(self.statuses(cx))
            .child(self.events_list(cx))
    }
}
