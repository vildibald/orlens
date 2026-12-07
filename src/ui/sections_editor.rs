//! "Sidebar Sections" dialog: edit the `[[sections]]` of settings.toml and
//! the active context's `context_sections` (name, scope, order and resource
//! matchers of each section), with each matcher
//! checked as it is typed and its matches in the current cluster shown.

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

use crate::ui::theme::ICON_BUTTON;

use super::theme::{dpx, tokens, zpx};
use crate::app::{ApiResources, AppShell};
use crate::backend::discovery::group_label;
use crate::backend::sections::{self, CompiledMatcher};
use crate::settings::{AppSettings, ResourceMatcher, SidebarSection};

/// At most this many matched kinds are named under a matcher.
const SHOWN_MATCHES: usize = 6;

/// Which clusters a section is shown in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Every cluster.
    Global,
    /// Only the cluster that was active when the section was edited.
    Cluster,
}

/// What the editor opens on.
#[derive(Clone, Debug)]
pub enum Start {
    All,
    /// Focus the name of the first section with this name.
    Section(String),
    /// Add a new section holding this matcher and focus its name.
    New(ResourceMatcher),
}

pub struct MatcherRow {
    pub group: Entity<InputState>,
    pub version: Entity<InputState>,
    pub kind: Entity<InputState>,
}

struct SectionRow {
    scope: Scope,
    name: Entity<InputState>,
    resources: Vec<MatcherRow>,
}

pub struct SectionsEditor {
    shell: WeakEntity<AppShell>,
    /// The active context, whose own sections are edited too.
    context: Option<SharedString>,
    sections: Vec<SectionRow>,
    /// Why the last save was refused.
    error: Option<String>,
    /// Name input to focus on the first frame.
    focus: Option<Entity<InputState>>,
    subs: Vec<Subscription>,
}

/// An input's value; blank = `None`.
pub fn value(input: &Entity<InputState>, cx: &App) -> Option<String> {
    let v = input.read(cx).value().trim().to_owned();
    (!v.is_empty()).then_some(v)
}

impl MatcherRow {
    pub fn matcher(&self, cx: &App) -> ResourceMatcher {
        ResourceMatcher {
            group: value(&self.group, cx),
            version: value(&self.version, cx),
            kind: value(&self.kind, cx),
        }
    }
}

