use gpui_kit::assets::IconName;
use gpui_kit::base::SelectableText;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::chart::AreaChart;
use gpui_kit::component::menu::ContextMenuExt as _;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use k8s_openapi::jiff::Timestamp;

use super::overview::fmt_bytes;
use super::resource_table::metrics::{self, MetricsStatus, UsageCol, fmt_cpu, fmt_mem};
use super::resource_table::{
    Data, Extra, ResourceView, UsageView, age, duration, now, status_color,
};
use super::theme::Tokens;
use super::volume_usage::{VolumeStatus, VolumeUsageState};
use super::{
    island::island,
    theme::{tokens, zpx},
};
use crate::app::{AppShell, FullObject};
use crate::backend::metrics::Usage;
use crate::backend::store::details::{Condition, Container, EventInfo, ObjectDetails};
use crate::backend::store::{Uid, demo};
use crate::backend::volumes::VolumeUsage;
use crate::ui::guard;
use crate::ui::node_shells;

/// What a masked Secret value shows.
const MASK: &str = "••••••";

/// A data value as shown: masked for an unrevealed Secret.
const fn shown_value<'a>(data: &Data, value: &'a str, reveal: bool) -> &'a str {
    if data.secret && !reveal { MASK } else { value }
}

thread_local! {
    /// Ids handed to selectable runs during the current render.
    static TEXT_IDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Text the user can select and copy. Ids count up in render order, so they
/// are the same from frame to frame.
fn sel(s: impl Into<SharedString>) -> SelectableText {
    let n = TEXT_IDS.with(|c| {
        let n = c.get();
        c.set(n + 1);
        n
    });
    SelectableText::new(("details-text", n), s)
}

/// Details drawer for the selected row; `None` if the row is gone.
pub fn render(shell: &AppShell, uid: &Uid, cx: &Context<AppShell>) -> Option<Div> {
    TEXT_IDS.with(|c| c.set(0));
    let t = tokens(cx);
    let (name, fields) = shell.view.details(uid, cx)?;
    let is_pod = matches!(shell.view, ResourceView::Pods(_));
    let field = |k: SharedString, v: SharedString| {
        let el = if k == "Node" && v != "-" && is_pod {
            let node = v.clone();
            div()
                .id("node-link")
                .cursor_pointer()
                .text_color(t.accent)
                .hover(Styled::underline)
                .child(sel(v))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.reveal_node(&node, window, cx);
                }))
                .into_any_element()
        } else if k == "Status" || k == "Type" {
            div()
                .text_color(status_color(&t, &v))
                .child(sel(v))
                .into_any_element()
        } else {
            sel(v).into_any_element()
        };
        kv(&t, k, el)
    };
    let usage = shell.view.usage(uid, cx).map(|u| usage_section(&t, &u));
    let writable = !guard::is_read_only(shell.active_context.as_deref(), cx);
    let namespace = shell.view.namespace(uid, cx).unwrap_or_default();
    let toolbar = actions(shell, uid, &name, &namespace, writable, cx);
    let title = qualified_name(&namespace, &name);
    let volumes = shell
        .volume_usage
        .as_ref()
        .map(|v| volume_section(&t, v, &namespace, cx));
    let lazy = match &shell.full_object {
        FullObject::Loading if demo::demo_pods().is_some() => {
            muted(&t, "Full object not available in demo mode.").pt_3()
        }
        FullObject::Loading => muted(&t, "Loading…").pt_3(),
        FullObject::Error(e) => div().pt_3().text_color(t.danger).child(e.clone()),
        FullObject::Loaded(e) => loaded(uid, e, shell.reveal_secret, writable, cx),
    };

    Some(
        island(cx)
            .child(
                h_flex()
                    .h(px(40.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(t.separator)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(sel(title)),
                    )
                    .child(
                        Button::new("close-details")
                            .small()
                            .ghost()
                            .label("✕")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_selection(window, cx);
                            })),
                    ),
            )
            .child(toolbar)
            .child(
                v_flex()
                    .id("details-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .children(fields.into_iter().map(|(k, v)| field(k, v)))
                    .children(usage)
                    .children(volumes)
                    .child(lazy),
            ),
    )
}

