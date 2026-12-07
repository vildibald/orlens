//! A builder for a Kubernetes label or field selector: one row per
//! requirement (key, operator, values), or the selector as text. Either
//! way its value is the selector string settings.toml stores.

use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme::{ICON_BUTTON, tokens, zpx};
use crate::backend::filters::{
    self, FieldOp, FieldReq, LabelOp, LabelReq, parse_field_selector, parse_label_selector,
};

/// Which selector a builder edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectorKind {
    Labels,
    Fields,
}

/// Emitted whenever the builder's value may have changed.
pub struct SelectorChanged;

/// A requirement's operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Label(LabelOp),
    Field(FieldOp),
}

impl Op {
    fn menu(kind: SelectorKind) -> Vec<Self> {
        match kind {
            SelectorKind::Labels => LabelOp::MENU.into_iter().map(Self::Label).collect(),
            SelectorKind::Fields => FieldOp::MENU.into_iter().map(Self::Field).collect(),
        }
    }

    const fn default(kind: SelectorKind) -> Self {
        match kind {
            SelectorKind::Labels => Self::Label(LabelOp::Eq),
            SelectorKind::Fields => Self::Field(FieldOp::Eq),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Label(op) => op.label(),
            Self::Field(op) => op.label(),
        }
    }

    const fn takes_values(self) -> bool {
        match self {
            Self::Label(op) => op.takes_values(),
            Self::Field(_) => true,
        }
    }

    const fn values_placeholder(self) -> &'static str {
        match self {
            Self::Label(op) if op.takes_list() => "Values, e.g. web, api",
            Self::Label(op) if op.takes_number() => "Whole number",
            _ => "Value (blank = empty)",
        }
    }
}

/// One requirement as edited.
struct ReqRow {
    key: Entity<InputState>,
    op: Op,
    values: Entity<InputState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Builder,
    Text,
}

pub struct SelectorBuilder {
    kind: SelectorKind,
    rows: Vec<ReqRow>,
    mode: Mode,
    /// The selector as text, edited in [`Mode::Text`].
    text: Entity<InputState>,
    subs: Vec<Subscription>,
}

impl EventEmitter<SelectorChanged> for SelectorBuilder {}

/// A requirement parsed from a selector, as a builder row holds it.
struct Parsed {
    key: String,
    op: Op,
    values: String,
}

fn parse(kind: SelectorKind, src: &str) -> Result<Vec<Parsed>, String> {
    Ok(match kind {
        SelectorKind::Labels => parse_label_selector(src)?
            .into_iter()
            .map(|r| Parsed {
                values: r.values.join(", "),
                key: r.key,
                op: Op::Label(r.op),
            })
            .collect(),
        SelectorKind::Fields => parse_field_selector(src)?
            .into_iter()
            .map(|r| Parsed {
                key: r.field,
                op: Op::Field(r.op),
                values: r.value,
            })
            .collect(),
    })
}

