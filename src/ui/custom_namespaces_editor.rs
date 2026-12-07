//! "Custom Namespaces" dialog: edit the `[[custom_namespaces]]` of
//! settings.toml and the active context's `context_custom_namespaces`
//! (name, grouping label and scope of each), each field checked as it is
//! typed. Also the custom namespaces' state on [`AppShell`]: loading them,
//! scanning the cluster for their label values and keeping the namespace
//! selector's entries and selection in step.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::main_area::ALL_NAMESPACES;
use super::sections_editor::{Scope, value};
use super::theme::{ICON_BUTTON, dpx, tokens, zpx};
use crate::app::{AppShell, ConnState};
use crate::backend::Backend;
use crate::backend::custom_namespaces::{self, validate, validate_all};
use crate::backend::store::demo;
use crate::settings::{AppSettings, CustomNamespace};

/// Values listed in a row's summary before "…".
const SHOWN_VALUES: usize = 5;

struct Row {
    scope: Scope,
    name: Entity<InputState>,
    label: Entity<InputState>,
}

impl Row {
    fn value(&self, cx: &App) -> CustomNamespace {
        CustomNamespace {
            name: value(&self.name, cx).unwrap_or_default(),
            label: value(&self.label, cx).unwrap_or_default(),
        }
    }
}

pub struct CustomNamespacesEditor {
    shell: WeakEntity<AppShell>,
    /// The active context, whose own custom namespaces are edited too.
    context: Option<SharedString>,
    rows: Vec<Row>,
    /// Why the last save was refused.
    error: Option<String>,
    /// Name input to focus on the first frame.
    focus: Option<Entity<InputState>>,
    subs: Vec<Subscription>,
}

