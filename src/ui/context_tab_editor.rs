//! The dialog adding or editing a tab of the contexts window: its name,
//! where its contexts come from (a folder or a path pattern, or a list and
//! a fetch command),
//! and the node shell its contexts start by default.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Icon, WindowExt as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::clusters::KUBECONFIGS_TAB;
use super::node_shells;
use super::theme::{dpx, tokens, zpx};
use crate::app::AppShell;
use crate::backend::{context_tabs, path_pattern};
use crate::settings::{AppSettings, ContextTab, Secret, TabCommand};

/// "Use the global default" in the node-shell dropdown.
const GLOBAL_DEFAULT: &str = "Global default";

pub struct ContextTabEditor {
    shell: WeakEntity<AppShell>,
    /// The tab edited, by index in settings; `None` adds one.
    index: Option<usize>,
    name: Entity<InputState>,
    /// Filled by commands (else from a folder).
    command: bool,
    folder: Entity<InputState>,
    list: Entity<InputState>,
    fetch: Entity<InputState>,
    list_password: Entity<InputState>,
    fetch_password: Entity<InputState>,
    fetch_on_connect: bool,
    /// The node shell (pod or command name) this tab's contexts start.
    node_shell: Option<String>,
    /// Why the last save was refused.
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl ContextTabEditor {
    #[allow(clippy::literal_string_with_formatting_args)]
    fn new(
        shell: WeakEntity<AppShell>,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tab = index
            .and_then(|i| AppSettings::get(cx).context_tabs.get(i).cloned())
            .unwrap_or_else(|| ContextTab {
                list_command: Some(String::new()),
                ..ContextTab::default()
            });
        let mut subs = Vec::new();
        let mut input = |text: Option<&str>, placeholder: &'static str, cx: &mut Context<Self>| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(text.unwrap_or_default().to_owned())
            });
            subs.push(cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.error = None;
                    cx.notify();
                }
            }));
            input
        };
        let name = input(Some(&tab.name), "Tab name", cx);
        let folder = input(
            tab.folder.as_deref(),
            "~/path/to/kubeconfigs or ~/kubeconfigs/reg-*/oidc-*",
            cx,
        );
        let list = input(tab.list_command.as_deref(), "my-tool list {tab}", cx);
        let fetch = input(tab.fetch_command.as_deref(), "my-tool fetch {name}", cx);
        let list_password = input(tab.password(TabCommand::List), "Asked for when needed", cx);
        let fetch_password = input(tab.password(TabCommand::Fetch), "Asked for when needed", cx);
        for i in [&list_password, &fetch_password] {
            i.update(cx, |s, cx| s.set_masked(true, window, cx));
        }
        Self {
            shell,
            index,
            name,
            command: tab.is_command(),
            folder,
            list,
            fetch,
            list_password,
            fetch_password,
            fetch_on_connect: tab.fetch_on_connect,
            node_shell: tab.node_shell,
            error: None,
            _subs: subs,
        }
    }

    fn value(&self, cx: &App) -> ContextTab {
        let text = |i: &Entity<InputState>| {
            let v = i.read(cx).value().trim().to_owned();
            (!v.is_empty()).then_some(v)
        };
        // Not trimmed: spaces may be part of a password.
        let secret = |i: &Entity<InputState>| {
            let v = i.read(cx).value().to_string();
            (self.command && !v.is_empty()).then_some(Secret(v))
        };
        ContextTab {
            name: text(&self.name).unwrap_or_default(),
            folder: if self.command {
                None
            } else {
                Some(text(&self.folder).unwrap_or_default())
            },
            list_command: if self.command { text(&self.list) } else { None },
            fetch_command: if self.command {
                text(&self.fetch)
            } else {
                None
            },
            fetch_on_connect: self.fetch_on_connect,
            node_shell: self.node_shell.clone(),
            list_password: secret(&self.list_password),
            fetch_password: secret(&self.fetch_password),
        }
    }

    /// Why `tab` can't be saved next to `others` (the other tabs), if so.
    fn problem(tab: &ContextTab, others: &[&ContextTab]) -> Option<String> {
        if tab.name.is_empty() {
            return Some("The tab needs a name.".into());
        }
        if tab.name.eq_ignore_ascii_case(KUBECONFIGS_TAB) {
            return Some(format!("\"{KUBECONFIGS_TAB}\" is the first tab's name."));
        }
        if others.iter().any(|o| o.name == tab.name) {
            return Some(format!("Another tab is named \"{}\".", tab.name));
        }
        if tab.is_command() {
            let (Some(list), Some(fetch)) = (&tab.list_command, &tab.fetch_command) else {
                return Some("A command tab needs a list and a fetch command.".into());
            };
            if let Err(e) = context_tabs::validate(list, fetch) {
                return Some(format!("{e:#}."));
            }
        } else {
            match tab.folder.as_deref() {
                None | Some("") => return Some("A folder tab needs a folder.".into()),
                Some(f) => {
                    if let Err(e) = path_pattern::validate(f) {
                        return Some(format!("{e:#}."));
                    }
                }
            }
        }
        None
    }

    /// Save, or show why not; returns whether the dialog may close.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let tab = self.value(cx);
        let mut tabs = AppSettings::get(cx).context_tabs.clone();
        let others: Vec<&ContextTab> = tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != self.index)
            .map(|(_, t)| t)
            .collect();
        if let Some(e) = Self::problem(&tab, &others) {
            self.error = Some(e);
            cx.notify();
            return false;
        }
        let name = tab.name.clone();
        match self.index.and_then(|i| tabs.get_mut(i)) {
            Some(t) => *t = tab,
            None => tabs.push(tab),
        }
        apply(&self.shell, tabs, Some(name), window, cx);
        true
    }

    fn delete(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.index else {
            return;
        };
        let mut tabs = AppSettings::get(cx).context_tabs.clone();
        if i < tabs.len() {
            tabs.remove(i);
        }
        apply(&self.shell, tabs, None, window, cx);
        window.close_dialog(cx);
    }

    fn pick_folder(&self, window: &Window, cx: &Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        let folder = self.folder.clone();
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(p))) = paths.await
                && let Some(p) = p.into_iter().next()
            {
                let _ = folder.update_in(cx, |s, window, cx| {
                    s.set_value(p.display().to_string(), window, cx);
                });
            }
        })
        .detach();
    }

    /// The node shell dropdown: the global default, the built-in pod, the
    /// custom pods and commands.
    fn node_shell_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let label: SharedString = self
            .node_shell
            .clone()
            .unwrap_or_else(|| GLOBAL_DEFAULT.into())
            .into();
        let current = self.node_shell.clone();
        let editor = cx.entity().downgrade();
        Button::new("context-tab-node-shell")
            .outline()
            .small()
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, cx| {
                let mut entries: Vec<Option<String>> = vec![None];
                entries.extend(
                    node_shells::choices(cx)
                        .into_iter()
                        .map(|(_, label, _)| Some(label.to_string())),
                );
                for entry in entries {
                    let label: SharedString = entry
                        .clone()
                        .unwrap_or_else(|| GLOBAL_DEFAULT.into())
                        .into();
                    let editor = editor.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(entry == current)
                            .on_click(move |_, _, cx| {
                                editor
                                    .update(cx, |e, cx| {
                                        e.node_shell.clone_from(&entry);
                                        cx.notify();
                                    })
                                    .ok();
                            }),
                    );
                }
                menu
            })
    }
}

