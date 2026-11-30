//! The Cluster page: CPU and memory over time, usage against capacity, and
//! the cluster's warnings. Metrics come from Prometheus when one is found
//! (as in Freelens); otherwise from metrics-server, pod requests and limits
//! and node capacity, with history kept since the page opened.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::chart::{AreaChart, BarChart};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
#[allow(unused_imports)]
use gpui_kit::component::{
    Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

use super::widgets::{
    ALLOCATABLE_COLOR, CapacityCard, LIMITS_COLOR, REQUESTS_COLOR, Ring, USAGE_COLOR,
    capacity_card, capacity_pie, centered, fmt_bytes, fmt_bytes_prec, fmt_num, pie_default,
    section_title,
};
use super::{OverviewEvent, Watch, watch};
use crate::backend::metrics::{MetricsEvent, MetricsTarget, poll_metrics};
use crate::backend::overview::{
    ClusterSeries, LastPoints, Metric, NodeUsage, Warning, cluster_warnings, fallback_points,
};
use crate::backend::prometheus::{PromEvent, poll_cluster};
use crate::backend::store::rows::overview::{OvEvent, OvNode, OvPod};
use crate::backend::store::{RowStore, Uid};
use crate::backend::{Backend, StreamGuard, bridge};
use crate::settings::{AppSettings, MetricKind, MetricsRange, NodeRole, OverviewStyle};
use crate::ui::resource_table::{age, now};
use crate::ui::theme::{tokens, zpx};

/// The preset ranges, as Freelens offers them: (label, seconds).
const RANGES: [(&str, u32); 6] = [
    ("5 minutes", 300),
    ("30 minutes", 1800),
    ("1 hour", 3600),
    ("2 hours", 7200),
    ("4 hours", 14_400),
    ("24 hours", 86_400),
];

/// Node usage samples kept for the fallback chart: 24 h at metrics-server's
/// 15 s.
const HISTORY: usize = 5760;

const NO_METRICS: &str =
    "Metrics are not available due to missing or invalid Prometheus configuration.";

/// Where the Prometheus metrics stand.
enum Prom {
    /// Looking for Prometheus, or querying a new range.
    Pending,
    Live {
        provider: &'static str,
        series: Box<ClusterSeries>,
    },
    /// No Prometheus, or none of its queries worked: the page falls back
    /// to metrics-server.
    Unavailable(String),
}

/// Where the metrics-server node usage stands.
enum NodeMetrics {
    Pending,
    /// The latest usage per node name.
    Live(HashMap<Box<str>, NodeUsage>),
    Unavailable(String),
}

/// A sortable column of the warnings table.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WarnCol {
    Object,
    Type,
    Age,
}

pub struct ClusterOverview {
    context: String,
    nodes: RowStore<OvNode>,
    pods: RowStore<OvPod>,
    events: RowStore<OvEvent>,
    warnings: Vec<Warning>,
    prom: Prom,
    /// The running Prometheus poller and what it was started for.
    prom_watch: Option<(Task<()>, StreamGuard)>,
    prom_key: Option<(Option<String>, MetricsRange)>,
    node_metrics: NodeMetrics,
    /// (Unix seconds, control plane usage, worker usage), oldest first.
    history: VecDeque<(i64, NodeUsage, NodeUsage)>,
    sort: (WarnCol, bool),
    _metrics_watch: (Task<()>, StreamGuard),
    _watches: Vec<Watch>,
}

impl EventEmitter<OverviewEvent> for ClusterOverview {}

impl ClusterOverview {
    pub fn new(context: &str, cx: &Context<Self>) -> Self {
        let watches = vec![
            watch(
                cx,
                context,
                None,
                None,
                |s: &mut Self| &mut s.nodes,
                |s, cx| {
                    s.rewarn();
                    s.sync_prometheus(cx);
                },
            ),
            watch(
                cx,
                context,
                None,
                None,
                |s: &mut Self| &mut s.pods,
                |s, _| s.rewarn(),
            ),
            watch(
                cx,
                context,
                None,
                Some("type=Warning"),
                |s: &mut Self| &mut s.events,
                |s, _| {
                    s.rewarn();
                },
            ),
        ];
        let ctx = context.to_owned();
        let (rx, guard) = Backend::global(cx)
            .stream(move |pool| poll_metrics(pool, ctx, MetricsTarget::Nodes, None));
        let task = bridge::spawn_batched(cx, rx, |this: &mut Self, batch, _| {
            for ev in batch {
                this.on_node_metrics(ev);
            }
        });
        Self {
            context: context.to_owned(),
            nodes: RowStore::default(),
            pods: RowStore::default(),
            events: RowStore::default(),
            warnings: Vec::new(),
            prom: Prom::Pending,
            prom_watch: None,
            prom_key: None,
            node_metrics: NodeMetrics::Pending,
            history: VecDeque::new(),
            sort: (WarnCol::Object, true),
            _metrics_watch: (task, guard),
            _watches: watches,
        }
    }

    fn rewarn(&mut self) {
        let pods: HashMap<&Uid, &OvPod> = self.pods.rows().iter().collect();
        self.warnings = cluster_warnings(
            self.nodes.rows().values(),
            self.events.rows().values(),
            &pods,
        );
    }

