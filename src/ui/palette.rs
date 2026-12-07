//! Search Everywhere: a JetBrains-style palette over resource kinds, the
//! open table's objects, app actions and contexts, ranked by a fuzzy match.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::tab::{Tab, TabBar};
#[allow(unused_imports)]
use gpui_kit::component::{IndexPath, Sizable as _, StyledExt as _, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::keymap::{self, ACTIONS, ActionInfo};
use super::sidebar;
use super::theme::{Tokens, dpx, tokens, zpx};
use crate::app::{ApiResources, AppShell, Contexts};
use crate::backend::store::Uid;
use crate::settings::AppSettings;
use crate::ui::resource_table::builtin_nav;

/// Rows of the open table offered at most.
const MAX_OBJECTS: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    All,
    Kinds,
    Objects,
    Actions,
}

const MODES: [(Mode, &str); 4] = [
    (Mode::All, "All"),
    (Mode::Kinds, "Kinds"),
    (Mode::Objects, "Objects"),
    (Mode::Actions, "Actions"),
];

impl Mode {
    const fn placeholder(self) -> &'static str {
        match self {
            Self::All => "Search kinds, objects, actions and contexts…",
            Self::Kinds => "Go to resource kind…",
            Self::Objects => "Go to object in the open table…",
            Self::Actions => "Find action…",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    Kinds,
    Objects,
    Actions,
    Contexts,
}

impl Group {
    const fn heading(self) -> &'static str {
        match self {
            Self::Kinds => "Resource kinds",
            Self::Objects => "Objects",
            Self::Actions => "Actions",
            Self::Contexts => "Contexts",
        }
    }

    const fn shown_in(self, mode: Mode) -> bool {
        matches!(
            (mode, self),
            (Mode::All, _)
                | (Mode::Kinds, Self::Kinds)
                | (Mode::Objects, Self::Objects)
                | (Mode::Actions, Self::Actions)
        )
    }

    /// Most entries shown: few per group when mixed, many when alone.
    const fn limit(self, mode: Mode) -> usize {
        match (mode, self) {
            (Mode::All, Self::Objects) => 20,
            (Mode::All, Self::Kinds) => 10,
            (Mode::All, _) => 6,
            _ => 300,
        }
    }
}

#[derive(Clone)]
enum Target {
    Nav {
        id: SharedString,
        title: SharedString,
    },
    Object(Uid),
    Action(&'static ActionInfo),
    Context(SharedString),
}

#[derive(Clone)]
struct Candidate {
    group: Group,
    label: SharedString,
    /// Dim text after the label (kind, API group, current context).
    detail: Option<SharedString>,
    /// Keyboard shortcut, for actions.
    hint: Option<SharedString>,
    /// Matched instead of the label when it scores better (e.g. an
    /// object's bare name).
    alt: Option<String>,
    target: Target,
}

/// What the palette shows; shared by its callbacks.
struct Model {
    mode: Mode,
    query: String,
    candidates: Vec<Candidate>,
    /// Shown groups, in order, with their candidates' indices (best first).
    groups: Vec<(Group, Vec<usize>)>,
    /// Label of the Objects tab, e.g. "Pods".
    objects_label: SharedString,
}

impl Model {
    fn refresh(&mut self) {
        let mut groups: Vec<(Group, Vec<(i32, usize)>)> = [
            Group::Kinds,
            Group::Objects,
            Group::Actions,
            Group::Contexts,
        ]
        .into_iter()
        .filter(|g| g.shown_in(self.mode))
        .map(|g| (g, Vec::new()))
        .collect();
        for (i, c) in self.candidates.iter().enumerate() {
            let Some((_, list)) = groups.iter_mut().find(|(g, _)| *g == c.group) else {
                continue;
            };
            let s = score(&self.query, &c.label);
            let alt = c.alt.as_deref().and_then(|a| score(&self.query, a));
            if let Some(s) = s.max(alt) {
                list.push((s, i));
            }
        }
        self.groups = groups
            .into_iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(g, mut list)| {
                // Stable: equal scores keep their natural (sidebar) order.
                list.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
                list.truncate(g.limit(self.mode));
                (g, list.into_iter().map(|(_, i)| i).collect())
            })
            .collect();
    }