/// `namespace/name`, or just `name` for a cluster-scoped object.
fn qualified_name(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_owned()
    } else {
        format!("{namespace}/{name}")
    }
}

/// Shell for pod or node `uid`; a node's opens its default pod, and has a
/// right-click menu picking another.
fn shell_button(pod: bool, uid: &Uid, cx: &Context<AppShell>) -> AnyElement {
    let shell_uid = uid.clone();
    let button = Button::new("open-shell")
        .small()
        .ghost()
        .icon(Icon::new(IconName::SquareTerminal))
        .label("Shell")
        .tooltip(if pod {
            "Open a shell in the pod in a new tab"
        } else {
            "Open a shell on the node in a new tab (in a pod, or with a \
             command of yours); right-click to pick which"
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            if pod {
                this.open_shell(&shell_uid, None, window, cx);
            } else {
                this.open_node_shell(&shell_uid, None, window, cx);
            }
        }));
    if pod {
        return button.into_any_element();
    }
    let (weak, uid) = (cx.entity().downgrade(), uid.clone());
    div()
        .id("open-shell-menu")
        .context_menu(move |menu, _, cx| {
            let (pick_shell, uid) = (weak.clone(), uid.clone());
            node_shells::menu_items(
                menu,
                &weak,
                move |choice, window, cx| {
                    pick_shell
                        .update(cx, |this, cx| {
                            this.open_node_shell(&uid, Some(choice), window, cx);
                        })
                        .ok();
                },
                cx,
            )
        })
        .child(button)
        .into_any_element()
}

/// Actions on the drawer's object: Logs for a pod, Shell for a pod or node,
/// then Edit and Copy YAML once the full object is loaded, and always Copy
/// name (and Copy namespace/name for namespaced kinds). Shell and Edit only
/// when `writable`.
fn actions(
    shell: &AppShell,
    uid: &Uid,
    name: &SharedString,
    namespace: &str,
    writable: bool,
    cx: &Context<AppShell>,
) -> Div {
    let t = tokens(cx);
    let pod = matches!(shell.view, ResourceView::Pods(_));
    let node = matches!(shell.view, ResourceView::Nodes(_));
    let loaded = matches!(shell.full_object, FullObject::Loaded(_));
    let logs = pod;
    let open_shell = (pod || node) && writable;
    let edit = loaded && writable;
    let logs_uid = uid.clone();
    let copy_name = name.to_string();
    let copy_qualified = (!namespace.is_empty()).then(|| format!("{namespace}/{name}"));
    h_flex()
        .flex_shrink_0()
        .flex_wrap()
        .gap_1()
        .px_2()
        .py_1()
        .border_b_1()
        .border_color(t.separator)
        .when(logs, |r| {
            r.child(
                Button::new("pod-logs")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::ScrollText))
                    .label("Logs")
                    .tooltip("Stream the pod's logs in a new tab")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_logs(&logs_uid, None, false, window, cx);
                    })),
            )
        })
        .when(open_shell, |r| r.child(shell_button(pod, uid, cx)))
        .when(edit, |r| {
            r.child(
                Button::new("edit-yaml")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::SquarePen))
                    .label("Edit")
                    .tooltip("Edit the YAML in a new tab")
                    .on_click(cx.listener(|this, _, window, cx| this.yaml_edit(window, cx))),
            )
        })
        .when(loaded, |r| {
            r.child(
                Button::new("copy-yaml")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::Copy))
                    .label("Copy YAML")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let yaml = this.yaml.editor.read(cx).value();
                        cx.write_to_clipboard(ClipboardItem::new_string(yaml.to_string()));
                    })),
            )
        })
        .child(
            Button::new("copy-name")
                .small()
                .ghost()
                .icon(Icon::new(IconName::Copy))
                .label("Copy name")
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_name.clone()));
                }),
        )
        .when_some(copy_qualified, |r, qualified| {
            r.child(
                Button::new("copy-namespaced-name")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::Copy))
                    .label("Copy namespace/name")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(qualified.clone()));
                    }),
            )
        })
}