    fn has_roles(&self) -> (bool, bool) {
        let nodes = self.nodes.rows().values();
        let master = nodes.clone().any(|n| n.master);
        let worker = nodes.into_iter().any(|n| !n.master);
        (master, worker)
    }

    /// The selected role, switched to the other when the cluster has no
    /// node of it.
    fn role(&self, cx: &App) -> NodeRole {
        let raw = AppSettings::get(cx).overview.node_role;
        match (self.has_roles(), raw) {
            ((true, false), NodeRole::Worker) => NodeRole::Master,
            ((false, true), NodeRole::Master) => NodeRole::Worker,
            _ => raw,
        }
    }

    fn role_nodes(&self, role: NodeRole) -> Vec<&OvNode> {
        let master = role == NodeRole::Master;
        self.nodes
            .rows()
            .values()
            .filter(|n| n.master == master)
            .collect()
    }

    /// The node filter of the queries: the selected role's nodes when the
    /// cluster has both roles, else none (the whole cluster).
    fn node_filter(&self, cx: &App) -> Option<String> {
        let (m, w) = self.has_roles();
        (m && w).then(|| {
            self.role_nodes(self.role(cx))
                .iter()
                .map(|n| &*n.name)
                .collect::<Vec<_>>()
                .join("|")
        })
    }

    /// (Re)start the Prometheus poller if its node filter or range changed.
    fn sync_prometheus(&mut self, cx: &Context<Self>) {
        if !self.nodes.synced() {
            return;
        }
        let range = AppSettings::get(cx).overview.range;
        let key = (self.node_filter(cx), range);
        if self.prom_key.as_ref() == Some(&key) {
            return;
        }
        // A new range shows the spinner until it is loaded; a new node set
        // keeps the latest values meanwhile.
        if self.prom_key.as_ref().is_none_or(|(_, r)| *r != range)
            && !matches!(self.prom, Prom::Unavailable(_))
        {
            self.prom = Prom::Pending;
        }
        let over = AppSettings::get(cx).prometheus.get(&self.context).cloned();
        let (ctx, nodes) = (self.context.clone(), key.0.clone());
        let (rx, guard) =
            Backend::global(cx).stream(move |pool| poll_cluster(pool, ctx, over, nodes, range));
        let task = bridge::spawn_batched(cx, rx, |this: &mut Self, batch, _| {
            if let Some(ev) = batch.into_iter().last() {
                this.prom = match ev {
                    PromEvent::Metrics { provider, series } => Prom::Live { provider, series },
                    PromEvent::Unavailable(e) => Prom::Unavailable(e),
                };
            }
        });
        self.prom_watch = Some((task, guard));
        self.prom_key = Some(key);
    }

    fn on_node_metrics(&mut self, ev: MetricsEvent) {
        match ev {
            MetricsEvent::Sample { at, usage } => {
                let master: HashMap<&str, bool> = self
                    .nodes
                    .rows()
                    .values()
                    .map(|n| (&*n.name, n.master))
                    .collect();
                let (mut m, mut w) = (NodeUsage::default(), NodeUsage::default());
                let mut latest = HashMap::new();
                for (_, name, u) in usage {
                    let nu = NodeUsage {
                        cpu_m: u64::from(u.cpu_m),
                        mem_kib: u64::from(u.mem_kib),
                    };
                    let sum = if master.get(&*name).copied().unwrap_or(false) {
                        &mut m
                    } else {
                        &mut w
                    };
                    sum.cpu_m += nu.cpu_m;
                    sum.mem_kib += nu.mem_kib;
                    latest.insert(name, nu);
                }
                self.history.push_back((at, m, w));
                while self.history.len() > HISTORY {
                    self.history.pop_front();
                }
                self.node_metrics = NodeMetrics::Live(latest);
            }
            MetricsEvent::Unavailable(e) => self.node_metrics = NodeMetrics::Unavailable(e),
            MetricsEvent::Error(_) => {}
        }
    }

    /// The latest usage of `nodes` from metrics-server.
    fn fallback_usage(&self, nodes: &[&OvNode]) -> Option<NodeUsage> {
        let NodeMetrics::Live(latest) = &self.node_metrics else {
            return None;
        };
        Some(
            nodes
                .iter()
                .filter_map(|n| latest.get(&n.name))
                .fold(NodeUsage::default(), |a, u| NodeUsage {
                    cpu_m: a.cpu_m + u.cpu_m,
                    mem_kib: a.mem_kib + u.mem_kib,
                }),
        )
    }

    /// The latest values to draw, `None` while they are loading.
    fn last_points(&self, cx: &App) -> Option<LastPoints> {
        let nodes = self.role_nodes(self.role(cx));
        match &self.prom {
            Prom::Pending => None,
            Prom::Live { series, .. } => {
                Some(LastPoints::of(series).with_pod_capacity_of(nodes.iter().copied()))
            }
            Prom::Unavailable(_) => {
                if matches!(self.node_metrics, NodeMetrics::Pending) {
                    return None;
                }
                let (m, w) = self.has_roles();
                let usage = self.fallback_usage(&nodes);
                Some(
                    fallback_points(&nodes, !(m && w), self.pods.rows().values(), usage)
                        .with_pod_capacity_of(nodes.iter().copied()),
                )
            }
        }
    }

