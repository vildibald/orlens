//! "Custom Filters" dialog: edit the `[[filters]]` of settings.toml and the
//! active context's `context_filters` (name, scope, order, selectors,
//! namespaces, name pattern and kinds of each filter), each field checked
//! as it is typed. Also the filters' state on [`AppShell`]: compiling them
//! and probing which kinds hold matching objects.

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

use super::sections_editor::{MatcherRow, Scope, matches_text, value};
use super::selector_builder::{SelectorBuilder, SelectorChanged, SelectorKind};
use super::theme::{ICON_BUTTON, dpx, tokens, zpx};
use crate::app::{ApiResources, AppShell};
use crate::backend::Backend;
use crate::backend::discovery::ApiResourceInfo;
use crate::backend::filters::{self, FILTER_NAV_PREFIX};
use crate::backend::sections::{CompiledMatcher, Pattern, first_line};
use crate::settings::{AppSettings, FilterSection, ResourceMatcher, SidebarTab};

/// Which kinds of a custom filter hold objects it passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterHits {
    /// `checked` kinds are being listed.
    Scanning { checked: usize },
    /// The nav ids of the kinds with objects, of `checked` kinds listed.
    Done { kinds: Vec<String>, checked: usize },
    /// Listing failed (e.g. the cluster is unreachable).
    Failed(String),
}

/// What the editor opens on.
#[derive(Clone, Debug)]
pub enum Start {
    All,
    /// Focus the name of the filter with this name.
    Filter(String),
    /// Add a new filter looking in this kind and focus its name.
    New(ResourceMatcher),
}

struct FilterRow {
    scope: Scope,
    name: Entity<InputState>,
    labels: Entity<SelectorBuilder>,
    fields: Entity<SelectorBuilder>,
    namespaces: Entity<InputState>,
    object_name: Entity<InputState>,
    resources: Vec<MatcherRow>,
}

impl FilterRow {
    /// The filter as edited; kinds with every field blank are left out.
    fn value(&self, cx: &App) -> FilterSection {
        let text = |input: &Entity<InputState>| value(input, cx).unwrap_or_default();
        FilterSection {
            name: text(&self.name),
            label_selector: self.labels.read(cx).value(cx),
            field_selector: self.fields.read(cx).value(cx),
            namespaces: split_namespaces(&text(&self.namespaces)),
            object_name: text(&self.object_name),
            resources: self
                .resources
                .iter()
                .map(|m| m.matcher(cx))
                .filter(|m| m.group.is_some() || m.version.is_some() || m.kind.is_some())
                .collect(),
        }
    }
}

/// The namespaces of a comma- or space-separated list.
fn split_namespaces(s: &str) -> Vec<String> {
    s.split([',', ' '])
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect()
}

pub struct FiltersEditor {
    shell: WeakEntity<AppShell>,
    /// The active context, whose own filters are edited too.
    context: Option<SharedString>,
    filters: Vec<FilterRow>,
    /// Why the last save was refused.
    error: Option<String>,
    /// Name input to focus on the first frame.
    focus: Option<Entity<InputState>>,
    subs: Vec<Subscription>,
}

impl FiltersEditor {
    pub fn new(
        shell: WeakEntity<AppShell>,
        context: Option<SharedString>,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            shell,
            context,
            filters: Vec::new(),
            error: None,
            focus: None,
            subs: Vec::new(),
        };
        let settings = AppSettings::get(cx).clone();
        for f in &settings.filters {
            this.push_filter(Scope::Global, f, window, cx);
        }
        if let Some(own) = this
            .context
            .as_ref()
            .and_then(|c| settings.context_filters.get(c.as_ref()))
        {
            for f in own {
                this.push_filter(Scope::Cluster, f, window, cx);
            }
        }
        this.focus = match start {
            Start::All => None,
            Start::Filter(name) => this
                .filters
                .iter()
                .find(|f| f.name.read(cx).value().trim() == name)
                .map(|f| f.name.clone()),
            Start::New(m) => {
                let new = FilterSection {
                    resources: vec![m],
                    ..FilterSection::default()
                };
                this.push_filter(Scope::Global, &new, window, cx);
                this.filters.last().map(|f| f.name.clone())
            }
        };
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