/// Sections read from the fetched object.
/// `writable`: whether to offer container shells (not in read-only
/// contexts).
fn loaded(uid: &Uid, e: &Extra, reveal: bool, writable: bool, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let d = &e.details;
    let now = now();
    v_flex()
        .child(section(&t, "Metadata", metadata(&t, d, now)))
        .child(section(&t, "Labels", pairs(&t, &d.labels, "=")))
        .when(!d.annotations.is_empty(), |s| {
            s.child(section(&t, "Annotations", annotations(&t, d)))
        })
        .when(!d.owners.is_empty(), |s| {
            s.child(section(
                &t,
                "Owners",
                v_flex().children(d.owners.iter().map(|o| {
                    h_flex()
                        .gap_1()
                        .child(div().text_color(t.text_muted).child(sel(o.kind.clone())))
                        .child(div().flex_1().min_w_0().child(sel(o.name.clone())))
                        .when(o.controller, |r| r.child(muted(&t, "controller")))
                })),
            ))
        })
        .when(!d.conditions.is_empty(), |s| {
            s.child(section(
                &t,
                "Conditions",
                v_flex().children(d.conditions.iter().map(|c| condition(&t, c, now))),
            ))
        })
        .children(
            d.sections
                .iter()
                .map(|s| section(&t, s.title.clone(), rows(&t, &s.rows))),
        )
        .when(!d.containers.is_empty(), |s| {
            s.child(section(
                &t,
                "Containers",
                v_flex().gap_2().children(
                    d.containers
                        .iter()
                        .enumerate()
                        .map(|(ix, c)| container(&t, uid, ix, c, writable, cx)),
                ),
            ))
        })
        .children(e.data.as_ref().map(|data| data_section(data, reveal, cx)))
        .child(section(&t, "Events", events(&t, &e.events, now)))
}

/// CPU and memory of a pod or node: the latest values and charts of the
/// kept samples, or why there are none.
fn usage_section(t: &Tokens, u: &UsageView) -> Div {
    let body = match &u.status {
        MetricsStatus::Pending => muted(t, "Waiting for metrics…"),
        MetricsStatus::Unavailable(msg) => muted(t, format!("Metrics unavailable: {msg}")),
        MetricsStatus::Live if u.samples.is_empty() => muted(t, "No metrics for this object yet."),
        MetricsStatus::Live => v_flex()
            .gap_2()
            .child(usage_chart(t, UsageCol::Cpu, u))
            .child(usage_chart(t, UsageCol::Mem, u)),
    };
    let body = body.when_some(u.error.as_ref(), |d, e| {
        d.child(
            div()
                .text_size(zpx(12.))
                .text_color(t.warning)
                .child(sel(format!("Last poll failed: {e}"))),
        )
    });
    section(t, "Usage", body)
}

/// One usage value over the kept samples, with the latest value above it.
fn usage_chart(t: &Tokens, col: UsageCol, u: &UsageView) -> Div {
    let (label, value): (&'static str, fn(Usage) -> u32) = match col {
        UsageCol::Cpu => ("CPU", |x| x.cpu_m),
        UsageCol::Mem => ("Memory", |x| x.mem_kib),
    };
    let current = u
        .samples
        .last()
        .map_or_default(|&(_, x)| metrics::amount(x, col, u.allocatable));
    let max = u.samples.iter().map(|&(_, x)| value(x)).max().unwrap_or(0);
    let points: Vec<(i64, f64, u32)> = u
        .samples
        .iter()
        .map(|&(at, x)| (at, f64::from(value(x)), value(x)))
        .collect();
    let chart = spark(
        label,
        label,
        &points,
        f64::from(max).max(1.) * 1.2,
        t.accent,
        move |&v| match col {
            UsageCol::Cpu => fmt_cpu(v),
            UsageCol::Mem => fmt_mem(v),
        },
    );
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().text_color(t.text_muted).child(label))
                .child(div().child(current)),
        )
        .children(chart)
}