impl CustomNamespacesEditor {
    pub fn new(
        shell: WeakEntity<AppShell>,
        context: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            shell,
            context,
            rows: Vec::new(),
            error: None,
            focus: None,
            subs: Vec::new(),
        };
        let settings = AppSettings::get(cx).clone();
        for ns in &settings.custom_namespaces {
            this.push_row(Scope::Global, ns, window, cx);
        }
        if let Some(own) = this
            .context
            .as_ref()
            .and_then(|c| settings.context_custom_namespaces.get(c.as_ref()))
        {
            for ns in own {
                this.push_row(Scope::Cluster, ns, window, cx);
            }
        }
        if this.rows.is_empty() {
            this.add_row(window, cx);
        }
        this
    }

    /// An input that re-renders the editor as it changes.
    fn input(
        &mut self,
        text: &str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(text.to_owned())
        });
        self.subs
            .push(cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.error = None;
                    cx.notify();
                }
            }));
        input
    }

    fn push_row(
        &mut self,
        scope: Scope,
        ns: &CustomNamespace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.input(&ns.name, "Name, e.g. Team", window, cx);
        let label = self.input(&ns.label, "Label key, e.g. team", window, cx);
        self.rows.push(Row { scope, name, label });
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_row(Scope::Global, &CustomNamespace::default(), window, cx);
        self.focus = self.rows.last().map(|r| r.name.clone());
    }

    /// The custom namespaces of `scope` as edited.
    fn value(&self, scope: Scope, cx: &App) -> Vec<CustomNamespace> {
        self.rows
            .iter()
            .filter(|r| r.scope == scope)
            .map(|r| r.value(cx))
            // An untouched new row is not an entry.
            .filter(|ns| !(ns.name.is_empty() && ns.label.is_empty()))
            .collect()
    }

    /// Save the custom namespaces; returns whether the dialog may close.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let global = self.value(Scope::Global, cx);
        let own = self.value(Scope::Cluster, cx);
        let all: Vec<CustomNamespace> = global.iter().chain(&own).cloned().collect();
        if let Err(e) = validate_all(&all) {
            self.error = Some(e);
            cx.notify();
            return false;
        }
        let context = self.context.clone();
        let res = AppSettings::set_all_custom_namespaces(
            cx,
            global,
            context.as_ref().map(|c| (c.as_ref(), own)),
        );
        let _ = self.shell.update(cx, |shell, cx| {
            shell.custom_namespaces_changed(res, window, cx);
        });
        true
    }

    /// What the cluster holds for row `r`: its values, or nothing when it
    /// was not scanned (yet).
    fn found(&self, r: &CustomNamespace, cx: &App) -> Option<String> {
        let shell = self.shell.upgrade()?;
        let shell = shell.read(cx);
        let values = shell.custom_ns_values.get(r.label.trim())?;
        Some(match values.len() {
            0 => "No values found in this cluster.".to_owned(),
            n => {
                let mut shown: Vec<&str> =
                    values.iter().take(SHOWN_VALUES).map(String::as_str).collect();
                if n > SHOWN_VALUES {
                    shown.push("…");
                }
                let noun = if n == 1 { "value" } else { "values" };
                format!("{n} {noun}: {}", shown.join(", "))
            }
        })
    }

    fn render_row(&self, ri: usize, row: &Row, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let last = self.rows.len() - 1;
        let icon_button = |id: &'static str, icon: IconName, tip: &'static str| {
            Button::new((id, ri))
                .with_size(ICON_BUTTON)
                .ghost()
                .icon(Icon::new(icon))
                .tooltip(tip)
        };
        let edited = row.value(cx);
        let blank = edited.name.is_empty() && edited.label.is_empty();
        let (problem, found) = match validate(&edited) {
            Err(e) if !blank => (Some(e), None),
            Err(_) => (None, None),
            Ok(()) => (None, self.found(&edited, cx)),
        };
        v_flex()
            .gap_1()
            .p_2()
            .rounded(px(6.))
            .border_1()
            .border_color(t.separator)
            .child(
                h_flex()
                    .gap_1()
                    .child(div().w(zpx(180.)).child(Input::new(&row.name).small()))
                    .child(div().flex_1().min_w_0().child(Input::new(&row.label).small()))
                    .when_some(self.context.clone(), |d, ctx| {
                        let (label, tip) = match row.scope {
                            Scope::Global => ("All clusters", "Offered in every cluster".to_owned()),
                            Scope::Cluster => ("This cluster", format!("Offered only in {ctx}")),
                        };
                        d.child(
                            Button::new(("custom-ns-scope", ri))
                                .small()
                                .outline()
                                .label(label)
                                .tooltip(tip)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let row = &mut this.rows[ri];
                                    row.scope = match row.scope {
                                        Scope::Global => Scope::Cluster,
                                        Scope::Cluster => Scope::Global,
                                    };
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        icon_button("custom-ns-up", IconName::ArrowUp, "Move up")
                            .disabled(ri == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.rows.swap(ri, ri - 1);
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("custom-ns-down", IconName::ArrowDown, "Move down")
                            .disabled(ri == last)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.rows.swap(ri, ri + 1);
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("custom-ns-remove", IconName::Delete, "Remove").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.rows.remove(ri);
                                this.error = None;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .when_some(problem, |d, e| {
                d.child(div().pl_1().text_xs().text_color(t.danger).child(e))
            })
            .when_some(found, |d, text| {
                d.child(div().pl_1().text_xs().text_color(t.text_muted).child(text))
            })
    }
}

impl Render for CustomNamespacesEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(input) = self.focus.take() {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        let t = tokens(cx);
        v_flex()
            .gap_2()
            .child(div().text_color(t.text_muted).child(
                "A custom namespace groups objects by the value of a label: objects \
                 with the same value belong together, whatever namespace they are in. \
                 Each value found in the cluster is offered at the bottom of the \
                 namespace selector as \"name: value\"; picking it shows only the \
                 objects with that value, cluster-scoped ones included.",
            ))
            .child(
                v_flex()
                    .id("custom-namespaces-editor")
                    .max_h(zpx(420.))
                    .overflow_y_scroll()
                    .gap_2()
                    .children(
                        self.rows
                            .iter()
                            .enumerate()
                            .map(|(ri, r)| self.render_row(ri, r, cx)),
                    )
                    .when(self.rows.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(t.text_muted)
                                .child("No custom namespaces yet."),
                        )
                    }),
            )
            .child(
                h_flex().child(
                    Button::new("add-custom-ns")
                        .small()
                        .outline()
                        .icon(IconName::Plus)
                        .label("Add custom namespace")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_row(window, cx);
                            cx.notify();
                        })),
                ),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(div().text_color(t.danger).child(e))
            })
    }
}

