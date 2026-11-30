//! Pieces both overview pages draw, in Freelens's two styles: doughnut
//! charts with legends, and cards with bars.

use gpui_kit::component::chart::PieChart;
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::overview::{CARD_ORDER, Counts, Status, StatusColor, Tone};
use crate::ui::theme::{Tokens, zpx};

/// Freelens's capacity colors: usage, requests, limits, allocatable.
pub const USAGE_COLOR: u32 = 0x00c9_3dce;
pub const REQUESTS_COLOR: u32 = 0x004c_af50;
pub const LIMITS_COLOR: u32 = 0x0000_a7a0;
pub const ALLOCATABLE_COLOR: u32 = 0x0003_2b4d;

/// The color of an empty part of a pie.
pub const fn pie_default(t: &Tokens) -> Hsla {
    t.island_bg_hover
}

/// The theme color of `s`.
pub fn status_color(t: &Tokens, s: Status) -> Hsla {
    match s.color() {
        StatusColor::Ok => t.success,
        StatusColor::Warning => t.warning,
        StatusColor::Error => t.danger,
        StatusColor::Success => rgb(0x0038_8e3c).into(),
        StatusColor::Terminated => t.text_muted,
        StatusColor::Vague => t.text_muted.opacity(0.5),
    }
}

/// Freelens's `bytesToUnits`: `7.7GiB`, or `N/A`.
pub fn fmt_bytes(bytes: f64) -> String {
    fmt_bytes_prec(bytes, 1)
}

pub fn fmt_bytes_prec(bytes: f64, precision: usize) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if !bytes.is_finite() || bytes <= 0. {
        return "N/A".into();
    }
    let mut v = bytes;
    let mut i = 0;
    while v >= 1024. && i + 1 < UNITS.len() {
        v /= 1024.;
        i += 1;
    }
    format!("{v:.precision$}{}", UNITS[i])
}

/// A number with two decimals, or `N/A`.
pub fn fmt_num(v: Option<f64>) -> String {
    v.map_or_else(|| "N/A".into(), |v| format!("{v:.2}"))
}

/// A whole percentage of `total`, or `—`.
pub fn percent(v: f64, total: f64) -> String {
    if total > 0. {
        format!("{:.0}%", v / total * 100.)
    } else {
        "—".into()
    }
}

fn dot(color: Hsla) -> Div {
    div().size(px(8.)).flex_shrink_0().rounded_full().bg(color)
}

/// A legend line: colored dot and text.
pub fn legend_row(color: Hsla, text: impl Into<SharedString>) -> Div {
    h_flex()
        .gap_2()
        .text_size(zpx(12.))
        .child(dot(color))
        .child(div().truncate().child(text.into()))
}

/// A doughnut of the statuses with items, or a grey ring when there are
/// none, with a `Running: 3` legend.
pub fn status_pie(id: impl Into<ElementId>, counts: &Counts, t: &Tokens) -> Div {
    let shown: Vec<(Status, u32)> = counts.iter().copied().filter(|(_, n)| *n > 0).collect();
    let t2 = *t;
    let chart = if shown.is_empty() {
        let empty = pie_default(t);
        PieChart::new([1u32])
            .value(|n: &u32| f32::from(u16::try_from(*n).unwrap_or(u16::MAX)))
            .color(move |_: &u32| empty)
            .inner_radius_ratio(0.6)
            .interactive(false)
            .id(id)
            .into_any_element()
    } else {
        PieChart::new(shown.clone())
            .value(|d: &(Status, u32)| count_f32(d.1))
            .color(move |d: &(Status, u32)| status_color(&t2, d.0))
            .inner_radius_ratio(0.6)
            .tooltip_name(|d: &(Status, u32)| d.0.label().into())
            .tooltip_value(|_, _, pct| format!("{:.0}%", pct * 100.).into())
            .id(id)
            .into_any_element()
    };
    v_flex()
        .items_center()
        .gap_2()
        .child(div().size(px(120.)).child(chart))
        .child(
            v_flex().gap_1().children(
                shown
                    .iter()
                    .map(|&(s, n)| legend_row(status_color(t, s), format!("{}: {n}", s.label()))),
            ),
        )
}

#[allow(clippy::cast_precision_loss)]
const fn count_f32(n: u32) -> f32 {
    n as f32
}