/// A small area chart of `points` (Unix second, plotted value, raw value),
/// labelled by age against the newest point, from 0 to `y_max`; `tip`
/// formats a raw value for the tooltip. `None` below two points.
fn spark<V: Clone + 'static>(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    points: &[(i64, f64, V)],
    y_max: f64,
    color: Hsla,
    tip: impl Fn(&V) -> String + 'static,
) -> Option<Div> {
    if points.len() < 2 {
        return None;
    }
    let latest = points.last().map_or(0, |p| p.0);
    let data: Vec<(SharedString, f64, V)> = points
        .iter()
        .map(|(at, y, raw)| {
            let ago = latest - at;
            let label = if ago == 0 {
                "now".to_owned()
            } else {
                format!("-{}", duration(ago))
            };
            (label.into(), *y, raw.clone())
        })
        .collect();
    Some(
        div().h(px(56.)).child(
            AreaChart::new(data)
                .x(|d: &(SharedString, f64, V)| d.0.clone())
                .y(|d: &(SharedString, f64, V)| d.1)
                .stroke(color)
                .fill(color.opacity(0.2))
                .linear()
                .x_axis(false)
                .grid(false)
                .y_domain(0., y_max)
                .tooltip_value(move |d: &(SharedString, f64, V), _, _| tip(&d.2).into())
                .name(name)
                .id(id),
        ),
    )
}

/// Fill level from which a claim's usage shows as a warning.
const VOLUME_WARN: f64 = 0.9;

/// Usage of the claims behind a PVC or pod: why there is none, then for
/// each claim its latest used and total bytes (and inodes) and a chart of
/// the kept samples. In a pod's drawer claim names open their PVC.
fn volume_section(
    t: &Tokens,
    v: &VolumeUsageState,
    namespace: &str,
    cx: &Context<AppShell>,
) -> Div {
    let note = match &v.status {
        VolumeStatus::Pending => Some("Waiting for volume stats…".to_owned()),
        VolumeStatus::Live => None,
        VolumeStatus::NotMounted(why) => Some(why.clone()),
        VolumeStatus::Unavailable(why) => Some(format!("Volume stats unavailable: {why}")),
    };
    let live = v.status == VolumeStatus::Live;
    let body = v_flex()
        .gap_2()
        .children(note.map(|n| muted(t, n)))
        .children(
            v.claims
                .iter()
                .enumerate()
                .map(|(ix, claim)| volume_claim(t, v, ix, claim, namespace, live, cx)),
        )
        .when_some(v.error.as_ref(), |d, e| {
            d.child(
                div()
                    .text_size(zpx(12.))
                    .text_color(t.warning)
                    .child(sel(format!("Last poll failed: {e}"))),
            )
        });
    section(t, "Volume usage", body)
}

/// `1.2GiB / 10.0GiB (12%)`; the capacity part only when known.
fn volume_value(u: &VolumeUsage) -> String {
    #[allow(clippy::cast_precision_loss)]
    let (used, cap) = (u.used as f64, u.capacity as f64);
    u.fraction().map_or_else(
        || fmt_bytes(used),
        |f| {
            format!(
                "{} / {} ({:.0}%)",
                fmt_bytes(used),
                fmt_bytes(cap),
                f * 100.
            )
        },
    )
}