    /// A selector builder that re-renders the editor as it changes.
    fn selector(
        &mut self,
        kind: SelectorKind,
        src: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SelectorBuilder> {
        let builder = cx.new(|cx| SelectorBuilder::new(kind, src, window, cx));
        self.subs
            .push(cx.subscribe(&builder, |this, _, _: &SelectorChanged, cx| {
                this.error = None;
                cx.notify();
            }));
        builder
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

    fn push_filter(
        &mut self,
        scope: Scope,
        f: &FilterSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.input(&f.name, "Filter name", window, cx);
        let labels = self.selector(SelectorKind::Labels, &f.label_selector, window, cx);
        let fields = self.selector(SelectorKind::Fields, &f.field_selector, window, cx);
        let namespaces = self.input(
            &f.namespaces.join(", "),
            "Namespaces, e.g. prod, staging (blank = picked)",
            window,
            cx,
        );
        let object_name = self.input(
            &f.object_name,
            "Name: wildcard (web-*) or /regex/",
            window,
            cx,
        );
        let resources = f
            .resources
            .iter()
            .map(|m| self.matcher_row(m, window, cx))
            .collect();
        self.filters.push(FilterRow {
            scope,
            name,
            labels,
            fields,
            namespaces,
            object_name,
            resources,
        });
    }

    /// The filters of `scope` as edited.
    fn value(&self, scope: Scope, cx: &App) -> Vec<FilterSection> {
        self.filters
            .iter()
            .filter(|f| f.scope == scope)
            .map(|f| f.value(cx))
            .collect()
    }

    /// Save the filters; returns whether the dialog may close.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let global = self.value(Scope::Global, cx);
        let own = self.value(Scope::Cluster, cx);
        let all: Vec<FilterSection> = global.iter().chain(&own).cloned().collect();
        if all.iter().any(|f| f.name.trim().is_empty()) {
            self.error = Some("Every filter needs a name.".to_owned());
            cx.notify();
            return false;
        }
        if let Some(e) = filters::compile(&all).1.into_iter().next() {
            self.error = Some(e);
            cx.notify();
            return false;
        }
        let context = self.context.clone();
        let res =
            AppSettings::set_all_filters(cx, global, context.as_ref().map(|c| (c.as_ref(), own)));
        let _ = self.shell.update(cx, |shell, cx| {
            shell.filters_changed(res, window, cx);
        });
        true
    }

    /// A labelled input with its problem, if any, below it.
    fn field(
        label: &'static str,
        input: &Entity<InputState>,
        problem: Option<String>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        Self::labelled(label, Input::new(input).small(), problem, cx)
    }

    /// `content` with a label to its left and its problem, if any, below.
    fn labelled(
        label: &'static str,
        content: impl IntoElement,
        problem: Option<String>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .w(zpx(110.))
                            .flex_shrink_0()
                            .pt_1()
                            .text_color(t.text_muted)
                            .child(label),
                    )
                    .child(div().flex_1().min_w_0().child(content)),
            )
            .when_some(problem, |d, e| {
                d.child(div().pl(zpx(118.)).text_xs().text_color(t.danger).child(e))
            })
    }

    fn render_matcher(
        &self,
        fi: usize,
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
                        Button::new(("remove-filter-kind", fi * 1000 + mi))
                            .with_size(ICON_BUTTON)
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip("Remove kind")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.filters[fi].resources.remove(mi);
                                cx.notify();
                            })),
                    ),
            )
            .when_some(status, |d, (text, color)| {
                d.child(div().pl_1().text_xs().text_color(color).child(text))
            })
    }

    #[allow(clippy::too_many_lines)]
    fn render_filter(&self, fi: usize, f: &FilterRow, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let last = self.filters.len() - 1;
        let icon_button = |id: &'static str, icon: IconName, tip: &'static str| {
            Button::new((id, fi))
                .with_size(ICON_BUTTON)
                .ghost()
                .icon(Icon::new(icon))
                .tooltip(tip)
        };
        let text = |input: &Entity<InputState>| value(input, cx);
        let name = text(&f.object_name).and_then(|s| {
            Pattern::compile(&s)
                .err()
                .map(|e| first_line(&e.to_string()).to_owned())
        });
        let all_kinds = f.resources.iter().all(|m| {
            let m = m.matcher(cx);
            m.group.is_none() && m.version.is_none() && m.kind.is_none()
        });
        v_flex()
            .gap_2()
            .p_2()
            .rounded(px(6.))
            .border_1()
            .border_color(t.separator)
            .child(
                h_flex()
                    .gap_1()
                    .child(div().flex_1().min_w_0().child(Input::new(&f.name).small()))
                    .when_some(self.context.clone(), |d, ctx| {
                        let (label, tip) = match f.scope {
                            Scope::Global => ("All clusters", "Shown in every cluster".to_owned()),
                            Scope::Cluster => ("This cluster", format!("Shown only in {ctx}")),
                        };
                        d.child(
                            Button::new(("filter-scope", fi))
                                .small()
                                .outline()
                                .label(label)
                                .tooltip(tip)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let row = &mut this.filters[fi];
                                    row.scope = match row.scope {
                                        Scope::Global => Scope::Cluster,
                                        Scope::Cluster => Scope::Global,
                                    };
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        icon_button("filter-up", IconName::ArrowUp, "Move up")
                            .disabled(fi == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.filters.swap(fi, fi - 1);
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("filter-down", IconName::ArrowDown, "Move down")
                            .disabled(fi == last)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.filters.swap(fi, fi + 1);
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("filter-remove", IconName::Delete, "Remove filter").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.filters.remove(fi);
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(Self::labelled("Labels", f.labels.clone(), None, cx))
            .child(Self::labelled("Fields", f.fields.clone(), None, cx))
            .child(Self::field("Namespaces", &f.namespaces, None, cx))
            .child(Self::field("Name", &f.object_name, name, cx))
            .child(div().text_color(t.text_muted).child(if all_kinds {
                "Kinds: none named, so every kind the cluster serves. Group, version \
                 and kind each take a wildcard (*, ?) or a /regex/."
            } else {
                "Kinds: group, version and kind each take a wildcard (*, ?) or a \
                 /regex/; a blank field matches anything, the core group is \"core\"."
            }))
            .children(
                f.resources
                    .iter()
                    .enumerate()
                    .map(|(mi, row)| self.render_matcher(fi, mi, row, cx)),
            )
            .child(
                h_flex().child(
                    Button::new(("add-filter-kind", fi))
                        .small()
                        .ghost()
                        .icon(IconName::Plus)
                        .label("Add kind")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let row = this.matcher_row(&ResourceMatcher::default(), window, cx);
                            row.kind.update(cx, |s, cx| s.focus(window, cx));
                            this.filters[fi].resources.push(row);
                            cx.notify();
                        })),
                ),
            )
    }
}

impl Render for FiltersEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(input) = self.focus.take() {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        let t = tokens(cx);
        v_flex()
            .gap_2()
            .child(div().text_color(t.text_muted).child(
                "A filter lists the objects that match its label and field selectors \
                 (built one requirement per row, or typed in Kubernetes syntax), \
                 namespaces and name, one sidebar item per kind \
                 that has any. Kinds take wildcard patterns (*, ?) or a /regex/; with \
                 none, every kind is searched. Filters don't move kinds out of the \
                 Resources tab.",
            ))
            .child(
                v_flex()
                    .id("filters-editor")
                    .max_h(zpx(520.))
                    .overflow_y_scroll()
                    .gap_2()
                    .children(
                        self.filters
                            .iter()
                            .enumerate()
                            .map(|(fi, f)| self.render_filter(fi, f, cx)),
                    )
                    .when(self.filters.is_empty(), |d| {
                        d.child(div().text_color(t.text_muted).child("No filters yet."))
                    }),
            )
            .child(
                h_flex().child(
                    Button::new("add-filter")
                        .small()
                        .outline()
                        .icon(IconName::Plus)
                        .label("Add filter")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.push_filter(Scope::Global, &FilterSection::default(), window, cx);
                            this.focus = this.filters.last().map(|f| f.name.clone());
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
    /// Compile the filters in the settings, reporting skipped entries,
    /// and probe them again.
    pub fn compile_filters(&mut self, window: &Window, cx: &mut Context<Self>) {
        let active = self.active_context.clone();
        let all = AppSettings::get(cx).filters_for(active.as_deref());
        let (compiled, errors) = filters::compile(&all);
        self.custom_filters = compiled;
        self.filter_hits.clear();
        self.filter_probes.clear();
        self.probe_filters(None, cx);
        if !errors.is_empty() {
            let msg = errors.join("\n");
            cx.defer_in(window, move |_, window, cx| {
                window.push_notification(
                    Notification::warning(msg).title("Some [[filters]] entries were skipped"),
                    cx,
                );
            });
        }
        cx.notify();
    }

    /// Find which kinds hold objects each filter (or only the one named
    /// `only`) passes, once discovery is done.
    pub fn probe_filters(&mut self, only: Option<&str>, cx: &mut Context<Self>) {
        let ApiResources::Loaded(list) = &self.api_resources else {
            return;
        };
        let Some(ctx) = self.active_context.clone() else {
            return;
        };
        let jobs: Vec<(String, Vec<ApiResourceInfo>, _)> = self
            .custom_filters
            .iter()
            .filter(|f| only.is_none_or(|n| n == f.name))
            .map(|f| {
                let kinds = f.kinds(list).into_iter().cloned().collect();
                (f.name.clone(), kinds, f.filter.clone())
            })
            .collect();
        for (name, kinds, filter) in jobs {
            let checked = kinds.len();
            let context = ctx.to_string();
            let probe = Backend::global(cx).request(async move |pool| {
                let client = pool.client(Some(&context)).await?;
                filters::probe(client, kinds, filter)
                    .await
                    .map_err(anyhow::Error::msg)
            });
            let (ctx, key) = (ctx.clone(), name.clone());
            let task = cx.spawn(async move |this, cx| {
                let res = probe.await;
                let _ = this.update(cx, |this, cx| {
                    if this.active_context.as_ref() != Some(&ctx) {
                        return;
                    }
                    let hits = match res {
                        Ok(kinds) => FilterHits::Done { kinds, checked },
                        Err(e) => FilterHits::Failed(format!("{e:#}")),
                    };
                    this.filter_hits.insert(key, hits);
                    cx.notify();
                });
            });
            self.filter_hits
                .insert(name.clone(), FilterHits::Scanning { checked });
            // Replacing a running probe drops, so stops, it.
            self.filter_probes.insert(name, task);
        }
        cx.notify();
    }

    /// The filters were just saved with result `res`: report a failed save,
    /// show them, and refresh a view through one.
    pub fn filters_changed(
        &mut self,
        res: anyhow::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = res {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Custom filters not saved"),
                cx,
            );
        }
        self.compile_filters(window, cx);
        if self.nav_selected.starts_with(FILTER_NAV_PREFIX) {
            self.restart_watch(window, cx);
        }
    }

    /// Remove the filter named `name`, global or of the active context.
    pub fn remove_filter(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let settings = AppSettings::get(cx);
        let mut global = settings.filters.clone();
        let mut own = self
            .active_context
            .as_deref()
            .and_then(|c| settings.context_filters.get(c))
            .cloned()
            .unwrap_or_default();
        global.retain(|f| f.name.trim() != name);
        own.retain(|f| f.name.trim() != name);
        let ctx = self.active_context.clone();
        let res = AppSettings::set_all_filters(cx, global, ctx.as_ref().map(|c| (c.as_ref(), own)));
        self.filters_changed(res, window, cx);
    }

    /// Show sidebar tab `tab`, remembering it.
    pub fn set_sidebar_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        if self.sidebar_tab != tab {
            self.sidebar_tab = tab;
            self.persist_layout(cx);
            cx.notify();
        }
    }

    /// Open the filters editor at `start`.
    pub fn open_filters_editor(&self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let context = self.active_context.clone();
        let editor = cx.new(|cx| FiltersEditor::new(shell, context, start, window, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            let on_ok = editor.clone();
            dialog
                .title("Custom Filters")
                .w(dpx(760., window, cx))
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

#[cfg(test)]
mod tests {
    #![allow(
        clippy::future_not_send,
        clippy::too_many_lines,
        clippy::large_futures,
        clippy::needless_pass_by_ref_mut
    )]
    use super::{FilterHits, Start, split_namespaces};
    use crate::backend::filters;
    use crate::settings::{AppSettings, FilterSection, ResourceMatcher};
    use crate::ui::testutil::{settle, shell_on_pod};

    #[gpui::test]
    async fn filters_find_kinds_and_filter_tables(cx: &mut gpui::TestAppContext) {
        filter_scenario(cx).await;
    }

    /// Wait until filter `name` has been probed; its hits.
    async fn hits(
        vcx: &mut gpui::VisualTestContext,
        app: &gpui::Entity<crate::app::AppShell>,
        name: &str,
    ) -> Vec<String> {
        for _ in 0..120 {
            let done = app.read_with(vcx, |shell, _| match shell.filter_hits.get(name) {
                Some(FilterHits::Done { kinds, .. }) => Some(kinds.clone()),
                Some(FilterHits::Failed(e)) => panic!("probe failed: {e}"),
                _ => None,
            });
            if let Some(kinds) = done {
                return kinds;
            }
            settle(vcx, 250).await;
        }
        panic!("filter {name} never probed")
    }

    async fn filter_scenario(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, _uid)) = shell_on_pod(cx, "filters", "flt-pod", "sleep 3600").await
        else {
            return;
        };
        // Every kind, by label: only pods carry app=flt-pod.
        let by_label = FilterSection {
            name: "Mine".into(),
            label_selector: "app=flt-pod".into(),
            ..FilterSection::default()
        };
        // A field only pods index, in one namespace, by name pattern.
        let running = FilterSection {
            name: "Running".into(),
            field_selector: "status.phase=Running".into(),
            namespaces: vec!["default".into()],
            object_name: "flt-*".into(),
            resources: vec![ResourceMatcher {
                kind: Some("Pod".into()),
                ..ResourceMatcher::default()
            }],
            ..FilterSection::default()
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            let res = AppSettings::set_all_filters(cx, vec![by_label, running], None);
            shell.filters_changed(res, window, cx);
            assert_eq!(shell.custom_filters.len(), 2);
        });
        assert_eq!(hits(&mut vcx, &app, "Mine").await, ["api:/pods"]);
        assert_eq!(hits(&mut vcx, &app, "Running").await, ["api:/pods"]);

        // Its Pods item lists only the labelled pod, without moving Pods
        // out of the Resources tab.
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.select_nav(
                filters::nav_id("Mine", "Pods").into(),
                "Pods · Mine".into(),
                window,
                cx,
            );
            assert_eq!(shell.base_nav(), "Pods");
            assert!(shell.active_filter().is_some());
        });
        let mut counts = None;
        for _ in 0..60 {
            settle(&mut vcx, 250).await;
            counts = app.read_with(&vcx, |shell, cx| {
                shell
                    .view
                    .synced(cx)
                    .then(|| shell.view.counts(cx))
                    .flatten()
            });
            if counts.is_some() {
                break;
            }
        }
        assert_eq!(counts, Some((1, 0)));
        app.read_with(&vcx, |shell, cx| {
            assert!(shell.view.find_uid("default", "flt-pod", cx).is_some());
            assert_eq!(shell.pinned_namespaces(), None);
        });

        // The namespaces of "Running" pin the view.
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.select_nav(
                filters::nav_id("Running", "Pods").into(),
                "Pods · Running".into(),
                window,
                cx,
            );
            assert_eq!(shell.pinned_namespaces(), Some(vec!["default".to_owned()]));
        });

        for start in [
            Start::All,
            Start::Filter("Mine".into()),
            Start::New(ResourceMatcher::default()),
        ] {
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.open_filters_editor(start, window, cx);
            });
            settle(&mut vcx, 400).await;
            vcx.simulate_keystrokes("escape");
            settle(&mut vcx, 200).await;
        }

        // A selector nothing matches finds no kinds; removing the filter
        // leaves its view empty.
        app.update_in(&mut vcx, |shell, window, cx| {
            let none = FilterSection {
                name: "Mine".into(),
                label_selector: "app=no-such-app".into(),
                ..FilterSection::default()
            };
            let res = AppSettings::set_all_filters(cx, vec![none], None);
            shell.filters_changed(res, window, cx);
        });
        assert_eq!(hits(&mut vcx, &app, "Mine").await, Vec::<String>::new());
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.remove_filter("Mine", window, cx);
            assert!(shell.custom_filters.is_empty());
            assert!(shell.active_filter().is_none());
        });
        settle(&mut vcx, 300).await;
    }

    #[test]
    fn namespaces_split_on_commas_and_spaces() {
        assert_eq!(split_namespaces(" a, b  c,,"), ["a", "b", "c"]);
        assert_eq!(split_namespaces("  "), Vec::<String>::new());
    }
}