    /// The usage series of `kind` over the selected range.
    fn usage_series(&self, kind: MetricKind, cx: &App) -> Vec<(i64, f64)> {
        let metric = match kind {
            MetricKind::Cpu => Metric::CpuUsage,
            MetricKind::Memory => Metric::MemoryUsage,
        };
        match &self.prom {
            Prom::Pending => Vec::new(),
            Prom::Live { series, .. } => series[metric.index()].clone(),
            Prom::Unavailable(_) => {
                let master = self.role(cx) == NodeRole::Master;
                let (from, to) = match AppSettings::get(cx).overview.range {
                    MetricsRange::Last(secs) => (now() - i64::from(secs), i64::MAX),
                    MetricsRange::Custom { start, end } => (start, end),
                };
                #[allow(clippy::cast_precision_loss)]
                self.history
                    .iter()
                    .filter(|(at, _, _)| (from..=to).contains(at))
                    .map(|&(at, m, w)| {
                        let u = if master { m } else { w };
                        let v = match kind {
                            MetricKind::Cpu => u.cpu_m as f64 / 1000.,
                            MetricKind::Memory => u.mem_kib as f64 * 1024.,
                        };
                        (at, v)
                    })
                    .collect()
            }
        }
    }

    fn set_role(&mut self, role: NodeRole, cx: &mut Context<Self>) {
        AppSettings::update(cx, |s| s.overview.node_role = role);
        self.sync_prometheus(cx);
        cx.notify();
    }

    fn set_metric(kind: MetricKind, cx: &mut Context<Self>) {
        AppSettings::update(cx, |s| s.overview.metric = kind);
        cx.notify();
    }

    fn set_range(&mut self, range: MetricsRange, cx: &mut Context<Self>) {
        AppSettings::update(cx, |s| s.overview.range = range);
        self.sync_prometheus(cx);
        cx.notify();
    }