/// One claim of [`volume_section`]. `live`: whether the kubelet answers,
/// so a claim it left out has no stats.
fn volume_claim(
    t: &Tokens,
    v: &VolumeUsageState,
    ix: usize,
    claim: &str,
    namespace: &str,
    live: bool,
    cx: &Context<AppShell>,
) -> Div {
    let series = v.series(claim);
    let current = v.current(claim);
    // The kubelet's latest value, else the newest backfilled one.
    let shown = current.or_else(|| series.last().map(|&(_, u)| u));
    let full = shown
        .and_then(|u| u.fraction())
        .is_some_and(|f| f >= VOLUME_WARN);
    let color = if full { t.warning } else { t.accent };
    let name = if v.links {
        let (ns, c) = (namespace.to_owned(), claim.to_owned());
        div()
            .id(("pvc-link", ix))
            .flex_1()
            .min_w_0()
            .cursor_pointer()
            .text_color(t.accent)
            .hover(Styled::underline)
            .child(sel(claim.to_owned()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.reveal_pvc(&ns, &c, window, cx);
            }))
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_color(t.text_muted)
            .child("Used")
            .into_any_element()
    };
    let value = div()
        .when(full, |d| d.text_color(t.warning))
        .child(shown.as_ref().map_or_else(|| "-".to_owned(), volume_value));
    let inodes = current.and_then(|u| Some((u.inodes_used?, u.inodes?)));
    let cap = series
        .iter()
        .map(|&(_, u)| u.capacity.max(u.used))
        .max()
        .unwrap_or(0);
    #[allow(clippy::cast_precision_loss)]
    let points: Vec<(i64, f64, u64)> = series
        .iter()
        .map(|&(at, u)| (at, u.used as f64, u.used))
        .collect();
    #[allow(clippy::cast_precision_loss)]
    let chart = spark(
        SharedString::from(format!("volume-{claim}")),
        claim.to_owned(),
        &points,
        (cap as f64).max(1.),
        color,
        |&b| {
            #[allow(clippy::cast_precision_loss)]
            fmt_bytes(b as f64)
        },
    );
    v_flex()
        .gap_1()
        .child(h_flex().gap_2().child(name).child(value))
        .when_some(inodes, |d, (used, total)| {
            d.child(muted(t, format!("Inodes {used} / {total}")).text_size(zpx(12.)))
        })
        .when(live && current.is_none(), |d| {
            d.child(muted(t, "The kubelet reports no stats for this volume (it does not measure hostPath volumes, such as local-path makes by default).").text_size(zpx(12.)))
        })
        .children(chart)
}

fn section(t: &Tokens, title: impl Into<SharedString>, body: impl IntoElement) -> Div {
    v_flex()
        .pt_3()
        .gap_1()
        .child(
            div()
                .text_color(t.text_muted)
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .child(body)
}

fn muted(t: &Tokens, s: impl Into<SharedString>) -> Div {
    div().text_color(t.text_muted).child(s.into())
}

/// One key/value line with a fixed key column; a long value wraps.
fn kv(t: &Tokens, k: impl Into<SharedString>, v: impl IntoElement) -> Div {
    h_flex()
        .py_1()
        .border_b_1()
        .border_color(t.separator)
        .items_start()
        .child(
            div()
                .w(px(110.))
                .flex_shrink_0()
                .text_color(t.text_muted)
                .child(sel(k)),
        )
        .child(div().flex_1().min_w_0().child(v))
}

/// `kv` with a plain text value.
fn kv_text(t: &Tokens, k: impl Into<SharedString>, v: impl Into<SharedString>) -> Div {
    kv(t, k, sel(v))
}

/// `3d (2026-11-14T10:00:00Z)`; `-` if unknown.
fn when(now: i64, secs: i64) -> String {
    match Timestamp::from_second(secs) {
        Ok(ts) if secs != 0 => format!("{} ({ts})", age(now, secs)),
        _ => "-".into(),
    }
}

fn metadata(t: &Tokens, d: &ObjectDetails, now: i64) -> Div {
    v_flex()
        .child(kv_text(t, "Created", when(now, d.created)))
        .child(kv_text(t, "UID", d.uid.clone()))
        .child(kv_text(t, "Resource ver.", d.resource_version.clone()))
        .when_some(d.generation, |s, g| {
            s.child(kv_text(t, "Generation", g.to_string()))
        })
        .when(!d.finalizers.is_empty(), |s| {
            s.child(kv_text(t, "Finalizers", d.finalizers.join(", ")))
        })
}

/// `k=v` lines in mono, or "none".
fn pairs(t: &Tokens, pairs: &[(String, String)], sep: &str) -> Div {
    if pairs.is_empty() {
        return muted(t, "none");
    }
    v_flex()
        .font_family(t.font_mono)
        .text_size(zpx(12.))
        .children(
            pairs
                .iter()
                .map(|(k, v)| div().child(sel(format!("{k}{sep}{v}")))),
        )
}

/// Key above value, the value wrapped: for kind-specific sections whose
/// values are long (listeners, route rules).
fn rows(t: &Tokens, rows: &[(String, String)]) -> Div {
    v_flex()
        .gap_1()
        .text_size(zpx(12.))
        .children(rows.iter().map(|(k, v)| {
            v_flex()
                .child(
                    div()
                        .font_family(t.font_mono)
                        .text_color(t.text_muted)
                        .child(sel(k.clone())),
                )
                .child(div().pl_2().child(sel(v.clone())))
        }))
}

fn annotations(t: &Tokens, d: &ObjectDetails) -> Div {
    v_flex()
        .gap_1()
        .font_family(t.font_mono)
        .text_size(zpx(12.))
        .children(d.annotations.iter().map(|(k, v)| {
            v_flex()
                .child(div().text_color(t.text_muted).child(sel(k.clone())))
                .child(div().pl_2().child(sel(v.clone())))
        }))
}

/// Whether a condition is healthy: `None` if its status is unknown. Some
/// types are bad when `True` (`MemoryPressure`, `ReplicaFailure`, …).
fn condition_ok(kind: &str, status: &str) -> Option<bool> {
    let negative = kind.ends_with("Pressure")
        || matches!(
            kind,
            "NetworkUnavailable" | "ReplicaFailure" | "Failed" | "Stalled" | "Degraded"
        );
    match status {
        "True" => Some(!negative),
        "False" => Some(negative),
        _ => None,
    }
}

fn condition(t: &Tokens, c: &Condition, now: i64) -> Div {
    let color = match condition_ok(&c.kind, &c.status) {
        Some(true) => t.success,
        Some(false) => t.danger,
        None => t.warning,
    };
    v_flex()
        .py_1()
        .border_b_1()
        .border_color(t.separator)
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().min_w_0().child(sel(c.kind.clone())))
                .child(div().text_color(color).child(sel(c.status.clone())))
                .when(c.last_transition != 0, |r| {
                    r.child(muted(t, age(now, c.last_transition)))
                }),
        )
        .when(!c.reason.is_empty(), |s| {
            s.child(div().text_color(t.text_muted).child(sel(c.reason.clone())))
        })
        .when(!c.message.is_empty(), |s| {
            s.child(div().text_size(zpx(12.)).child(sel(c.message.clone())))
        })
}