    fn target(&self, ix: IndexPath) -> Option<Target> {
        let (_, list) = self.groups.get(ix.section)?;
        let c = list.get(ix.row)?;
        Some(self.candidates[*c].target.clone())
    }
}

/// Open the palette in `mode` over the shell's current state.
pub fn open(shell: &AppShell, mode: Mode, window: &mut Window, cx: &mut Context<AppShell>) {
    if window.has_active_dialog(cx) {
        return;
    }
    let objects_label: SharedString = shell
        .view
        .kind(cx)
        .map_or_else(|| "Objects".into(), |k| format!("Objects ({k})").into());
    let mut model = Model {
        mode,
        query: String::new(),
        candidates: candidates(shell, cx),
        groups: Vec::new(),
        objects_label,
    };
    model.refresh();
    let model = Rc::new(RefCell::new(model));
    let state = cx.new(|cx| CommandState::new(window, cx));
    let shell = cx.entity().downgrade();
    let t = tokens(cx);
    let first = Rc::new(std::cell::Cell::new(true));
    window.open_dialog(cx, move |dialog, window, cx| {
        let (model, state, shell, first) =
            (model.clone(), state.clone(), shell.clone(), first.clone());
        dialog
            .close_button(false)
            .p_0()
            .w(dpx(680., window, cx))
            .content(move |content, window, cx| {
                if first.replace(false) {
                    let state = state.clone();
                    // rustfmt's block layout of this closure trips clippy.
                    #[allow(clippy::semicolon_if_nothing_returned)]
                    window.defer(cx, move |window, cx| {
                        state.update(cx, |s, cx| s.focus(window, cx))
                    });
                }
                content.child(palette(&model, &state, &shell, &t))
            })
    });
}

/// The palette's `Command` for the current model.
fn palette(
    model: &Rc<RefCell<Model>>,
    state: &Entity<CommandState>,
    shell: &WeakEntity<AppShell>,
    t: &Tokens,
) -> Command {
    let t = *t;
    let m = model.borrow();
    let mut command = Command::new(state)
        .bordered(false)
        .filterable(false)
        .max_h(zpx(440.))
        .placeholder(m.mode.placeholder())
        .header({
            let model = model.clone();
            move |_, _, _| mode_tabs(&model)
        })
        .empty(move |_, _, _| div().p_4().text_color(t.text_muted).child("Nothing found"))
        .on_query({
            let model = model.clone();
            move |query, window, _| {
                let mut m = model.borrow_mut();
                query.clone_into(&mut m.query);
                m.refresh();
                window.refresh();
            }
        })
        .on_confirm({
            let (model, shell) = (model.clone(), shell.clone());
            move |ix, window, cx| {
                let Some(target) = model.borrow().target(ix) else {
                    return;
                };
                window.close_dialog(cx);
                shell
                    .update(cx, |this, cx| run(this, target, window, cx))
                    .ok();
            }
        });
    for (group, list) in &m.groups {
        let items = list.iter().map(|&i| item(&m.candidates[i], &t));
        command = command.group(CommandGroup::new().label(group.heading()).items(items));
    }
    command
}

/// The All / Kinds / Objects / Actions switch above the query field.
fn mode_tabs(model: &Rc<RefCell<Model>>) -> Div {
    let m = model.borrow();
    let selected = MODES
        .iter()
        .position(|(mode, _)| *mode == m.mode)
        .unwrap_or(0);
    let model = model.clone();
    h_flex().px_2().pt_2().child(
        TabBar::new("palette-modes")
            .segmented()
            .small()
            .selected_index(selected)
            .children(MODES.iter().map(|(mode, label)| {
                Tab::new().label(if *mode == Mode::Objects {
                    m.objects_label.clone()
                } else {
                    (*label).into()
                })
            }))
            .on_click(move |ix, window, _| {
                if let Some((mode, _)) = MODES.get(*ix) {
                    let mut m = model.borrow_mut();
                    m.mode = *mode;
                    m.refresh();
                    window.refresh();
                }
            }),
    )
}

fn item(c: &Candidate, t: &Tokens) -> CommandItem {
    let t = *t;
    let (label, detail, hint) = (c.label.clone(), c.detail.clone(), c.hint.clone());
    CommandItem::new()
        .label(c.label.clone())
        .child(move |_, _| {
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(div().truncate().child(label.clone()))
                .when_some(detail.clone(), |r, d| {
                    r.child(div().truncate().text_color(t.text_muted).child(d))
                })
                .when_some(hint.clone(), |r, h| {
                    r.child(
                        div()
                            .ml_auto()
                            .flex_shrink_0()
                            .text_color(t.text_muted)
                            .text_size(zpx(12.))
                            .child(h),
                    )
                })
        })
}