impl SelectorBuilder {
    /// A builder holding selector `src`: as rows if it parses, else as text.
    pub fn new(kind: SelectorKind, src: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = match kind {
            SelectorKind::Labels => "e.g. app=web,tier in (api,db),!canary",
            SelectorKind::Fields => "e.g. status.phase!=Succeeded,spec.nodeName=n1",
        };
        let text = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(src.trim().to_owned())
        });
        let mut this = Self {
            kind,
            rows: Vec::new(),
            mode: Mode::Text,
            text: text.clone(),
            subs: Vec::new(),
        };
        this.watch(&text, cx);
        if let Ok(parsed) = parse(kind, src) {
            this.set_rows(parsed, window, cx);
            this.mode = Mode::Builder;
        }
        this
    }

    /// Re-render and tell the owner when `input` changes.
    fn watch(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        self.subs
            .push(cx.subscribe(input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.emit(SelectorChanged);
                    cx.notify();
                }
            }));
    }

    fn changed(cx: &mut Context<Self>) {
        cx.emit(SelectorChanged);
        cx.notify();
    }

    fn row(&mut self, p: Parsed, window: &mut Window, cx: &mut Context<Self>) -> ReqRow {
        let key_placeholder = match self.kind {
            SelectorKind::Labels => "Key, e.g. app.kubernetes.io/name",
            SelectorKind::Fields => "Field, e.g. status.phase",
        };
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(key_placeholder)
                .default_value(p.key)
        });
        let values = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(p.op.values_placeholder())
                .default_value(p.values)
        });
        self.watch(&key, cx);
        self.watch(&values, cx);
        ReqRow {
            key,
            op: p.op,
            values,
        }
    }

    fn set_rows(&mut self, parsed: Vec<Parsed>, window: &mut Window, cx: &mut Context<Self>) {
        self.rows = parsed
            .into_iter()
            .map(|p| self.row(p, window, cx))
            .collect();
    }

    #[cfg(test)]
    pub const fn mode(&self) -> Mode {
        self.mode
    }

    /// Row `row`'s requirement as text, and what is wrong with it; `None`
    /// if the row is blank. A bad requirement still renders, so saving
    /// reports it.
    fn requirement(row: &ReqRow, cx: &App) -> Option<(String, Result<(), String>)> {
        let key = row.key.read(cx).value().trim().to_owned();
        let raw = row.values.read(cx).value().trim().to_owned();
        if key.is_empty() && raw.is_empty() {
            return None;
        }
        Some(match row.op {
            Op::Label(op) => {
                let values = if op.takes_list() {
                    raw.split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                        .collect()
                } else if op.takes_values() {
                    vec![raw]
                } else {
                    Vec::new()
                };
                let req = LabelReq { key, op, values };
                (req.to_string(), req.check())
            }
            Op::Field(op) => {
                let req = FieldReq {
                    field: key,
                    op,
                    value: raw,
                };
                (req.to_string(), req.check())
            }
        })
    }

    /// The selector as edited; blank = no selector.
    pub fn value(&self, cx: &App) -> String {
        match self.mode {
            Mode::Text => self.text.read(cx).value().trim().to_owned(),
            Mode::Builder => self
                .rows
                .iter()
                .filter_map(|row| Self::requirement(row, cx).map(|(s, _)| s))
                .collect::<Vec<_>>()
                .join(","),
        }
    }

    /// What is wrong with the selector, if anything.
    pub fn problem(&self, cx: &App) -> Option<String> {
        let value = self.value(cx);
        if value.is_empty() {
            return None;
        }
        match self.kind {
            SelectorKind::Labels => filters::validate_label_selector(&value).err(),
            SelectorKind::Fields => filters::validate_field_selector(&value).err(),
        }
    }

    /// Show the selector as text, or (if the text parses) as rows.
    pub fn toggle_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Builder => {
                let text = self.value(cx);
                self.text.update(cx, |s, cx| s.set_value(text, window, cx));
                self.mode = Mode::Text;
            }
            Mode::Text => {
                let src = self.text.read(cx).value().to_string();
                let Ok(parsed) = parse(self.kind, &src) else {
                    return;
                };
                self.subs.truncate(1);
                self.set_rows(parsed, window, cx);
                self.mode = Mode::Builder;
            }
        }
        Self::changed(cx);
    }

    /// Add a blank requirement and focus its key.
    pub fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.row(
            Parsed {
                key: String::new(),
                op: Op::default(self.kind),
                values: String::new(),
            },
            window,
            cx,
        );
        row.key.update(cx, |s, cx| s.focus(window, cx));
        self.rows.push(row);
        Self::changed(cx);
    }

    fn op_button(&self, ri: usize, op: Op, cx: &Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let kind = self.kind;
        Button::new(("selector-op", ri))
            .outline()
            .small()
            .label(op.label())
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for choice in Op::menu(kind) {
                    let this = this.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.label())
                            .checked(choice == op)
                            .on_click(move |_, window, cx| {
                                this.update(cx, |b, cx| {
                                    let row = &mut b.rows[ri];
                                    row.op = choice;
                                    row.values.update(cx, |s, cx| {
                                        s.set_placeholder(choice.values_placeholder(), window, cx);
                                    });
                                    Self::changed(cx);
                                })
                                .ok();
                            }),
                    );
                }
                menu
            })
    }

    fn render_row(&self, ri: usize, row: &ReqRow, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let problem = Self::requirement(row, cx).and_then(|(_, r)| r.err());
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_1()
                    .child(div().flex_1().min_w_0().child(Input::new(&row.key).small()))
                    .child(div().w(zpx(130.)).child(self.op_button(ri, row.op, cx)))
                    .child(div().flex_1().min_w_0().when(row.op.takes_values(), |d| {
                        d.child(Input::new(&row.values).small())
                    }))
                    .child(
                        Button::new(("selector-remove", ri))
                            .with_size(ICON_BUTTON)
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip("Remove requirement")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.rows.remove(ri);
                                Self::changed(cx);
                            })),
                    ),
            )
            .when_some(problem, |d, e| {
                d.child(div().pl_1().text_xs().text_color(t.danger).child(e))
            })
    }
}