fn container(
    t: &Tokens,
    uid: &Uid,
    ix: usize,
    c: &Container,
    writable: bool,
    cx: &Context<AppShell>,
) -> Div {
    let logs = |previous: bool| {
        let (uid, name) = (uid.clone(), c.name.clone());
        Button::new(("container-logs", ix * 2 + usize::from(previous)))
            .xsmall()
            .ghost()
            .label(if previous { "Previous" } else { "Logs" })
            .tooltip(if previous {
                "Logs of the container's previous instance"
            } else {
                "Stream the container's logs in the dock"
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_logs(&uid, Some(name.clone()), previous, window, cx);
            }))
    };
    let shell = {
        let (uid, name) = (uid.clone(), c.name.clone());
        Button::new(("container-shell", ix))
            .xsmall()
            .ghost()
            .label("Shell")
            .tooltip("Open a shell in the container in the dock")
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_shell(&uid, Some(name.clone()), window, cx);
            }))
    };
    let running = writable && c.state.starts_with("Running");
    let color = if c.ready || c.state.starts_with("Terminated: Completed") {
        if c.ready { t.success } else { t.text_muted }
    } else if c.state.starts_with("Running") || c.state.is_empty() {
        t.warning
    } else {
        t.danger
    };
    v_flex()
        .child(
            h_flex()
                .gap_2()
                .child(div().size(px(8.)).rounded_full().bg(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(sel(c.name.clone())),
                )
                .when(c.init, |r| r.child(muted(t, "init")))
                .when(c.restarts > 0, |r| {
                    r.child(
                        div()
                            .text_color(t.warning)
                            .child(format!("{} restarts", c.restarts)),
                    )
                })
                .when(c.restarts > 0, |r| r.child(logs(true)))
                .child(logs(false))
                .when(running, |r| r.child(shell)),
        )
        .child(
            div()
                .pl_4()
                .min_w_0()
                .font_family(t.font_mono)
                .text_size(zpx(12.))
                .text_color(t.text_muted)
                .child(sel(c.image.clone())),
        )
        .when(!c.state.is_empty(), |s| {
            s.child(div().pl_4().child(sel(c.state.clone())))
        })
}