/// Do what the confirmed entry stands for.
fn run(shell: &mut AppShell, target: Target, window: &mut Window, cx: &mut Context<AppShell>) {
    match target {
        Target::Nav { id, title } => shell.select_nav(id, title, window, cx),
        Target::Object(uid) => shell.reveal_object(&uid, window, cx),
        Target::Context(name) => shell.pick_context(name, window, cx),
        // The palette lives outside the shell's element tree: dispatch once
        // it is gone, from inside the shell.
        Target::Action(info) => {
            let action = (info.build)();
            shell.focus_if_unfocused(window, cx);
            window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
        }
    }
}

/// Everything the palette can offer right now.
fn candidates(shell: &AppShell, cx: &App) -> Vec<Candidate> {
    let mut out = Vec::new();
    for (id, title) in sidebar::nav_items() {
        out.push(Candidate {
            group: Group::Kinds,
            label: title.into(),
            detail: None,
            hint: None,
            alt: None,
            target: Target::Nav {
                id: id.into(),
                title: title.into(),
            },
        });
    }
    if let ApiResources::Loaded(list) = &shell.api_resources {
        for r in list
            .iter()
            .filter(|r| builtin_nav(&r.group, &r.plural).is_none())
        {
            let gateway = crate::backend::gateway::is_gateway(&r.group);
            let title = if gateway {
                crate::backend::gateway::title(&r.kind)
            } else if r.group.is_empty() {
                r.kind.clone()
            } else {
                format!("{} ({})", r.kind, r.group)
            };
            out.push(Candidate {
                group: Group::Kinds,
                label: if gateway {
                    title.clone()
                } else {
                    r.kind.clone()
                }
                .into(),
                detail: (!r.group.is_empty()).then(|| r.group.clone().into()),
                hint: None,
                alt: Some(r.plural.clone()),
                target: Target::Nav {
                    id: r.nav_id().into(),
                    title: title.into(),
                },
            });
        }
    }
    out.extend(filter_candidates(shell));
    let kind: Option<SharedString> = shell.view.kind(cx).map(Into::into);
    for (uid, ns, name) in shell.view.palette_rows(MAX_OBJECTS, cx) {
        let label = if ns.is_empty() {
            name.clone()
        } else {
            format!("{ns}/{name}")
        };
        out.push(Candidate {
            group: Group::Objects,
            label: label.into(),
            detail: kind.clone(),
            hint: None,
            alt: Some(name),
            target: Target::Object(uid),
        });
    }
    let settings = AppSettings::get(cx);
    for info in ACTIONS {
        out.push(Candidate {
            group: Group::Actions,
            label: info.label.into(),
            detail: None,
            hint: keymap::hint(info.name, settings, cx).map(Into::into),
            alt: Some(info.name.to_owned()),
            target: Target::Action(info),
        });
    }
    if let Contexts::Loaded(list) = &shell.contexts {
        for c in list {
            let active = shell.active_context.as_deref() == Some(c.name.as_str());
            out.push(Candidate {
                group: Group::Contexts,
                label: c.name.clone().into(),
                detail: active.then(|| "current".into()),
                hint: None,
                alt: None,
                target: Target::Context(c.name.clone().into()),
            });
        }
    }
    out
}

impl AppShell {
    /// Select object `uid` of the open table and show it in the drawer,
    /// clearing the filter if it hides the row.
    pub fn reveal_object(&mut self, uid: &Uid, window: &mut Window, cx: &mut Context<Self>) {
        if !self.view.select_uid(uid, cx) {
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
            self.view.set_query("", cx);
            if !self.view.select_uid(uid, cx) {
                return;
            }
        }
        self.sync_drawer(window, cx);
    }
}

/// How well `query` matches `text`, higher is better; `None` if some
/// query character is missing. Whitespace splits the query into terms that
/// must all match. Matches at the start, after `-`, `/`, `.`, `_`, `(` or
/// a space, on a CamelCase hump, and in runs score more; gaps cost.
pub fn score(query: &str, text: &str) -> Option<i32> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return Some(0);
    }
    terms
        .iter()
        .try_fold(0, |acc, term| Some(acc + score_term(term, text)?))
}