/// Freelens's status card: total, share healthy, failing count, a bar of
/// the statuses from healthy to failing, and a legend with percentages.
#[allow(clippy::too_many_lines)]
pub fn status_card(
    id: impl Into<ElementId>,
    title: SharedString,
    counts: &Counts,
    t: &Tokens,
) -> Stateful<Div> {
    let statuses: Vec<(Status, u32)> = CARD_ORDER
        .iter()
        .filter_map(|s| {
            let n: u32 = counts.iter().filter(|(c, _)| c == s).map(|(_, n)| n).sum();
            (n > 0).then_some((*s, n))
        })
        .collect();
    let counted: u32 = statuses.iter().map(|(_, n)| n).sum();
    let tone = |want: Tone| -> u32 {
        statuses
            .iter()
            .filter(|(s, _)| s.tone() == want)
            .map(|(_, n)| n)
            .sum()
    };
    let (healthy, failing) = (tone(Tone::Healthy), tone(Tone::Failing));
    let total = f64::from(counted);
    let bar = h_flex()
        .h(px(8.))
        .w_full()
        .rounded(px(4.))
        .overflow_hidden()
        .bg(pie_default(t))
        .children(statuses.iter().map(|&(s, n)| {
            div()
                .h_full()
                .w(relative(fraction(n, counted)))
                .bg(status_color(t, s))
        }));
    let legend: AnyElement = if statuses.is_empty() {
        div()
            .text_size(zpx(12.))
            .text_color(t.text_muted)
            .child(if counted > 0 {
                "No status reported"
            } else {
                "None"
            })
            .into_any_element()
    } else {
        v_flex()
            .gap_1()
            .children(statuses.iter().map(|&(s, n)| {
                h_flex()
                    .gap_2()
                    .text_size(zpx(12.))
                    .when(s.tone() == Tone::Failing, |d| d.text_color(t.danger))
                    .child(dot(status_color(t, s)))
                    .child(div().flex_1().child(s.label()))
                    .child(div().child(n.to_string()))
                    .child(
                        div()
                            .w(px(36.))
                            .text_right()
                            .text_color(t.text_muted)
                            .child(percent(f64::from(n), total)),
                    )
            }))
            .into_any_element()
    };
    v_flex()
        .id(id)
        .w(px(240.))
        .p_3()
        .gap_2()
        .rounded(t.radius)
        .border_1()
        .border_color(t.separator)
        .cursor_pointer()
        .hover(|d| d.bg(t.island_bg_hover))
        .child(
            h_flex()
                .child(
                    div()
                        .flex_1()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(div().text_color(t.text_muted).child("›")),
        )
        .child(
            h_flex()
                .gap_2()
                .items_baseline()
                .child(
                    div()
                        .text_size(zpx(22.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(counted.to_string()),
                )
                .when(counted > 0, |d| {
                    d.child(
                        div()
                            .text_color(t.text_muted)
                            .child(format!("{} healthy", percent(f64::from(healthy), total))),
                    )
                })
                .when(failing > 0, |d| {
                    d.child(
                        div()
                            .text_color(t.danger)
                            .child(format!("{failing} failing")),
                    )
                }),
        )
        .child(bar)
        .child(legend)
}

#[allow(clippy::cast_possible_truncation)]
fn fraction(n: u32, of: u32) -> f32 {
    if of == 0 {
        0.
    } else {
        (f64::from(n) / f64::from(of)) as f32
    }
}

#[allow(clippy::cast_possible_truncation)]
fn frac(v: f64, of: f64) -> f32 {
    if of > 0. {
        (v / of).clamp(0., 1.) as f32
    } else {
        0.
    }
}

/// One ring of a capacity pie: the used share of `of`, in `color`.
#[derive(Clone, Copy)]
pub struct Ring {
    pub value: Option<f64>,
    pub of: f64,
    pub color: Hsla,
    /// Freelens draws a full rest when the value is 0 or missing, except for
    /// limits, whose rest is what the limits leave.
    pub limits: bool,
}

/// A doughnut of concentric rings (outermost first), with a title above
/// and legend lines below.
pub fn capacity_pie(
    id: &'static str,
    title: &'static str,
    rings: &[Ring],
    legend: Vec<(Hsla, String)>,
    warning: Option<&'static str>,
    t: &Tokens,
) -> Div {
    const SIZE: f32 = 150.;
    let outer = SIZE / 2. - 2.;
    let width: f32 = 12.;
    let gap: f32 = 3.;
    let empty = pie_default(t);
    let mut stack = div().relative().size(px(SIZE));
    for (i, ring) in rings.iter().enumerate() {
        let r_out = (width + gap).mul_add(-f32::from(u8::try_from(i).unwrap_or(0)), outer);
        let (used, rest) = ring_parts(ring);
        let color = ring.color;
        let data = [(used, color), (rest, empty)];
        stack = stack.child(
            div().absolute().inset_0().child(
                PieChart::new(data)
                    .value(|d: &(f32, Hsla)| d.0)
                    .color(|d: &(f32, Hsla)| d.1)
                    .outer_radius(r_out)
                    .inner_radius(r_out - width)
                    .interactive(false)
                    .id(SharedString::from(format!("{id}-{i}"))),
            ),
        );
    }
    v_flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w(px(180.))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(stack)
        .child(
            v_flex()
                .gap_1()
                .children(legend.into_iter().map(|(c, s)| legend_row(c, s))),
        )
        .when_some(warning, |d, w| {
            d.child(
                div()
                    .text_size(zpx(12.))
                    .text_color(t.warning)
                    .child(format!("ⓘ {w}")),
            )
        })
}

#[allow(clippy::cast_possible_truncation)]
fn ring_parts(r: &Ring) -> (f32, f32) {
    let v = r.value.unwrap_or(0.);
    let rest = if r.limits {
        (r.of - r.value.unwrap_or(r.of)).max(0.)
    } else if v > 0. {
        (r.of - v).max(0.)
    } else {
        1.
    };
    (v.max(0.) as f32, rest as f32)
}

/// Freelens's capacity card.
pub struct CapacityCard {
    pub title: &'static str,
    pub usage: f64,
    pub requests: Option<f64>,
    pub limits: Option<f64>,
    pub allocatable: f64,
    pub capacity: Option<f64>,
    pub format: fn(f64) -> String,
    pub headline: fn(f64) -> String,
    /// The name of the usage line ("Running" for pods).
    pub usage_label: &'static str,
}

#[allow(clippy::too_many_lines)]
pub fn capacity_card(c: &CapacityCard, t: &Tokens) -> Div {
    let overflow = c
        .limits
        .filter(|l| *l > c.allocatable)
        .map(|l| l - c.allocatable);
    let scale = c
        .allocatable
        .max(c.usage)
        .max(c.requests.unwrap_or(0.))
        .max(c.limits.unwrap_or(0.));
    let alloc_frac = frac(c.allocatable, scale);
    let bar_layer = |w: f32, color: Hsla| {
        div()
            .absolute()
            .top_0()
            .left_0()
            .h_full()
            .w(relative(w))
            .bg(color)
    };
    let mut bar = div()
        .relative()
        .h(px(10.))
        .w_full()
        .rounded(px(5.))
        .overflow_hidden()
        .child(bar_layer(alloc_frac, pie_default(t)));
    if let Some(o) = overflow {
        bar = bar.child(
            div()
                .absolute()
                .top_0()
                .h_full()
                .left(relative(alloc_frac))
                .w(relative(frac(o, scale)))
                .bg(t.danger.opacity(0.35)),
        );
    }
    if let Some(r) = c.requests {
        bar = bar.child(bar_layer(
            frac(r, scale),
            Hsla::from(rgb(REQUESTS_COLOR)).opacity(0.6),
        ));
    }
    bar = bar
        .child(bar_layer(frac(c.usage, scale), rgb(USAGE_COLOR).into()))
        .child(
            div()
                .absolute()
                .top_0()
                .h_full()
                .w(px(2.))
                .left(relative(alloc_frac))
                .bg(t.text),
        );
    let pct = |v: f64| percent(v, c.allocatable);
    let row = |color: Hsla, label: &str, value: String, pct: Option<String>, warn: bool| {
        h_flex()
            .gap_2()
            .text_size(zpx(12.))
            .when(warn, |d| d.text_color(t.danger))
            .child(dot(color))
            .child(div().flex_1().child(label.to_owned()))
            .child(div().child(value))
            .child(
                div()
                    .w(px(36.))
                    .text_right()
                    .text_color(t.text_muted)
                    .child(pct.unwrap_or_default()),
            )
    };
    let extra_capacity = c
        .capacity
        .filter(|cap| (cap - c.allocatable).abs() > c.allocatable * 0.005);
    v_flex()
        .flex_1()
        .min_w(px(220.))
        .p_3()
        .gap_2()
        .rounded(t.radius)
        .border_1()
        .border_color(t.separator)
        .child(
            h_flex()
                .child(
                    div()
                        .flex_1()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(c.title),
                )
                .child(div().text_color(t.text_muted).child(pct(c.usage))),
        )
        .child(
            h_flex()
                .gap_2()
                .items_baseline()
                .child(
                    div()
                        .text_size(zpx(22.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child((c.headline)(c.usage)),
                )
                .child(
                    div()
                        .text_color(t.text_muted)
                        .child(format!("/ {}", (c.format)(c.allocatable))),
                ),
        )
        .child(bar)
        .child(
            h_flex().text_size(zpx(11.)).text_color(t.text_muted).child(
                div()
                    .w(relative(alloc_frac))
                    .text_right()
                    .child("Allocatable"),
            ),
        )
        .when_some(c.limits.filter(|_| overflow.is_some()), |d, l| {
            d.child(
                div()
                    .text_size(zpx(12.))
                    .text_color(t.danger)
                    .child(format!("Limits {:.1}× Allocatable", l / c.allocatable)),
            )
        })
        .child(
            v_flex()
                .gap_1()
                .child(row(
                    rgb(USAGE_COLOR).into(),
                    c.usage_label,
                    (c.format)(c.usage),
                    Some(pct(c.usage)),
                    false,
                ))
                .when_some(c.requests, |d, r| {
                    d.child(row(
                        rgb(REQUESTS_COLOR).into(),
                        "Requests",
                        (c.format)(r),
                        Some(pct(r)),
                        false,
                    ))
                })
                .when_some(c.limits, |d, l| {
                    d.child(row(
                        rgb(LIMITS_COLOR).into(),
                        "Limits",
                        (c.format)(l),
                        Some(pct(l)),
                        overflow.is_some(),
                    ))
                })
                .child(row(
                    pie_default(t),
                    "Allocatable",
                    (c.format)(c.allocatable),
                    None,
                    false,
                ))
                .when_some(extra_capacity, |d, cap| {
                    d.child(row(t.text_muted, "Capacity", (c.format)(cap), None, false))
                }),
        )
}

/// A section title.
pub fn section_title(t: &Tokens, s: impl Into<SharedString>) -> Div {
    div()
        .text_color(t.text_muted)
        .font_weight(FontWeight::SEMIBOLD)
        .child(s.into())
}

/// A message in the middle of an area.
pub fn centered(t: &Tokens, lines: Vec<SharedString>) -> Div {
    v_flex()
        .flex_1()
        .min_h(px(120.))
        .items_center()
        .justify_center()
        .gap_1()
        .text_color(t.text_muted)
        .children(lines.into_iter().map(|l| div().child(l)))
}

#[cfg(test)]
mod tests {
    use super::{Ring, fmt_bytes, fmt_bytes_prec, fmt_num, percent, ring_parts};

    #[test]
    fn bytes_like_freelens() {
        assert_eq!(fmt_bytes(0.), "N/A");
        assert_eq!(fmt_bytes(512.), "512.0B");
        assert_eq!(fmt_bytes(8.27e9), "7.7GiB");
        assert_eq!(fmt_bytes_prec(1536., 3), "1.500KiB");
        assert_eq!(fmt_num(None), "N/A");
        assert_eq!(fmt_num(Some(1.234)), "1.23");
        assert_eq!(percent(1., 0.), "—");
        assert_eq!(percent(1., 4.), "25%");
    }

    #[test]
    fn ring_rest_like_freelens() {
        let ring = |value, limits| Ring {
            value,
            of: 4.,
            color: gpui_kit::black(),
            limits,
        };
        assert_eq!(ring_parts(&ring(Some(1.), false)), (1., 3.));
        assert_eq!(ring_parts(&ring(Some(0.), false)), (0., 1.));
        assert_eq!(ring_parts(&ring(None, true)), (0., 0.));
        assert_eq!(ring_parts(&ring(Some(6.), true)), (6., 0.));
    }
}