    /// Ask for a custom range in a dialog.
    fn open_custom_range(window: &mut Window, cx: &mut Context<Self>) {
        let (start, end) = match AppSettings::get(cx).overview.range {
            MetricsRange::Custom { start, end } => (start, end),
            MetricsRange::Last(_) => (now() - 3600, now()),
        };
        let input = |v: i64, window: &mut Window, cx: &mut Context<Self>| {
            let text = format_local(v);
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("YYYY-MM-DDTHH:MM")
                    .default_value(text)
            })
        };
        let (start_in, end_in) = (input(start, window, cx), input(end, window, cx));
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let t = tokens(cx);
            let (s, e, weak) = (start_in.clone(), end_in.clone(), weak.clone());
            let field = |label: &'static str, input: &Entity<InputState>| {
                h_flex()
                    .gap_2()
                    .child(div().w(px(48.)).child(label))
                    .child(div().w(px(200.)).child(Input::new(input).small()))
            };
            dialog
                .title("Custom Time Range")
                .w(px(360.))
                .child(
                    v_flex()
                        .gap_3()
                        .child(field("Start:", &start_in))
                        .child(field("End:", &end_in))
                        .child(
                            div()
                                .text_size(zpx(12.))
                                .text_color(t.text_muted)
                                .child("Local time, as YYYY-MM-DDTHH:MM"),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("ok")
                                    .label("Apply")
                                    .with_variant(ButtonVariant::Primary),
                            ),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let start = s.read(cx).value().to_string();
                    let end = e.read(cx).value().to_string();
                    match validate_custom_range(&start, &end, now()) {
                        Err(msg) => {
                            window.push_notification(Notification::error(msg), cx);
                            false
                        }
                        Ok((start, end)) => {
                            weak.update(cx, |this, cx| {
                                this.set_range(MetricsRange::Custom { start, end }, cx);
                            })
                            .ok();
                            true
                        }
                    }
                })
        });
    }

    #[allow(clippy::too_many_lines)]
    fn switchers(&self, has_cpu: bool, has_mem: bool, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let settings = AppSettings::get(cx).overview;
        let role = self.role(cx);
        let (has_master, has_worker) = self.has_roles();
        let toggle = |id: &'static str, label: &'static str, on: bool, enabled: bool| {
            Button::new(id)
                .small()
                .label(label)
                .with_variant(if on {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Ghost
                })
                .disabled(!enabled)
        };
        let range_label: SharedString = match settings.range {
            MetricsRange::Last(secs) => RANGES
                .iter()
                .find(|(_, s)| *s == secs)
                .map_or("Custom", |(l, _)| l)
                .into(),
            MetricsRange::Custom { .. } => "Custom".into(),
        };
        let custom_label = match settings.range {
            MetricsRange::Custom { start, end } => Some(format!(
                "{} - {}",
                format_display(start),
                format_display(end)
            )),
            MetricsRange::Last(_) => None,
        };
        let weak = cx.entity().downgrade();
        let range = Button::new("time-range")
            .small()
            .outline()
            .label(format!("{range_label} ▾"))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (label, secs) in RANGES {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.set_range(MetricsRange::Last(secs), cx))
                            .ok();
                    }));
                }
                let weak = weak.clone();
                menu.item(
                    PopupMenuItem::new("Custom…").on_click(move |_, window, cx| {
                        weak.update(cx, |_, cx| Self::open_custom_range(window, cx))
                            .ok();
                    }),
                )
            });
        h_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .gap_1()
                    .child(
                        toggle(
                            "role-master",
                            "Control plane",
                            role == NodeRole::Master,
                            has_master,
                        )
                        .on_click(
                            cx.listener(|this, _, _, cx| this.set_role(NodeRole::Master, cx)),
                        ),
                    )
                    .child(
                        toggle(
                            "role-worker",
                            "Worker",
                            role == NodeRole::Worker,
                            has_worker,
                        )
                        .on_click(
                            cx.listener(|this, _, _, cx| this.set_role(NodeRole::Worker, cx)),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(range)
                    .when_some(custom_label, |d, l| {
                        d.child(div().text_size(zpx(12.)).text_color(t.text_muted).child(l))
                    }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .justify_end()
                    .gap_1()
                    .child(
                        toggle(
                            "metric-cpu",
                            "CPU",
                            settings.metric == MetricKind::Cpu,
                            has_cpu,
                        )
                        .on_click(cx.listener(|_, _, _, cx| Self::set_metric(MetricKind::Cpu, cx))),
                    )
                    .child(
                        toggle(
                            "metric-memory",
                            "Memory",
                            settings.metric == MetricKind::Memory,
                            has_mem,
                        )
                        .on_click(
                            cx.listener(|_, _, _, cx| Self::set_metric(MetricKind::Memory, cx)),
                        ),
                    ),
            )
    }

    /// The metric switchers and the usage chart.
    fn metrics(&self, points: Option<&LastPoints>, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let settings = AppSettings::get(cx).overview;
        let cpu = self.usage_series(MetricKind::Cpu, cx);
        let mem = self.usage_series(MetricKind::Memory, cx);
        let kind = settings.metric;
        let data = match kind {
            MetricKind::Cpu => cpu.clone(),
            MetricKind::Memory => mem.clone(),
        };
        let capacity = points.and_then(|p| {
            p.get(match kind {
                MetricKind::Cpu => Metric::CpuCapacity,
                MetricKind::Memory => Metric::MemoryCapacity,
            })
        });
        let body: AnyElement = if data.is_empty() && points.is_none() {
            centered(&t, vec!["Loading…".into()]).into_any_element()
        } else if capacity.is_none_or(|c| c == 0.) {
            no_metrics(&t, self.unavailable_reason()).into_any_element()
        } else if data.is_empty() {
            centered(&t, vec!["No data in this range yet.".into()]).into_any_element()
        } else {
            Self::chart(kind, &data, points, settings.style, cx).into_any_element()
        };
        let source = self.source_note(&t);
        v_flex()
            .gap_3()
            .child(self.switchers(!cpu.is_empty(), !mem.is_empty(), cx))
            .child(div().h(px(240.)).flex().flex_col().child(body))
            .children(source)
    }

    fn chart(
        kind: MetricKind,
        data: &[(i64, f64)],
        points: Option<&LastPoints>,
        style: OverviewStyle,
        cx: &Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let span = data.last().map_or(0, |l| l.0) - data.first().map_or(0, |f| f.0);
        let long = span > 86_400;
        let rows: Vec<(SharedString, f64)> = data
            .iter()
            .map(|&(at, v)| (format_tick(at, long).into(), v))
            .collect();
        let fmt: Rc<dyn Fn(f64) -> String> = match kind {
            MetricKind::Cpu => Rc::new(|v| format!("{v:.3}")),
            MetricKind::Memory => Rc::new(|v| if v <= 0. { "0".into() } else { fmt_bytes(v) }),
        };
        let tooltip: Rc<dyn Fn(f64) -> String> = match kind {
            MetricKind::Cpu => Rc::new(|v| format!("{v:.3}")),
            MetricKind::Memory => Rc::new(|v| fmt_bytes_prec(v, 3)),
        };
        let label = match kind {
            MetricKind::Cpu => "CPU usage",
            MetricKind::Memory => "MEMORY usage",
        };
        let ticks = rows.len() / 6 + 1;
        match style {
            OverviewStyle::Charts => {
                let color: Hsla = match kind {
                    MetricKind::Cpu => rgb(LIMITS_COLOR).into(),
                    MetricKind::Memory => rgb(USAGE_COLOR).into(),
                };
                let (f, tt) = (fmt.clone(), tooltip.clone());
                v_flex().flex_1().child(
                    BarChart::new(rows)
                        .band(|d: &(SharedString, f64)| d.0.clone())
                        .value(|d: &(SharedString, f64)| d.1)
                        .fill(move |_, _, _, _| color)
                        .tick_margin(ticks)
                        .value_tick_format(move |v| f(v))
                        .tooltip_value(move |_, v| tt(v).into())
                        .name(label)
                        .id("cluster-bars"),
                )
            }
            OverviewStyle::Cards => {
                let color: Hsla = match kind {
                    MetricKind::Cpu => t.accent,
                    MetricKind::Memory => rgb(USAGE_COLOR).into(),
                };
                let (requests, allocatable) = match kind {
                    MetricKind::Cpu => (Metric::CpuRequests, Metric::CpuAllocatableCapacity),
                    MetricKind::Memory => {
                        (Metric::MemoryRequests, Metric::MemoryAllocatableCapacity)
                    }
                };
                let requests = points.and_then(|p| p.get(requests));
                let allocatable = points.and_then(|p| p.get(allocatable));
                let max = data
                    .iter()
                    .map(|d| d.1)
                    .chain(requests)
                    .chain(allocatable)
                    .fold(0., f64::max);
                let (f, tt) = (fmt.clone(), tooltip.clone());
                let mut chart = AreaChart::new(rows)
                    .x(|d: &(SharedString, f64)| d.0.clone())
                    .y(|d: &(SharedString, f64)| d.1)
                    .stroke(color)
                    .fill(color.opacity(0.12))
                    .natural()
                    .tick_margin(ticks)
                    .y_domain(0., (max * 1.1).max(f64::MIN_POSITIVE))
                    .y_tick_format(move |v| f(v))
                    .tooltip_value(move |_, _, v| tt(v).into())
                    .name(label)
                    .id("cluster-line");
                for v in requests.into_iter().chain(allocatable) {
                    chart = chart.reference_line(v);
                }
                let swatch = |c: Hsla, dashed: bool, text: String| {
                    h_flex()
                        .gap_1()
                        .text_size(zpx(12.))
                        .child(div().text_color(c).child(if dashed { "┄┄" } else { "━━" }))
                        .child(text)
                };
                v_flex()
                    .flex_1()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_4()
                            .justify_center()
                            .child(swatch(color, false, label.into()))
                            .when_some(requests, |d, v| {
                                d.child(swatch(color, true, format!("Requests: {}", fmt(v))))
                            })
                            .when_some(allocatable, |d, v| {
                                d.child(swatch(t.text, true, format!("Allocatable: {}", fmt(v))))
                            }),
                    )
                    .child(v_flex().flex_1().child(chart))
            }
        }
    }

    /// Why Prometheus metrics are missing, for the no-metrics message.
    fn unavailable_reason(&self) -> Option<String> {
        match (&self.prom, &self.node_metrics) {
            (Prom::Unavailable(p), NodeMetrics::Unavailable(m)) => {
                Some(format!("{p}. metrics-server: {m}."))
            }
            (Prom::Unavailable(p), _) => Some(p.clone()),
            _ => None,
        }
    }

    /// Where the numbers come from, under the chart.
    fn source_note(&self, t: &crate::ui::theme::Tokens) -> Option<Div> {
        let note = match (&self.prom, &self.node_metrics) {
            (Prom::Live { provider, .. }, _) => format!("From Prometheus ({provider})"),
            (Prom::Unavailable(_), NodeMetrics::Live(_)) => {
                "From metrics-server (no Prometheus found); history since this page opened".into()
            }
            _ => return None,
        };
        Some(
            div()
                .text_size(zpx(12.))
                .text_color(t.text_muted)
                .child(note),
        )
    }

    /// CPU, memory and pods against capacity: doughnuts or cards.
    #[allow(clippy::too_many_lines)]
    fn usage(&self, points: Option<&LastPoints>, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        if self.role_nodes(self.role(cx)).is_empty() {
            return centered(&t, vec!["ⓘ".into(), "No Nodes Available.".into()]).into_any_element();
        }
        let Some(p) = points else {
            return centered(&t, vec!["Loading…".into()]).into_any_element();
        };
        let g = |m| p.get(m);
        let required = [
            Metric::CpuCapacity,
            Metric::CpuAllocatableCapacity,
            Metric::PodCapacity,
            Metric::PodAllocatableCapacity,
            Metric::MemoryCapacity,
            Metric::MemoryAllocatableCapacity,
            Metric::MemoryUsage,
            Metric::MemoryRequests,
        ];
        let capacity_ok = [
            Metric::MemoryCapacity,
            Metric::CpuCapacity,
            Metric::PodCapacity,
        ]
        .iter()
        .all(|m| g(*m).is_some_and(|v| v != 0.));
        if !capacity_ok || required.iter().any(|m| g(*m).is_none()) {
            return no_metrics(&t, self.unavailable_reason()).into_any_element();
        }
        let v = |m| g(m).unwrap_or(0.);
        match AppSettings::get(cx).overview.style {
            OverviewStyle::Cards => {
                let mut cards = Vec::new();
                if let (Some(alloc), Some(usage)) =
                    (g(Metric::CpuAllocatableCapacity), g(Metric::CpuUsage))
                {
                    cards.push(CapacityCard {
                        title: "CPU",
                        usage,
                        requests: g(Metric::CpuRequests),
                        limits: g(Metric::CpuLimits),
                        allocatable: alloc,
                        capacity: g(Metric::CpuCapacity),
                        format: |v| format!("{v:.2} cores"),
                        headline: |v| format!("{v:.2}"),
                        usage_label: "Usage",
                    });
                }
                if let (Some(alloc), Some(usage)) =
                    (g(Metric::MemoryAllocatableCapacity), g(Metric::MemoryUsage))
                {
                    cards.push(CapacityCard {
                        title: "Memory",
                        usage,
                        requests: g(Metric::MemoryRequests),
                        limits: g(Metric::MemoryLimits),
                        allocatable: alloc,
                        capacity: g(Metric::MemoryCapacity),
                        format: fmt_bytes,
                        headline: fmt_bytes,
                        usage_label: "Usage",
                    });
                }
                if let (Some(alloc), Some(usage)) =
                    (g(Metric::PodAllocatableCapacity), g(Metric::PodUsage))
                {
                    cards.push(CapacityCard {
                        title: "Pods",
                        usage,
                        requests: None,
                        limits: None,
                        allocatable: alloc,
                        capacity: g(Metric::PodCapacity),
                        format: |v| format!("{v:.0} pods"),
                        headline: |v| format!("{v:.0}"),
                        usage_label: "Running",
                    });
                }
                h_flex()
                    .flex_wrap()
                    .gap_4()
                    .items_start()
                    .children(cards.iter().map(|c| capacity_card(c, &t)))
                    .into_any_element()
            }
            OverviewStyle::Charts => {
                let (usage, requests, limits): (Hsla, Hsla, Hsla) = (
                    rgb(USAGE_COLOR).into(),
                    rgb(REQUESTS_COLOR).into(),
                    rgb(LIMITS_COLOR).into(),
                );
                let alloc_c: Hsla = rgb(ALLOCATABLE_COLOR).into();
                let empty = pie_default(&t);
                let rings = |u: Metric, r: Metric, l: Metric, of: Metric| {
                    let of = v(of);
                    [
                        Ring {
                            value: g(u),
                            of,
                            color: usage,
                            limits: false,
                        },
                        Ring {
                            value: g(r),
                            of,
                            color: requests,
                            limits: false,
                        },
                        Ring {
                            value: g(l),
                            of,
                            color: limits,
                            limits: true,
                        },
                    ]
                };
                let over = |l: Metric, a: Metric| {
                    (g(l).unwrap_or_else(|| v(a)) > v(a))
                        .then_some("Specified limits are higher than node capacity!")
                };
                let num = |m| fmt_num(g(m));
                let cpu = capacity_pie(
                    "cpu-pie",
                    "CPU",
                    &rings(
                        Metric::CpuUsage,
                        Metric::CpuRequests,
                        Metric::CpuLimits,
                        Metric::CpuAllocatableCapacity,
                    ),
                    vec![
                        (usage, format!("Usage: {}", num(Metric::CpuUsage))),
                        (requests, format!("Requests: {}", num(Metric::CpuRequests))),
                        (limits, format!("Limits: {}", num(Metric::CpuLimits))),
                        (
                            alloc_c,
                            format!(
                                "Allocatable Capacity: {}",
                                num(Metric::CpuAllocatableCapacity)
                            ),
                        ),
                        (empty, format!("Capacity: {}", num(Metric::CpuCapacity))),
                    ],
                    over(Metric::CpuLimits, Metric::CpuAllocatableCapacity),
                    &t,
                );
                let bytes = |m| g(m).map_or_else(|| "N/A".into(), fmt_bytes);
                let memory = capacity_pie(
                    "memory-pie",
                    "Memory",
                    &rings(
                        Metric::MemoryUsage,
                        Metric::MemoryRequests,
                        Metric::MemoryLimits,
                        Metric::MemoryAllocatableCapacity,
                    ),
                    vec![
                        (usage, format!("Usage: {}", bytes(Metric::MemoryUsage))),
                        (
                            requests,
                            format!("Requests: {}", bytes(Metric::MemoryRequests)),
                        ),
                        (limits, format!("Limits: {}", bytes(Metric::MemoryLimits))),
                        (
                            alloc_c,
                            format!(
                                "Allocatable Capacity: {}",
                                bytes(Metric::MemoryAllocatableCapacity)
                            ),
                        ),
                        (
                            empty,
                            format!("Capacity: {}", bytes(Metric::MemoryCapacity)),
                        ),
                    ],
                    over(Metric::MemoryLimits, Metric::MemoryAllocatableCapacity),
                    &t,
                );
                let pods_alloc = v(Metric::PodAllocatableCapacity);
                let pods = capacity_pie(
                    "pods-pie",
                    "Pods",
                    &[Ring {
                        value: g(Metric::PodUsage),
                        of: pods_alloc,
                        color: requests,
                        limits: false,
                    }],
                    vec![
                        (
                            requests,
                            format!("Usage: {}", g(Metric::PodUsage).unwrap_or(0.)),
                        ),
                        (empty, format!("Capacity: {pods_alloc}")),
                    ],
                    None,
                    &t,
                );
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(cpu)
                    .child(memory)
                    .child(pods)
                    .into_any_element()
            }
        }
    }

    fn sorted_warnings(&self) -> Vec<&Warning> {
        let mut w: Vec<&Warning> = self.warnings.iter().collect();
        let (col, asc) = self.sort;
        w.sort_by(|a, b| {
            let o = match col {
                WarnCol::Object => a.object.cmp(&b.object),
                WarnCol::Type => a.kind.cmp(b.kind),
                // Ascending age is newest first.
                WarnCol::Age => b.created.cmp(&a.created),
            };
            if asc { o } else { o.reverse() }
        });
        w
    }

    /// Freelens's cluster issues table.
    #[allow(clippy::too_many_lines)]
    fn issues(&self, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        if !self.events.synced() {
            return centered(&t, vec!["Loading…".into()]).into_any_element();
        }
        if self.warnings.is_empty() {
            return v_flex()
                .min_h(px(160.))
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .size(px(40.))
                        .rounded_full()
                        .bg(t.success.opacity(0.2))
                        .text_color(t.success)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(zpx(20.))
                        .child("✓"),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("No issues found"),
                )
                .child(
                    div()
                        .text_color(t.text_muted)
                        .child("Everything is fine in the Cluster"),
                )
                .into_any_element();
        }
        let now = now();
        let head = |label: &'static str, col: Option<WarnCol>, w: Option<f32>| {
            let arrow = col
                .filter(|c| *c == self.sort.0)
                .map(|_| if self.sort.1 { " ▲" } else { " ▼" })
                .unwrap_or_default();
            let cell = div()
                .id(label)
                .truncate()
                .when_some(w, |d, w| d.w(px(w)).flex_shrink_0())
                .when(w.is_none(), |d| d.flex_1().min_w(px(160.)))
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
        let cell = |s: String, w: Option<f32>| {
            div()
                .truncate()
                .when_some(w, |d, w| d.w(px(w)).flex_shrink_0())
                .when(w.is_none(), |d| d.flex_1().min_w(px(160.)))
                .child(s)
        };
        let rows = self
            .sorted_warnings()
            .into_iter()
            .enumerate()
            .map(|(i, w)| {
                let target = w.target.clone();
                h_flex()
                    .id(("warning", i))
                    .h(px(28.))
                    .px_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(t.separator)
                    .cursor_pointer()
                    .hover(|d| d.bg(t.island_bg_hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(OverviewEvent::Reveal(target.clone()));
                    }))
                    .child(cell(w.message.to_string(), None))
                    .child(cell(w.object.to_string(), Some(240.)))
                    .child(cell(w.kind.to_owned(), Some(80.)))
                    .child(cell(age(now, w.created), Some(60.)))
            });
        v_flex()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.warning)
                    .child(format!("⚠ Warnings: {}", self.warnings.len())),
            )
            .child(
                h_flex()
                    .h(px(28.))
                    .px_2()
                    .gap_2()
                    .text_color(t.text_muted)
                    .border_b_1()
                    .border_color(t.separator)
                    .child(head("Message", None, None))
                    .child(head("Object", Some(WarnCol::Object), Some(240.)))
                    .child(head("Type", Some(WarnCol::Type), Some(80.)))
                    .child(head("Age", Some(WarnCol::Age), Some(60.))),
            )
            .children(rows)
            .into_any_element()
    }
}