fn score_term(term: &str, text: &str) -> Option<i32> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    // Case folding changed the length (rare): fall back to a plain search.
    if lower.len() != chars.len() {
        return text
            .to_lowercase()
            .contains(&term.to_lowercase())
            .then_some(1);
    }
    let mut total = 0;
    let mut pos = 0;
    let mut prev_match: Option<usize> = None;
    for qc in term.chars().flat_map(char::to_lowercase) {
        let found = (pos..lower.len()).find(|&i| lower[i] == qc)?;
        let boundary = found == 0
            || matches!(chars[found - 1], ' ' | '-' | '/' | '.' | '_' | '(' | ':')
            || (chars[found].is_uppercase() && chars[found - 1].is_lowercase());
        let mut s = 1;
        if found == 0 {
            s += 10;
        } else if boundary {
            s += 7;
        }
        match prev_match {
            Some(p) if p + 1 == found => s += 5,
            Some(p) => s -= i32::try_from((found - p - 1).min(5)).unwrap_or(5),
            None => {}
        }
        total += s;
        prev_match = Some(found);
        pos = found + 1;
    }
    let text_lower: String = lower.iter().collect();
    let term_lower = term.to_lowercase();
    if text_lower == term_lower {
        total += 30;
    } else if text_lower.starts_with(&term_lower) {
        total += 15;
    }
    Some(total)
}

/// The kinds custom filters found objects in, each opening its filtered view.
fn filter_candidates(shell: &AppShell) -> Vec<Candidate> {
    let mut out = Vec::new();
    let ApiResources::Loaded(list) = &shell.api_resources else {
        return out;
    };
    for f in &shell.custom_filters {
        let Some(crate::ui::filters_editor::FilterHits::Done { kinds, .. }) =
            shell.filter_hits.get(&f.name)
        else {
            continue;
        };
        for r in list.iter().filter(|r| kinds.contains(&r.nav_id())) {
            let (base, kind) = builtin_nav(&r.group, &r.plural).map_or_else(
                || (r.nav_id(), crate::ui::sidebar::api_title(r)),
                |nav| (nav.to_owned(), nav.to_owned()),
            );
            let title = format!("{kind} · {}", f.name);
            out.push(Candidate {
                group: Group::Kinds,
                label: title.clone().into(),
                detail: Some(format!("Custom filter: {}", f.name).into()),
                hint: None,
                alt: Some(r.plural.clone()),
                target: Target::Nav {
                    id: crate::backend::filters::nav_id(&f.name, &base).into(),
                    title: title.into(),
                },
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::score;

    fn best<'a>(query: &str, options: &[&'a str]) -> Option<&'a str> {
        options
            .iter()
            .filter_map(|o| score(query, o).map(|s| (s, *o)))
            .max_by_key(|(s, _)| *s)
            .map(|(_, o)| o)
    }

    #[test]
    fn abbreviations() {
        let kinds = [
            "Pods",
            "Deployments",
            "DaemonSets",
            "ConfigMaps",
            "CronJobs",
            "Custom Resource Definitions",
            "Persistent Volume Claims",
            "Persistent Volumes",
            "Port Forwards",
        ];
        assert_eq!(best("dpl", &kinds), Some("Deployments"));
        assert_eq!(best("cm", &kinds), Some("ConfigMaps"));
        assert_eq!(best("pvc", &kinds), Some("Persistent Volume Claims"));
        assert_eq!(best("crd", &kinds), Some("Custom Resource Definitions"));
        assert_eq!(best("pods", &kinds), Some("Pods"));
        assert_eq!(best("ds", &kinds), Some("DaemonSets"));
        assert!(score("xyz", "Pods").is_none());
    }

    #[test]
    fn terms_and_case() {
        assert!(score("kube core", "kube-system/coredns-5d78c9869d-abcde").is_some());
        assert!(score("CORE", "kube-system/coredns").is_some());
        assert!(score("kube zzz", "kube-system/coredns").is_none());
        assert_eq!(score("", "anything"), Some(0));
        // A run beats scattered letters.
        assert!(score("core", "coredns").unwrap() > score("core", "c-o-r-e").unwrap());
    }
}