impl SectionsEditor {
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
            sections: Vec::new(),
            error: None,
            focus: None,
            subs: Vec::new(),
        };
        let settings = AppSettings::get(cx).clone();
        for s in &settings.sections {
            this.push_section(Scope::Global, s, window, cx);
        }
        if let Some(own) = this
            .context
            .as_ref()
            .and_then(|c| settings.context_sections.get(c.as_ref()))
        {
            for s in own {
                this.push_section(Scope::Cluster, s, window, cx);
            }
        }
        this.focus = match start {
            Start::All => None,
            Start::Section(name) => this
                .sections
                .iter()
                .find(|s| s.name.read(cx).value().trim() == name)
                .map(|s| s.name.clone()),
            Start::New(m) => {
                this.push_section(
                    Scope::Global,
                    &SidebarSection {
                        name: String::new(),
                        resources: vec![m],
                    },
                    window,
                    cx,
                );
                this.sections.last().map(|s| s.name.clone())
            }
        };
        this
    }

    /// An input that re-renders the editor as it changes.
    fn input(
        &mut self,
        text: Option<&str>,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(text.unwrap_or_default().to_owned())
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

    fn matcher_row(
        &mut self,
        m: &ResourceMatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MatcherRow {
        MatcherRow {
            group: self.input(
                m.group.as_deref(),
                "Group, e.g. *.cert-manager.io",
                window,
                cx,
            ),
            version: self.input(m.version.as_deref(), "Version", window, cx),
            kind: self.input(m.kind.as_deref(), "Kind", window, cx),
        }
    }

    fn push_section(
        &mut self,
        scope: Scope,
        s: &SidebarSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.input(Some(&s.name), "Section name", window, cx);
        let resources = s
            .resources
            .iter()
            .map(|m| self.matcher_row(m, window, cx))
            .collect();
        self.sections.push(SectionRow {
            scope,
            name,
            resources,
        });
    }

    /// The sections of `scope` as edited; matchers with every field blank
    /// are left out.
    fn value(&self, scope: Scope, cx: &App) -> Vec<SidebarSection> {
        self.sections
            .iter()
            .filter(|s| s.scope == scope)
            .map(|s| SidebarSection {
                name: value(&s.name, cx).unwrap_or_default(),
                resources: s
                    .resources
                    .iter()
                    .map(|m| m.matcher(cx))
                    .filter(|m| m.group.is_some() || m.version.is_some() || m.kind.is_some())
                    .collect(),
            })
            .collect()
    }

    /// Why the sections can't be saved, if they can't.
    fn problem(sections: &[SidebarSection]) -> Option<String> {
        if sections.iter().any(|s| s.name.trim().is_empty()) {
            return Some("Every section needs a name.".to_owned());
        }
        let (_, errors) = sections::compile(sections);
        errors.into_iter().next()
    }

    /// Save the sections; returns whether the dialog may close.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let global = self.value(Scope::Global, cx);
        let own = self.value(Scope::Cluster, cx);
        if let Some(e) = Self::problem(&global).or_else(|| Self::problem(&own)) {
            self.error = Some(e);
            cx.notify();
            return false;
        }
        let context = self.context.clone();
        let res =
            AppSettings::set_all_sections(cx, global, context.as_ref().map(|c| (c.as_ref(), own)));
        let _ = self.shell.update(cx, |shell, cx| {
            shell.sections_changed(res, window, cx);
        });
        true
    }

    fn render_matcher(
        &self,
        si: usize,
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
                Ok(m) => self.matches_text(&m, cx).map(|s| (s, t.text_muted)),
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
                        Button::new(("remove-matcher", si * 1000 + mi))
                            .with_size(ICON_BUTTON)
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip("Remove resource")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sections[si].resources.remove(mi);
                                cx.notify();
                            })),
                    ),
            )
            .when_some(status, |d, (text, color)| {
                d.child(div().pl_1().text_xs().text_color(color).child(text))
            })
    }

    /// What `m` matches in the active cluster, if discovery is done.
    fn matches_text(&self, m: &CompiledMatcher, cx: &App) -> Option<String> {
        matches_text(&self.shell, m, cx)
    }

    fn render_section(&self, si: usize, s: &SectionRow, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let last = self.sections.len() - 1;
        let icon_button = |id: &'static str, icon: IconName, tip: &'static str| {
            Button::new((id, si))
                .with_size(ICON_BUTTON)
                .ghost()
                .icon(Icon::new(icon))
                .tooltip(tip)
        };
        v_flex()
            .gap_2()
            .p_2()
            .rounded(px(6.))
            .border_1()
            .border_color(t.separator)
            .child(
                h_flex()
                    .gap_1()
                    .child(div().flex_1().min_w_0().child(Input::new(&s.name).small()))
                    .when_some(self.context.clone(), |d, ctx| {
                        let (label, tip) = match s.scope {
                            Scope::Global => ("All clusters", "Shown in every cluster".to_owned()),
                            Scope::Cluster => ("This cluster", format!("Shown only in {ctx}")),
                        };
                        d.child(
                            Button::new(("section-scope", si))
                                .small()
                                .outline()
                                .label(label)
                                .tooltip(tip)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let row = &mut this.sections[si];
                                    row.scope = match row.scope {
                                        Scope::Global => Scope::Cluster,
                                        Scope::Cluster => Scope::Global,
                                    };
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        icon_button("section-up", IconName::ArrowUp, "Move up")
                            .disabled(si == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sections.swap(si, si - 1);
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("section-down", IconName::ArrowDown, "Move down")
                            .disabled(si == last)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sections.swap(si, si + 1);
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("section-remove", IconName::Delete, "Remove section").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.sections.remove(si);
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .children(
                s.resources
                    .iter()
                    .enumerate()
                    .map(|(mi, row)| self.render_matcher(si, mi, row, cx)),
            )
            .child(
                h_flex().child(
                    Button::new(("add-matcher", si))
                        .small()
                        .ghost()
                        .icon(IconName::Plus)
                        .label("Add resource")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let row = this.matcher_row(&ResourceMatcher::default(), window, cx);
                            row.kind.update(cx, |s, cx| s.focus(window, cx));
                            this.sections[si].resources.push(row);
                            cx.notify();
                        })),
                ),
            )
    }
}

/// What `m` matches in `shell`'s cluster, if discovery is done.
pub fn matches_text(shell: &WeakEntity<AppShell>, m: &CompiledMatcher, cx: &App) -> Option<String> {
    let shell = shell.upgrade()?;
    let ApiResources::Loaded(list) = &shell.read(cx).api_resources else {
        return None;
    };
    let hits: Vec<String> = list
        .iter()
        .filter(|r| m.matches(r))
        .map(|r| format!("{} ({})", r.kind, group_label(&r.group)))
        .collect();
    Some(match hits.len() {
        0 => "Matches nothing in this cluster".to_owned(),
        n if n <= SHOWN_MATCHES => format!("Matches {}", hits.join(", ")),
        n => format!(
            "Matches {}, … ({n} in all)",
            hits[..SHOWN_MATCHES].join(", ")
        ),
    })
}

impl Render for SectionsEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(input) = self.focus.take() {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        let t = tokens(cx);
        v_flex()
            .gap_2()
            .child(div().text_color(t.text_muted).child(
                "Each field takes a wildcard pattern (*, ?) or a /regex/; a blank field \
                 matches anything, and the core group is \"core\". A resource is listed in \
                 the first section that matches it. Name a section like a built-in group \
                 (Workloads, Config, Network, Storage) to add to that group.",
            ))
            .child(
                v_flex()
                    .id("sections-editor")
                    .max_h(zpx(480.))
                    .overflow_y_scroll()
                    .gap_2()
                    .children(
                        self.sections
                            .iter()
                            .enumerate()
                            .map(|(si, s)| self.render_section(si, s, cx)),
                    )
                    .when(self.sections.is_empty(), |d| {
                        d.child(div().text_color(t.text_muted).child("No sections yet."))
                    }),
            )
            .child(
                h_flex().child(
                    Button::new("add-section")
                        .small()
                        .outline()
                        .icon(IconName::Plus)
                        .label("Add section")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.push_section(
                                Scope::Global,
                                &SidebarSection {
                                    name: String::new(),
                                    resources: vec![ResourceMatcher::default()],
                                },
                                window,
                                cx,
                            );
                            this.focus = this.sections.last().map(|s| s.name.clone());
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
    /// Compile the sections in the settings, reporting skipped entries.
    pub fn compile_sections(&mut self, window: &Window, cx: &mut Context<Self>) {
        let active = self.active_context.clone();
        let all = AppSettings::get(cx).sections_for(active.as_deref());
        let (compiled, errors) = sections::compile(&all);
        self.custom_sections = compiled;
        if !errors.is_empty() {
            let msg = errors.join("\n");
            cx.defer_in(window, move |_, window, cx| {
                window.push_notification(
                    Notification::warning(msg).title("Some [[sections]] entries were skipped"),
                    cx,
                );
            });
        }
        cx.notify();
    }

    /// The sections were just saved with result `res`: report a failed
    /// save and show them.
    pub fn sections_changed(
        &mut self,
        res: anyhow::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = res {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Sidebar sections not saved"),
                cx,
            );
        }
        self.compile_sections(window, cx);
    }

    /// Add `matcher` to the section at `index` in the list of `scope`.
    pub fn add_to_section(
        &mut self,
        scope: Scope,
        index: usize,
        matcher: ResourceMatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mut global, mut own) = self.section_lists(cx);
        let list = match scope {
            Scope::Global => &mut global,
            Scope::Cluster => &mut own,
        };
        let Some(section) = list.get_mut(index) else {
            return;
        };
        if !section.resources.contains(&matcher) {
            section.resources.push(matcher);
        }
        let res = self.save_section_lists(global, own, cx);
        self.sections_changed(res, window, cx);
    }

    /// Remove every section named `name`, global or of the active context.
    pub fn remove_section(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (mut global, mut own) = self.section_lists(cx);
        global.retain(|s| s.name.trim() != name);
        own.retain(|s| s.name.trim() != name);
        let res = self.save_section_lists(global, own, cx);
        self.sections_changed(res, window, cx);
    }

    /// The global sections and those of the active context alone.
    fn section_lists(&self, cx: &App) -> (Vec<SidebarSection>, Vec<SidebarSection>) {
        let settings = AppSettings::get(cx);
        let own = self
            .active_context
            .as_deref()
            .and_then(|c| settings.context_sections.get(c))
            .cloned()
            .unwrap_or_default();
        (settings.sections.clone(), own)
    }

    fn save_section_lists(
        &self,
        global: Vec<SidebarSection>,
        own: Vec<SidebarSection>,
        cx: &mut App,
    ) -> anyhow::Result<()> {
        let ctx = self.active_context.clone();
        AppSettings::set_all_sections(cx, global, ctx.as_ref().map(|c| (c.as_ref(), own)))
    }

    /// Open the sections editor at `start`.
    pub fn open_sections_editor(&self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let context = self.active_context.clone();
        let editor = cx.new(|cx| SectionsEditor::new(shell, context, start, window, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            let on_ok = editor.clone();
            dialog
                .title("Sidebar Sections")
                .w(dpx(720., window, cx))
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
        clippy::items_after_statements,
        clippy::semicolon_if_nothing_returned,
        clippy::redundant_closure_for_method_calls,
        clippy::default_trait_access,
        clippy::large_futures,
        clippy::needless_pass_by_ref_mut,
        clippy::doc_markdown
    )]
    use super::{Scope, Start};
    use crate::settings::{AppSettings, ResourceMatcher, SidebarSection};
    use crate::ui::testutil::{settle, shell_on_pod};

    // The scenario is a plain fn: `#[gpui::test]` overflows rustc's stack on
    // long bodies.
    #[gpui::test]
    async fn custom_sections_are_added_edited_and_removed(cx: &mut gpui::TestAppContext) {
        edit_sections(cx).await;
    }

    fn matcher(kind: &str) -> ResourceMatcher {
        ResourceMatcher {
            group: Some("apps".into()),
            version: None,
            kind: Some(kind.into()),
        }
    }

    async fn edit_sections(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, _uid)) =
            shell_on_pod(cx, "sections", "sec-pod", "sleep 3600").await
        else {
            return;
        };
        let section = SidebarSection {
            name: "Mine".into(),
            resources: vec![matcher("Deployment")],
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            let res = AppSettings::set_all_sections(cx, vec![section.clone()], None);
            shell.sections_changed(res, window, cx);
            assert_eq!(shell.custom_sections.len(), 1);
            shell.add_to_section(Scope::Global, 0, matcher("StatefulSet"), window, cx);
            shell.add_to_section(Scope::Global, 0, matcher("StatefulSet"), window, cx);
            shell.add_to_section(Scope::Global, 9, matcher("Job"), window, cx);
        });
        app.read_with(&vcx, |_, cx| {
            assert_eq!(AppSettings::get(cx).sections[0].resources.len(), 2);
        });
        for start in [
            Start::All,
            Start::Section("Mine".into()),
            Start::New(matcher("DaemonSet")),
        ] {
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.open_sections_editor(start, window, cx)
            });
            settle(&mut vcx, 600).await;
            vcx.simulate_keystrokes("escape");
            settle(&mut vcx, 200).await;
        }
        // A section with a bad pattern is skipped with a warning.
        app.update_in(&mut vcx, |shell, window, cx| {
            let bad = SidebarSection {
                name: "Bad".into(),
                resources: vec![ResourceMatcher {
                    group: Some("/(/".into()),
                    ..Default::default()
                }],
            };
            let res = AppSettings::set_all_sections(cx, vec![bad], None);
            shell.sections_changed(res, window, cx);
            shell.remove_section("Mine", window, cx);
            shell.remove_section("Bad", window, cx);
            assert!(shell.custom_sections.is_empty());
        });
        settle(&mut vcx, 300).await;
    }
}