impl Render for ClusterOverview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let page = v_flex()
            .id("cluster-overview")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_6();
        if !self.nodes.synced() || !self.events.synced() {
            return page.child(centered(&t, vec!["Loading…".into()]));
        }
        let points = self.last_points(cx);
        page.child(self.metrics(points.as_ref(), cx))
            .child(self.usage(points.as_ref(), cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(section_title(&t, "Cluster issues"))
                    .child(self.issues(cx)),
            )
    }
}

/// Freelens's message for missing metrics, with the reason if known.
fn no_metrics(t: &crate::ui::theme::Tokens, reason: Option<String>) -> Div {
    let mut lines: Vec<SharedString> = vec!["ⓘ".into(), NO_METRICS.into()];
    lines.push("Set [prometheus.\"<context>\"] in ~/.orlens/settings.toml to point at it.".into());
    if let Some(r) = reason {
        lines.push(r.into());
    }
    centered(t, lines).text_size(zpx(12.))
}

/// `start`, `end` (`YYYY-MM-DDTHH:MM`, local time) as Unix seconds, with
/// Freelens's checks and messages.
fn validate_custom_range(start: &str, end: &str, now: i64) -> Result<(i64, i64), &'static str> {
    if start.trim().is_empty() {
        return Err("Start date is required");
    }
    if end.trim().is_empty() {
        return Err("End date is required");
    }
    let start = parse_local(start).ok_or("Start date is invalid")?;
    let end = parse_local(end).ok_or("End date is invalid")?;
    if start >= end {
        return Err("Start date must be before end date");
    }
    if end > now {
        return Err("End date cannot be in the future");
    }
    Ok((start, end))
}