/// Save `tabs`, reload the contexts and show tab `show`.
fn apply(
    shell: &WeakEntity<AppShell>,
    tabs: Vec<ContextTab>,
    show: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Err(e) = AppSettings::set_context_tabs(cx, tabs) {
        window.push_notification(
            Notification::error(format!("{e:#}")).title("Context tabs not saved"),
            cx,
        );
        return;
    }
    shell
        .update(cx, |this, cx| {
            this.reload_kubeconfig(window, cx);
            this.contexts_list.items.clear();
            this.select_context_tab(show, window, cx);
        })
        .ok();
}

/// A "?" icon that opens the dialog explaining the tab commands.
fn command_help(cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .id("context-tab-help")
        .cursor_pointer()
        .child(
            Icon::new(IconName::CircleQuestionMark)
                .size(zpx(14.))
                .text_color(t.text_muted),
        )
        .on_click(|_, window, cx| open_command_help(window, cx))
}

/// A question mark showing `text` when hovered.
fn help_icon(id: &'static str, text: String, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .id(id)
        .child(
            Icon::new(IconName::CircleQuestionMark)
                .size(zpx(14.))
                .text_color(t.text_muted),
        )
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
        })
}

/// Explain how a tab's list and fetch commands work.
fn open_command_help(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, window, cx| {
        let t = tokens(cx);
        let mut body = v_flex()
            .gap_2()
            .max_h(dpx(420., window, cx))
            .id("command-help-body")
            .overflow_y_scroll();
        for (heading, text) in context_tabs::HELP {
            body = body.child(
                v_flex()
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(*heading))
                    .child(div().text_color(t.text_muted).child(*text)),
            );
        }
        body = body.child(
            v_flex()
                .gap_0p5()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Example"))
                .child(div().child(format!("list: {}", context_tabs::EXAMPLE_LIST)))
                .child(div().child(format!("fetch: {}", context_tabs::EXAMPLE_FETCH))),
        );
        dialog
            .title("List and fetch commands")
            .w(dpx(520., window, cx))
            .child(body)
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().child(Button::new("close").primary().label("Close"))),
            )
    });
}