fn events(t: &Tokens, events: &Result<Vec<EventInfo>, String>, now: i64) -> Div {
    match events {
        Err(e) => div().text_color(t.danger).child(e.clone()),
        Ok(list) if list.is_empty() => muted(t, "none"),
        Ok(list) => v_flex().children(list.iter().map(|e| {
            v_flex()
                .py_1()
                .border_b_1()
                .border_color(t.separator)
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_color(status_color(t, &e.kind))
                                .child(e.kind.clone()),
                        )
                        .child(div().flex_1().min_w_0().child(sel(e.reason.clone())))
                        .when(e.count > 1, |r| r.child(muted(t, format!("×{}", e.count))))
                        .child(muted(t, age(now, e.last_seen))),
                )
                .child(div().text_size(zpx(12.)).child(sel(e.message.clone())))
        })),
    }
}

/// Config map or secret keys and values; Secret values stay masked until
/// the user reveals them.
fn data_section(data: &Data, reveal: bool, cx: &Context<AppShell>) -> Div {
    let t = tokens(cx);
    let header = h_flex()
        .gap_2()
        .child(
            div()
                .flex_1()
                .text_color(t.text_muted)
                .font_weight(FontWeight::SEMIBOLD)
                .child("Data"),
        )
        .when(data.secret && !data.entries.is_empty(), |d| {
            d.child(
                Button::new("reveal-secret")
                    .xsmall()
                    .ghost()
                    .label(if reveal { "Hide values" } else { "Show values" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reveal_secret = !this.reveal_secret;
                        cx.notify();
                    })),
            )
        });
    let body = if data.entries.is_empty() {
        muted(&t, "none")
    } else {
        v_flex()
            .gap_1()
            .font_family(t.font_mono)
            .text_size(zpx(12.))
            .children(data.entries.iter().enumerate().map(|(i, (k, v))| {
                let value = v.clone();
                v_flex()
                    .child(div().text_color(t.text_muted).child(sel(k.clone())))
                    .child(
                        h_flex()
                            .pl_2()
                            .gap_1()
                            .items_start()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(sel(shown_value(data, v, reveal).to_owned())),
                            )
                            .when(data.secret, |r| {
                                r.child(
                                    Button::new(("copy-secret", i))
                                        .xsmall()
                                        .ghost()
                                        .icon(Icon::new(IconName::Copy))
                                        .tooltip("Copy value")
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                value.clone(),
                                            ));
                                        })),
                                )
                            }),
                    )
            }))
    };
    v_flex().pt_3().gap_1().child(header).child(body)
}

#[cfg(test)]
mod tests {
    use super::{Data, MASK, condition_ok, qualified_name, shown_value};

    #[test]
    fn title_is_namespace_slash_name() {
        assert_eq!(qualified_name("default", "web-0"), "default/web-0");
        assert_eq!(qualified_name("", "node-1"), "node-1");
    }

    #[test]
    fn secret_values_are_masked_until_revealed() {
        let secret = Data {
            secret: true,
            entries: Vec::new(),
        };
        assert_eq!(shown_value(&secret, "hunter2", false), MASK);
        assert_eq!(shown_value(&secret, "hunter2", true), "hunter2");
        let cm = Data::default();
        assert_eq!(shown_value(&cm, "v", false), "v");
    }

    #[test]
    fn condition_polarity() {
        assert_eq!(condition_ok("Ready", "True"), Some(true));
        assert_eq!(condition_ok("Ready", "False"), Some(false));
        assert_eq!(condition_ok("MemoryPressure", "False"), Some(true));
        assert_eq!(condition_ok("ReplicaFailure", "True"), Some(false));
        assert_eq!(condition_ok("Ready", "Unknown"), None);
    }
}