/// `YYYY-MM-DDTHH:MM` in local time, as Unix seconds.
fn parse_local(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    let shape = b.len() == 16
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 => *c == b':',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let dt = DateTime::strptime("%Y-%m-%dT%H:%M", s).ok()?;
    Some(
        dt.to_zoned(TimeZone::system())
            .ok()?
            .timestamp()
            .as_second(),
    )
}

fn local(secs: i64) -> Option<jiff::Zoned> {
    Some(
        Timestamp::from_second(secs)
            .ok()?
            .to_zoned(TimeZone::system()),
    )
}

/// Unix seconds as `YYYY-MM-DDTHH:MM` in local time.
fn format_local(secs: i64) -> String {
    local(secs)
        .map(|z| z.strftime("%Y-%m-%dT%H:%M").to_string())
        .unwrap_or_default()
}

/// Unix seconds as `DD/MM/YYYY HH:MM` in local time.
fn format_display(secs: i64) -> String {
    local(secs)
        .map(|z| z.strftime("%d/%m/%Y %H:%M").to_string())
        .unwrap_or_default()
}

/// A chart tick: `HH:MM`, with the date for spans over a day.
fn format_tick(secs: i64, long: bool) -> String {
    let f = if long { "%d/%m %H:%M" } else { "%H:%M" };
    local(secs)
        .map(|z| z.strftime(f).to_string())
        .unwrap_or_default()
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
    use super::{ClusterOverview, Prom, format_local, parse_local, validate_custom_range};

    #[test]
    fn custom_range_validation() {
        let start = parse_local("2026-01-01T10:00").unwrap();
        let later = start + 3600;
        assert_eq!(
            validate_custom_range("", "x", later),
            Err("Start date is required")
        );
        assert_eq!(
            validate_custom_range("x", " ", later),
            Err("End date is required")
        );
        assert_eq!(
            validate_custom_range("2026-13-01T10:00", "2026-01-01T11:00", later),
            Err("Start date is invalid")
        );
        assert_eq!(
            validate_custom_range("2026-01-01T10:00", "2026-01-01T1100", later),
            Err("End date is invalid")
        );
        assert_eq!(
            validate_custom_range("2026-01-01T11:00", "2026-01-01T10:00", later),
            Err("Start date must be before end date")
        );
        assert_eq!(
            validate_custom_range("2026-01-01T10:00", "2026-01-01T12:00", later),
            Err("End date cannot be in the future")
        );
        assert_eq!(
            validate_custom_range("2026-01-01T10:00", "2026-01-01T11:00", later),
            Ok((start, later))
        );
        assert_eq!(format_local(start), "2026-01-01T10:00");
    }

    use crate::backend::testutil as cluster;
    use crate::settings::{
        AppSettings, MetricKind, MetricsRange, NodeRole, OverviewStyle, PrometheusOverride,
    };
    use crate::ui::overview::OverviewPage;
    use crate::ui::testutil::{settle, shell_on_pod};

    // The scenario is a plain fn: `#[gpui::test]` overflows rustc's stack on
    // long bodies.
    #[gpui::test]
    async fn cluster_page_charts_metrics_from_a_prometheus(cx: &mut gpui::TestAppContext) {
        show_cluster_page(cx).await;
    }

    async fn show_cluster_page(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, _uid)) =
            shell_on_pod(cx, "cluster-page", "cluster-pod", "sleep 3600").await
        else {
            return;
        };
        let client = cluster::block_on(cluster::client()).unwrap();
        cluster::block_on(cluster::fake_prometheus(&client));
        vcx.update(|_, cx| {
            AppSettings::set(cx, |s| {
                s.prometheus.insert(
                    cluster::CONTEXT.to_owned(),
                    PrometheusOverride {
                        provider: None,
                        service: None,
                        prefix: "/cgi-bin".into(),
                        https: false,
                    },
                );
            });
        });
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.select_nav("Cluster".into(), "Cluster".into(), window, cx);
        });
        settle(&mut vcx, 8000).await;

        let page = app.read_with(&vcx, |shell, _| match &shell.overview {
            Some(OverviewPage::Cluster(p)) => p.clone(),
            _ => panic!("the Cluster page is open"),
        });
        page.read_with(&vcx, |p, _| assert!(matches!(p.prom, Prom::Live { .. })));
        for role in [NodeRole::Master, NodeRole::Worker] {
            page.update(&mut vcx, |p, cx| p.set_role(role, cx));
            settle(&mut vcx, 1500).await;
        }
        for kind in [MetricKind::Memory, MetricKind::Cpu] {
            page.update(&mut vcx, |_, cx| ClusterOverview::set_metric(kind, cx));
            settle(&mut vcx, 300).await;
        }
        for range in [
            MetricsRange::Last(900),
            MetricsRange::Custom {
                start: 1_000,
                end: 5_000,
            },
            MetricsRange::Last(3600),
        ] {
            page.update(&mut vcx, |p, cx| p.set_range(range, cx));
            settle(&mut vcx, 1500).await;
        }
        page.update_in(&mut vcx, |_, window, cx| {
            ClusterOverview::open_custom_range(window, cx)
        });
        settle(&mut vcx, 500).await;
        vcx.simulate_keystrokes("escape");

        // The other overview style: cards instead of charts.
        vcx.update(|_, cx| AppSettings::set(cx, |s| s.overview.style = OverviewStyle::Cards));
        for nav in ["Overview", "Cluster"] {
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.select_nav(nav.into(), nav.into(), window, cx);
            });
            settle(&mut vcx, 6000).await;
        }
    }
}