impl Render for ContextTabEditor {
    #[allow(clippy::too_many_lines)]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let field = |label: AnyElement, control: AnyElement| {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    h_flex()
                        .w(zpx(140.))
                        .flex_shrink_0()
                        .items_center()
                        .whitespace_nowrap()
                        .text_color(t.text_muted)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(control))
        };
        let text = |s: &'static str| s.into_any_element();
        let input = |i: &Entity<InputState>| Input::new(i).small().into_any_element();
        let password =
            |i: &Entity<InputState>| Input::new(i).small().mask_toggle().into_any_element();
        let label_with_help = |s: &'static str, cx: &App| {
            h_flex()
                .gap_1()
                .items_center()
                .child(s)
                .child(command_help(cx))
                .into_any_element()
        };
        let kind = TabBar::new("context-tab-kind")
            .segmented()
            .small()
            .selected_index(usize::from(self.command))
            .child(Tab::new().label("Folder"))
            .child(Tab::new().label("Commands"))
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.command = *ix == 1;
                this.error = None;
                cx.notify();
            }));
        v_flex()
            .gap_3()
            .child(field(text("Name"), input(&self.name)))
            .child(field(text("Contexts from"), kind.into_any_element()))
            .when(!self.command, |d| {
                d.child(field(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child("Folder")
                        .child(help_icon(
                            "context-tab-folder-help",
                            path_pattern::HELP.to_owned(),
                            cx,
                        ))
                        .into_any_element(),
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.folder).small()),
                        )
                        .child(
                            Button::new("context-tab-choose")
                                .outline()
                                .small()
                                .label("Choose…")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.pick_folder(window, cx)),
                                ),
                        )
                        .into_any_element(),
                ))
            })
            .when(self.command, |d| {
                d.child(field(
                    label_with_help("List command", cx),
                    input(&self.list),
                ))
                .child(field(
                    label_with_help("Fetch command", cx),
                    input(&self.fetch),
                ))
                .child(field(text("List password"), password(&self.list_password)))
                .child(field(
                    text("Fetch password"),
                    password(&self.fetch_password),
                ))
                .child(field(
                    text(""),
                    div()
                        .text_size(zpx(12.))
                        .text_color(t.text_muted)
                        .child(
                            "Typed when a command asks for a password. Saved base64-encoded \
                             in settings.toml, which is not encryption: anyone who can read \
                             the file can read the password.",
                        )
                        .into_any_element(),
                ))
                .child(field(
                    text("Fetch on connect"),
                    h_flex()
                        .gap_2()
                        .child(
                            Switch::new("context-tab-refetch")
                                .checked(self.fetch_on_connect)
                                .on_click(cx.listener(|this, on: &bool, _, cx| {
                                    this.fetch_on_connect = *on;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_color(t.text_muted)
                                .child("Fetch again each time a context is opened"),
                        )
                        .into_any_element(),
                ))
            })
            .child(field(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child("Node shell")
                    .child(node_shells::placeholder_help("context-tab-shell-help", cx))
                    .into_any_element(),
                self.node_shell_picker(cx).into_any_element(),
            ))
            .when_some(self.error.clone(), |d, e| {
                d.child(div().text_color(t.danger).child(e))
            })
    }
}

impl AppShell {
    /// Open the editor of context tab `index` (in settings), or of a new
    /// tab for `None`.
    pub fn open_context_tab_editor(
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        let shell = cx.entity().downgrade();
        let editor = cx.new(|cx| ContextTabEditor::new(shell, index, window, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            let (on_ok, on_delete) = (editor.clone(), editor.clone());
            let footer = DialogFooter::new()
                .when(index.is_some(), |f| {
                    f.child(
                        Button::new("context-tab-delete")
                            .danger()
                            .outline()
                            .label("Delete Tab")
                            .on_click(move |_, window, cx| {
                                on_delete.update(cx, |e, cx| e.delete(window, cx));
                            }),
                    )
                    .child(div().flex_1())
                })
                .child(DialogClose::new().child(Button::new("cancel").label("Cancel").outline()))
                .child(DialogAction::new().child(Button::new("save").primary().label("Save")));
            dialog
                .title(if index.is_some() {
                    "Edit Context Tab"
                } else {
                    "New Context Tab"
                })
                .w(dpx(640., window, cx))
                .child(editor.clone())
                .footer(footer)
                .on_ok(move |_, window, cx| on_ok.update(cx, |e, cx| e.save(window, cx)))
        });
    }
}

#[cfg(test)]
#[allow(clippy::literal_string_with_formatting_args)]
mod tests {
    use super::ContextTabEditor;
    use crate::settings::ContextTab;

    fn tab(name: &str) -> ContextTab {
        ContextTab {
            name: name.into(),
            list_command: Some("tool list {tab}".into()),
            fetch_command: Some("tool fetch {name}".into()),
            ..ContextTab::default()
        }
    }

    #[test]
    fn problems_are_found() {
        let other = tab("a");
        let others = [&other];
        assert_eq!(ContextTabEditor::problem(&tab("b"), &others), None);
        assert!(ContextTabEditor::problem(&tab(""), &others).is_some());
        assert!(ContextTabEditor::problem(&tab("a"), &others).is_some());
        assert!(ContextTabEditor::problem(&tab("kubeconfigs"), &others).is_some());
        let mut bad = tab("b");
        bad.fetch_command = Some("tool fetch {nam}".into());
        assert!(ContextTabEditor::problem(&bad, &others).is_some());
        bad.fetch_command = None;
        assert!(ContextTabEditor::problem(&bad, &others).is_some());
        let folder = ContextTab {
            name: "f".into(),
            folder: Some(String::new()),
            ..ContextTab::default()
        };
        assert!(ContextTabEditor::problem(&folder, &others).is_some());
        let folder = ContextTab {
            folder: Some("~/kube".into()),
            ..folder
        };
        assert_eq!(ContextTabEditor::problem(&folder, &others), None);
        let pattern = ContextTab {
            folder: Some("~/kube/reg-*/oidc-*".into()),
            ..folder.clone()
        };
        assert_eq!(ContextTabEditor::problem(&pattern, &others), None);
        let bad = ContextTab {
            folder: Some("~/kube/re:reg-(".into()),
            ..folder
        };
        assert!(ContextTabEditor::problem(&bad, &others).is_some());
    }
}