impl AppShell {
    /// Read the custom namespaces of the settings for the active context,
    /// reporting skipped entries, and scan the cluster for their values.
    pub fn load_custom_namespaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let all = AppSettings::get(cx).custom_namespaces_for(self.active_context.as_deref());
        let usable = custom_namespaces::usable(&all);
        let skipped = all.len() - usable.len();
        let changed = usable != self.custom_ns_defs;
        self.custom_ns_defs = usable;
        // The picked one may be gone or have a new label.
        if let Some(p) = &self.custom_ns
            && !self
                .custom_ns_defs
                .iter()
                .any(|d| d.name == p.name && d.label == p.label)
        {
            self.custom_ns = None;
            self.restart_watch(window, cx);
        }
        if skipped > 0 {
            let msg = validate_all(&all).err().unwrap_or_default();
            cx.defer_in(window, move |_, window, cx| {
                window.push_notification(
                    Notification::warning(msg)
                        .title("Some [[custom_namespaces]] entries were skipped"),
                    cx,
                );
            });
        }
        if changed {
            self.custom_ns_scan = None;
            self.scan_custom_namespaces(window, cx);
        }
        self.refresh_ns_items(window, cx);
        self.sync_ns_selection(window, cx);
        cx.notify();
    }

    /// Find the values of the custom namespaces' labels in the active
    /// cluster, unless a scan is running already.
    pub fn scan_custom_namespaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connected = matches!(self.active_conn(), Some(ConnState::Connected(_)));
        let Some(ctx) = self.active_context.clone().filter(|_| connected) else {
            return;
        };
        if self.custom_ns_scan.is_some() || demo::demo_pods().is_some() {
            return;
        }
        let mut labels: Vec<String> = self.custom_ns_defs.iter().map(|d| d.label.clone()).collect();
        labels.sort();
        labels.dedup();
        if labels.is_empty() {
            if !self.custom_ns_values.is_empty() {
                self.custom_ns_values.clear();
                self.refresh_ns_items(window, cx);
            }
            return;
        }
        let context = ctx.to_string();
        let scan = Backend::global(cx).request(async move |pool| {
            let client = pool.client(Some(&context)).await?;
            custom_namespaces::label_values(client, labels)
                .await
                .map_err(anyhow::Error::msg)
        });
        self.custom_ns_scan = Some(cx.spawn_in(window, async move |this, cx| {
            let res = scan.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.custom_ns_scan = None;
                if this.active_context.as_ref() != Some(&ctx) {
                    return;
                }
                // A failed scan keeps what was found before.
                if let Ok(values) = res
                    && values != this.custom_ns_values
                {
                    this.custom_ns_values = values;
                    this.refresh_ns_items(window, cx);
                    cx.notify();
                }
            });
        }));
    }

    /// Show the picked namespace or custom namespace in the selector.
    pub(crate) fn sync_ns_selection(&self, window: &mut Window, cx: &mut Context<Self>) {
        let item = self.custom_ns.as_ref().map_or_else(
            || {
                self.namespace
                    .clone()
                    .unwrap_or_else(|| ALL_NAMESPACES.to_owned())
            },
            custom_namespaces::Pick::item,
        );
        self.namespace_select.update(cx, |s, cx| {
            s.set_selected_value(&item, window, cx);
        });
    }

    /// The custom namespaces were just saved with result `res`: report a
    /// failed save and offer them.
    pub fn custom_namespaces_changed(
        &mut self,
        res: anyhow::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = res {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Custom namespaces not saved"),
                cx,
            );
        }
        self.load_custom_namespaces(window, cx);
    }

    /// Open the custom namespaces editor.
    pub fn open_custom_namespaces_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let context = self.active_context.clone();
        let editor = cx.new(|cx| CustomNamespacesEditor::new(shell, context, window, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            let on_ok = editor.clone();
            dialog
                .title("Custom Namespaces")
                .w(dpx(680., window, cx))
                .child(editor.clone())
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new().child(Button::new("save").primary().label("Save")),
                        ),
                )
                .on_ok(move |_, window, cx| on_ok.update(cx, |e, cx| e.save(window, cx)))
        });
    }
}