impl Render for SelectorBuilder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let text_problem = match self.mode {
            Mode::Text => self.problem(cx),
            Mode::Builder => None,
        };
        let toggle = match self.mode {
            Mode::Builder => Button::new("selector-mode")
                .small()
                .ghost()
                .label("Edit as text")
                .tooltip("Edit the selector in Kubernetes syntax"),
            Mode::Text => Button::new("selector-mode")
                .small()
                .ghost()
                .label("Use builder")
                .disabled(text_problem.is_some())
                .tooltip(if text_problem.is_some() {
                    "Fix the selector first"
                } else {
                    "Edit one requirement per row"
                }),
        }
        .on_click(cx.listener(|this, _, window, cx| this.toggle_mode(window, cx)));
        v_flex()
            .gap_1()
            .when(self.mode == Mode::Text, |d| {
                d.child(Input::new(&self.text).small())
                    .when_some(text_problem, |d, e| {
                        d.child(div().pl_1().text_xs().text_color(t.danger).child(e))
                    })
            })
            .when(self.mode == Mode::Builder, |d| {
                d.children(
                    self.rows
                        .iter()
                        .enumerate()
                        .map(|(ri, row)| self.render_row(ri, row, cx)),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .when(self.mode == Mode::Builder, |d| {
                        d.child(
                            Button::new("selector-add")
                                .small()
                                .ghost()
                                .icon(IconName::Plus)
                                .label("Add requirement")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.add_row(window, cx)),
                                ),
                        )
                        .child(
                            div().text_xs().text_color(t.text_muted).child(
                                match (self.rows.len(), self.kind) {
                                    (0, _) => "none: every object passes",
                                    (1, _) => "",
                                    (_, SelectorKind::Labels) => {
                                        "an object must match every row; for either of \
                                         several values, use one \"in\" row"
                                    }
                                    (_, SelectorKind::Fields) => "an object must match every row",
                                },
                            ),
                        )
                    })
                    .child(div().flex_1())
                    .child(toggle),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::Entity;

    use super::{Mode, SelectorBuilder, SelectorKind};

    fn builder<'a>(
        cx: &'a mut gpui::TestAppContext,
        kind: SelectorKind,
        src: &'static str,
    ) -> (Entity<SelectorBuilder>, &'a mut gpui::VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::super::theme::init(cx);
        });
        cx.add_window_view(move |window, cx| SelectorBuilder::new(kind, src, window, cx))
    }

    #[gpui::test]
    fn labels_parse_into_rows_and_render_back(cx: &mut gpui::TestAppContext) {
        let (b, vcx) = builder(
            cx,
            SelectorKind::Labels,
            "app==web, tier in (api,db),!canary,n>2",
        );
        b.update_in(vcx, |b, window, cx| {
            assert_eq!(b.mode(), Mode::Builder);
            assert_eq!(b.rows.len(), 4);
            assert_eq!(b.value(cx), "app==web,tier in (api,db),!canary,n>2");
            assert_eq!(b.problem(cx), None);

            // A blank row adds nothing; a filled one is appended.
            b.add_row(window, cx);
            assert_eq!(b.value(cx), "app==web,tier in (api,db),!canary,n>2");
            let row = b.rows.last().unwrap();
            row.key.update(cx, |s, cx| s.set_value("env", window, cx));
            row.values
                .update(cx, |s, cx| s.set_value("prod", window, cx));
            assert_eq!(
                b.value(cx),
                "app==web,tier in (api,db),!canary,n>2,env=prod"
            );

            // A bad row still renders, so the selector reports it.
            b.rows[3]
                .values
                .update(cx, |s, cx| s.set_value("many", window, cx));
            assert!(b.problem(cx).is_some());
            b.rows.remove(3);

            // To text and back keeps the selector.
            b.toggle_mode(window, cx);
            assert_eq!(b.mode(), Mode::Text);
            assert_eq!(b.value(cx), "app==web,tier in (api,db),!canary,env=prod");
            b.text
                .update(cx, |s, cx| s.set_value("a notin (x", window, cx));
            assert!(b.problem(cx).is_some());
            // Text that does not parse stays text.
            b.toggle_mode(window, cx);
            assert_eq!(b.mode(), Mode::Text);
            b.text
                .update(cx, |s, cx| s.set_value("a notin (x)", window, cx));
            b.toggle_mode(window, cx);
            assert_eq!(b.mode(), Mode::Builder);
            assert_eq!(b.rows.len(), 1);
            assert_eq!(b.value(cx), "a notin (x)");
        });
    }

    #[gpui::test]
    fn fields_escape_values(cx: &mut gpui::TestAppContext) {
        let (b, vcx) = builder(cx, SelectorKind::Fields, "metadata.name=a\\,b");
        b.update_in(vcx, |b, window, cx| {
            assert_eq!(b.mode(), Mode::Builder);
            assert_eq!(b.rows[0].values.read(cx).value().as_ref(), "a,b");
            b.rows[0]
                .values
                .update(cx, |s, cx| s.set_value("x=y", window, cx));
            assert_eq!(b.value(cx), "metadata.name=x\\=y");
            assert_eq!(b.problem(cx), None);
        });
    }

    #[gpui::test]
    fn unparsable_selector_opens_as_text(cx: &mut gpui::TestAppContext) {
        let (b, vcx) = builder(cx, SelectorKind::Labels, "a in (");
        b.update_in(vcx, |b, _, cx| {
            assert_eq!(b.mode(), Mode::Text);
            assert_eq!(b.value(cx), "a in (");
            assert!(b.problem(cx).is_some());
        });
    }
}
