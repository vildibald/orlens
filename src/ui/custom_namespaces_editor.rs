//! "Custom Namespaces" dialog: edit the `[[custom_namespaces]]` of
//! settings.toml and the active context's `context_custom_namespaces`
//! (name, grouping label, extra kinds to scan and scope of each), each field
//! checked as it is typed. Also the custom namespaces' state on
//! [`AppShell`]: loading them,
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
use super::sections_editor::{MatcherRow, Scope, matches_text, value};
use super::theme::{ICON_BUTTON, dpx, tokens, zpx};
use crate::app::{ApiResources, AppShell, ConnState};
use crate::backend::Backend;
use crate::backend::custom_namespaces::{self, validate, validate_all, values_for};
use crate::backend::discovery::ApiResourceInfo;
use crate::backend::sections::CompiledMatcher;
use crate::backend::store::demo;
use crate::settings::{AppSettings, CustomNamespace, ResourceMatcher};

/// Values listed in a row's summary before "…".
const SHOWN_VALUES: usize = 5;

struct Row {
    scope: Scope,
    name: Entity<InputState>,
    label: Entity<InputState>,
    /// Kinds scanned on top of the default ones.
    resources: Vec<MatcherRow>,
}

impl Row {
    /// The custom namespace as edited; kinds with every field blank are
    /// left out.
    fn value(&self, cx: &App) -> CustomNamespace {
        CustomNamespace {
            name: value(&self.name, cx).unwrap_or_default(),
            label: value(&self.label, cx).unwrap_or_default(),
            resources: self
                .resources
                .iter()
                .map(|m| m.matcher(cx))
                .filter(|m| m.group.is_some() || m.version.is_some() || m.kind.is_some())
                .collect(),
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
        let resources = ns
            .resources
            .iter()
            .map(|m| self.matcher_row(m, window, cx))
            .collect();
        self.rows.push(Row {
            scope,
            name,
            label,
            resources,
        });
    }

    fn matcher_row(
        &mut self,
        m: &ResourceMatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MatcherRow {
        let text = |v: &Option<String>| v.clone().unwrap_or_default();
        MatcherRow {
            group: self.input(&text(&m.group), "Group, e.g. *.cert-manager.io", window, cx),
            version: self.input(&text(&m.version), "Version, e.g. v1*", window, cx),
            kind: self.input(&text(&m.kind), "Kind, e.g. /route$/", window, cx),
        }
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
            .filter(|ns| !blank(ns))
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

    /// What the cluster holds for row `r`: its values, or nothing when the
    /// cluster was not scanned (e.g. it is not connected).
    fn found(&self, r: &CustomNamespace, cx: &App) -> Option<String> {
        let shell = self.shell.upgrade()?;
        let shell = shell.read(cx);
        if shell.custom_ns_scanned.is_empty() {
            return None;
        }
        let (values, complete) = values_for(r, shell.discovered(), &shell.custom_ns_scanned);
        let n = values.len();
        let mut shown: Vec<&str> = values
            .iter()
            .take(SHOWN_VALUES)
            .map(String::as_str)
            .collect();
        if n > SHOWN_VALUES {
            shown.push("…");
        }
        let noun = if n == 1 { "value" } else { "values" };
        Some(match (n, complete) {
            (0, true) => "No values found in this cluster.".to_owned(),
            (_, true) => format!("{n} {noun}: {}", shown.join(", ")),
            (0, false) => "Not scanned yet; save to scan the cluster.".to_owned(),
            (_, false) => format!(
                "{n} {noun} so far: {}; save to scan the other kinds.",
                shown.join(", ")
            ),
        })
    }

    fn render_matcher(
        &self,
        ri: usize,
        mi: usize,
        row: &MatcherRow,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let m = row.matcher(cx);
        let blank = m.group.is_none() && m.version.is_none() && m.kind.is_none();
        let status: Option<(String, Hsla)> = if blank {
            None
        } else {
            match CompiledMatcher::compile(&m) {
                Err(e) => Some((e, t.danger)),
                Ok(m) => matches_text(&self.shell, &m, cx).map(|s| (s, t.text_muted)),
            }
        };
        let field =
            |input: &Entity<InputState>| div().flex_1().min_w_0().child(Input::new(input).small());
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_1()
                    .child(field(&row.group))
                    .child(div().w(zpx(90.)).child(Input::new(&row.version).small()))
                    .child(field(&row.kind))
                    .child(
                        Button::new(("custom-ns-kind-remove", ri * 1000 + mi))
                            .with_size(ICON_BUTTON)
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip("Remove kind")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.rows[ri].resources.remove(mi);
                                this.error = None;
                                cx.notify();
                            })),
                    ),
            )
            .when_some(status, |d, (text, color)| {
                d.child(div().pl_1().text_xs().text_color(color).child(text))
            })
    }

    #[allow(clippy::too_many_lines)]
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
        let untouched = blank(&edited);
        // Kinds show their own problems, under each.
        let own = CustomNamespace {
            resources: Vec::new(),
            ..edited.clone()
        };
        let (problem, found) = match validate(&own) {
            Err(e) if !untouched => (Some(e), None),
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&row.label).small()),
                    )
                    .when_some(self.context.clone(), |d, ctx| {
                        let (label, tip) = match row.scope {
                            Scope::Global => {
                                ("All clusters", "Offered in every cluster".to_owned())
                            }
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
            .when(!row.resources.is_empty(), |d| {
                d.child(div().pl_1().text_xs().text_color(t.text_muted).child(
                    "Also scan these kinds: group, version and kind each take a wildcard \
                     (*, ?) or a /regex/; a blank field matches anything, the core group \
                     is \"core\".",
                ))
            })
            .children(
                row.resources
                    .iter()
                    .enumerate()
                    .map(|(mi, m)| self.render_matcher(ri, mi, m, cx)),
            )
            .child(
                h_flex().child(
                    Button::new(("custom-ns-kind-add", ri))
                        .small()
                        .ghost()
                        .icon(IconName::Plus)
                        .label("Scan another kind")
                        .tooltip(
                            "Namespaces, Pods, Services, ConfigMaps, Secrets, PVCs and \
                             workloads are always scanned for the label's values",
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let row = this.matcher_row(&ResourceMatcher::default(), window, cx);
                            row.kind.update(cx, |s, cx| s.focus(window, cx));
                            this.rows[ri].resources.push(row);
                            cx.notify();
                        })),
                ),
            )
    }
}

/// Whether `ns` is an untouched new row.
const fn blank(ns: &CustomNamespace) -> bool {
    ns.name.is_empty() && ns.label.is_empty() && ns.resources.is_empty()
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
                 objects with that value, cluster-scoped ones included. Values are \
                 looked for on namespaces, pods, services, configmaps, secrets, PVCs \
                 and workloads, and on any other kinds you add.",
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
        // What was scanned already answers for the kinds it covers.
        self.custom_ns_values = self.values_by_name();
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
        let pairs = custom_namespaces::scan_pairs(&self.custom_ns_defs, self.discovered());
        if pairs.is_empty() {
            if !self.custom_ns_values.is_empty() || !self.custom_ns_scanned.is_empty() {
                self.custom_ns_values.clear();
                self.custom_ns_scanned.clear();
                self.refresh_ns_items(window, cx);
            }
            return;
        }
        let context = ctx.to_string();
        let scan = Backend::global(cx).request(async move |pool| {
            let client = pool.client(Some(&context)).await?;
            custom_namespaces::label_values(client, pairs)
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
                let Ok(scanned) = res else {
                    return;
                };
                this.custom_ns_scanned = scanned;
                let values = this.values_by_name();
                if values != this.custom_ns_values {
                    this.custom_ns_values = values;
                    this.refresh_ns_items(window, cx);
                }
                cx.notify();
            });
        }));
    }

    /// The discovered kinds of the active cluster, once discovery is done.
    pub(crate) fn discovered(&self) -> Option<&[ApiResourceInfo]> {
        match &self.api_resources {
            ApiResources::Loaded(list) => Some(list),
            _ => None,
        }
    }

    /// The values found for each custom namespace, by name, from what was
    /// scanned so far.
    fn values_by_name(
        &self,
    ) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
        let discovered = self.discovered();
        self.custom_ns_defs
            .iter()
            .map(|d| {
                let (values, _) = values_for(d, discovered, &self.custom_ns_scanned);
                (d.name.clone(), values)
            })
            .collect()
    }

    /// Discovery of the active cluster just finished: scan again when a
    /// custom namespace adds kinds, which the scan on connect could not
    /// know yet.
    pub(crate) fn custom_namespaces_discovered(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.custom_ns_defs.iter().any(|d| !d.resources.is_empty()) {
            self.custom_ns_scan = None;
            self.scan_custom_namespaces(window, cx);
        }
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
