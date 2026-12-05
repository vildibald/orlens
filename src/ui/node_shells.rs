//! Node shells: the "Node Shells" dialog editing the custom pods and local
//! commands of settings.toml (`[node_shell]`) next to the read-only
//! built-in pod, and the menus picking which one a node shell starts.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme::{dpx, tokens, zpx};
use super::yaml_edit::yaml_editor;
use crate::app::AppShell;
use crate::backend::exec::{builtin_node_shell_manifest, custom_node_shell_pod};
use crate::backend::node_command;
use crate::settings::{AppSettings, NodeShellCommand, NodeShellPod, NodeShellSettings};

/// The built-in pod's name in lists and menus; no custom pod may take it.
pub const BUILTIN: &str = crate::settings::BUILTIN_NAME;

/// A pod or command a node shell can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeShellChoice {
    Builtin,
    /// The custom pod or command of this name.
    Custom(String),
}

impl From<Option<String>> for NodeShellChoice {
    fn from(name: Option<String>) -> Self {
        name.map_or(Self::Builtin, Self::Custom)
    }
}

/// Every pod and command a node shell can start: the built-in pod, the
/// custom pods, then the commands; each with its label and whether it is
/// the default.
pub fn choices(cx: &App) -> Vec<(NodeShellChoice, SharedString, bool)> {
    choices_for(None, cx)
}

/// [`choices`] on a context whose tab picks `tab_default`, which is then
/// the default if listed.
pub fn choices_for(
    tab_default: Option<&str>,
    cx: &App,
) -> Vec<(NodeShellChoice, SharedString, bool)> {
    let shells = &AppSettings::get(cx).node_shell;
    let default = shells.default_name_for(tab_default);
    let names = shells
        .pods
        .iter()
        .map(|p| &p.name)
        .chain(shells.commands.iter().map(|c| &c.name));
    std::iter::once((NodeShellChoice::Builtin, BUILTIN.into(), default.is_none()))
        .chain(names.map(|name| {
            (
                NodeShellChoice::Custom(name.clone()),
                name.clone().into(),
                default == Some(name.as_str()),
            )
        }))
        .collect()
}

/// The pods and commands as menu items, the default one checked, each
/// running `pick`; then "Edit Node Shells…".
pub fn menu_items(
    menu: PopupMenu,
    shell: &WeakEntity<AppShell>,
    pick: impl Fn(NodeShellChoice, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> PopupMenu {
    let mut menu = menu.label("Start the shell with");
    let tab_default = shell
        .upgrade()
        .and_then(|s| s.read(cx).active_tab_node_shell(cx));
    for (choice, label, default) in choices_for(tab_default.as_deref(), cx) {
        let pick = pick.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .checked(default)
                .on_click(move |_, window, cx| pick(choice.clone(), window, cx)),
        );
    }
    let shell = shell.clone();
    menu.separator().item(
        PopupMenuItem::new("Edit Node Shells…").on_click(move |_, window, cx| {
            shell
                .update(cx, |_, cx| AppShell::open_node_shells_editor(window, cx))
                .ok();
        }),
    )
}

/// One custom pod being edited.
struct PodRow {
    name: Entity<InputState>,
    manifest: Entity<EditorState>,
    container: Entity<InputState>,
    command: Entity<InputState>,
}

/// An input's trimmed value; blank = `None`.
fn value(input: &Entity<InputState>, cx: &App) -> Option<String> {
    let v = input.read(cx).value().trim().to_owned();
    (!v.is_empty()).then_some(v)
}

/// One command being edited.
struct CommandRow {
    name: Entity<InputState>,
    command: Entity<InputState>,
}

impl CommandRow {
    fn command(&self, cx: &App) -> NodeShellCommand {
        NodeShellCommand {
            name: value(&self.name, cx).unwrap_or_default(),
            command: value(&self.command, cx).unwrap_or_default(),
        }
    }
}

/// An entry of the editor's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Builtin,
    Pod(usize),
    Command(usize),
}

impl Entry {
    /// A distinct element id.
    const fn id(self) -> usize {
        match self {
            Self::Builtin => 0,
            Self::Pod(i) => 2 * i + 1,
            Self::Command(i) => 2 * i + 2,
        }
    }
}

impl PodRow {
    fn pod(&self, cx: &App) -> NodeShellPod {
        NodeShellPod {
            name: value(&self.name, cx).unwrap_or_default(),
            manifest: self.manifest.read(cx).value().to_string(),
            command: value(&self.command, cx)
                .map(|c| c.split_whitespace().map(String::from).collect()),
            container: value(&self.container, cx),
        }
    }
}

pub struct NodeShellsEditor {
    /// The built-in pod's manifest, shown read-only.
    builtin: Entity<EditorState>,
    pods: Vec<PodRow>,
    commands: Vec<CommandRow>,
    /// The entry shown.
    selected: Entry,
    /// The entry Shell starts.
    default: Entry,
    /// Why the last save was refused.
    error: Option<String>,
    subs: Vec<Subscription>,
}

impl NodeShellsEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let builtin = yaml_editor(window, cx);
        builtin.update(cx, |e, cx| {
            e.set_value(builtin_node_shell_manifest(), window, cx);
        });
        let settings = AppSettings::get(cx).node_shell.clone();
        let mut this = Self {
            builtin,
            pods: Vec::new(),
            commands: Vec::new(),
            selected: Entry::Builtin,
            default: Entry::Builtin,
            error: None,
            subs: Vec::new(),
        };
        for p in &settings.pods {
            this.push_pod(p, window, cx);
        }
        for c in &settings.commands {
            this.push_command(c, window, cx);
        }
        this.default = settings.default_name().map_or(Entry::Builtin, |name| {
            settings
                .pods
                .iter()
                .position(|p| p.name == name)
                .map(Entry::Pod)
                .or_else(|| {
                    settings
                        .commands
                        .iter()
                        .position(|c| c.name == name)
                        .map(Entry::Command)
                })
                .unwrap_or(Entry::Builtin)
        });
        this.selected = this.default;
        this
    }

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

    fn push_pod(&mut self, pod: &NodeShellPod, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.input(Some(&pod.name), "Name", window, cx);
        let container = self.input(pod.container.as_deref(), "First container", window, cx);
        let command = self.input(
            pod.command.as_ref().map(|c| c.join(" ")).as_deref(),
            "The host's shell (nsenter into PID 1)",
            window,
            cx,
        );
        let manifest = yaml_editor(window, cx);
        manifest.update(cx, |e, cx| e.set_value(pod.manifest.clone(), window, cx));
        self.pods.push(PodRow {
            name,
            manifest,
            container,
            command,
        });
    }

    fn push_command(
        &mut self,
        command: &NodeShellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.input(Some(&command.name), "Name", window, cx);
        let line = self.input(Some(&command.command), "ssh {node}", window, cx);
        self.commands.push(CommandRow {
            name,
            command: line,
        });
    }

    /// The names of every pod and command.
    fn names(&self, cx: &App) -> Vec<String> {
        let settings = self.value(cx);
        settings
            .pods
            .into_iter()
            .map(|p| p.name)
            .chain(settings.commands.into_iter().map(|c| c.name))
            .collect()
    }

    /// `stem`, or `stem 2`, `stem 3`… whichever no pod or command has.
    fn free_name(&self, stem: String, cx: &App) -> String {
        let taken = self.names(cx);
        // One of these is free: there are fewer names than candidates.
        std::iter::once(stem.clone())
            .chain((2..=taken.len() + 1).map(|n| format!("{stem} {n}")))
            .find(|n| !taken.contains(n))
            .unwrap_or(stem)
    }

    /// Add a pod made from the selected one (the built-in one's manifest
    /// for a new pod) and show it.
    fn add(&mut self, copy: bool, window: &mut Window, cx: &mut Context<Self>) {
        let base = match (copy, self.selected) {
            (true, Entry::Pod(i)) => self.pods[i].pod(cx),
            (true, Entry::Command(i)) => {
                let c = self.commands[i].command(cx);
                let name = self.free_name(format!("{} copy", c.name), cx);
                return self.add_command(&NodeShellCommand { name, ..c }, window, cx);
            }
            _ => NodeShellPod {
                manifest: builtin_node_shell_manifest(),
                ..NodeShellPod::default()
            },
        };
        let stem = if copy && !base.name.is_empty() {
            format!("{} copy", base.name)
        } else {
            "custom".to_owned()
        };
        let name = self.free_name(stem, cx);
        self.push_pod(&NodeShellPod { name, ..base }, window, cx);
        self.selected = Entry::Pod(self.pods.len() - 1);
        self.error = None;
        if let Some(p) = self.pods.last() {
            p.name.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Add `command` and show it.
    fn add_command(
        &mut self,
        command: &NodeShellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_command(command, window, cx);
        self.selected = Entry::Command(self.commands.len() - 1);
        self.error = None;
        if let Some(c) = self.commands.last() {
            c.command.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    fn new_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.free_name("command".to_owned(), cx);
        let command = NodeShellCommand {
            name,
            command: "ssh {node}".to_owned(),
        };
        self.add_command(&command, window, cx);
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        // Entries after `i` of the same kind move up one.
        let shift = |e: Entry, gone: Entry| match (e, gone) {
            (Entry::Pod(d), Entry::Pod(i)) if d == i => Entry::Builtin,
            (Entry::Pod(d), Entry::Pod(i)) if d > i => Entry::Pod(d - 1),
            (Entry::Command(d), Entry::Command(i)) if d == i => Entry::Builtin,
            (Entry::Command(d), Entry::Command(i)) if d > i => Entry::Command(d - 1),
            (e, _) => e,
        };
        let gone = self.selected;
        self.selected = match gone {
            Entry::Builtin => return,
            Entry::Pod(i) => {
                self.pods.remove(i);
                i.checked_sub(1)
                    .or_else(|| (!self.pods.is_empty()).then_some(0))
                    .map_or(Entry::Builtin, Entry::Pod)
            }
            Entry::Command(i) => {
                self.commands.remove(i);
                i.checked_sub(1)
                    .or_else(|| (!self.commands.is_empty()).then_some(0))
                    .map_or(Entry::Builtin, Entry::Command)
            }
        };
        self.default = shift(self.default, gone);
        self.error = None;
        cx.notify();
    }

    fn value(&self, cx: &App) -> NodeShellSettings {
        let pods: Vec<NodeShellPod> = self.pods.iter().map(|p| p.pod(cx)).collect();
        let commands: Vec<NodeShellCommand> = self.commands.iter().map(|c| c.command(cx)).collect();
        let default = match self.default {
            Entry::Builtin => None,
            Entry::Pod(i) => pods.get(i).map(|p| p.name.clone()),
            Entry::Command(i) => commands.get(i).map(|c| c.name.clone()),
        };
        NodeShellSettings {
            default,
            pods,
            commands,
        }
    }

    /// Why `settings` can't be saved, if so: a blank, taken or reserved
    /// name, a manifest that is not a pod with a container, or a command
    /// that is blank or names an unknown placeholder.
    fn problem(settings: &NodeShellSettings) -> Option<(Entry, String)> {
        let names: Vec<&str> = settings
            .pods
            .iter()
            .map(|p| p.name.as_str())
            .chain(settings.commands.iter().map(|c| c.name.as_str()))
            .collect();
        // A blank, reserved or repeated name at `names[at]`.
        let bad_name = |at: usize| {
            let name = names[at];
            if name.is_empty() {
                Some("Every pod and command needs a name.".to_owned())
            } else if name.eq_ignore_ascii_case(BUILTIN) {
                Some(format!("\"{BUILTIN}\" names the built-in pod."))
            } else if names[..at].contains(&name) {
                Some(format!("Two node shells are named \"{name}\"."))
            } else {
                None
            }
        };
        for (i, p) in settings.pods.iter().enumerate() {
            if let Some(e) = bad_name(i) {
                return Some((Entry::Pod(i), e));
            }
            if let Err(e) = custom_node_shell_pod(&p.manifest, "node") {
                return Some((Entry::Pod(i), format!("{}: {e:#}.", p.name)));
            }
        }
        for (i, c) in settings.commands.iter().enumerate() {
            if let Some(e) = bad_name(settings.pods.len() + i) {
                return Some((Entry::Command(i), e));
            }
            if let Err(e) = node_command::validate(&c.command) {
                return Some((Entry::Command(i), format!("{}: {e:#}.", c.name)));
            }
        }
        None
    }

    /// Save, or show why not; returns whether the dialog may close.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let settings = self.value(cx);
        if let Some((at, e)) = Self::problem(&settings) {
            self.selected = at;
            self.error = Some(e);
            cx.notify();
            return false;
        }
        if let Err(e) = AppSettings::set_node_shell(cx, settings) {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Node shells not saved"),
                cx,
            );
        }
        true
    }

    fn render_entry(&self, at: Entry, label: SharedString, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let selected = self.selected == at;
        let default = self.default == at;
        let icon = match at {
            Entry::Builtin => Some(IconName::Lock),
            Entry::Command(_) => Some(IconName::SquareTerminal),
            Entry::Pod(_) => Some(IconName::Container),
        };
        h_flex()
            .id(("node-shell-entry", at.id()))
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |d| d.bg(t.accent_bg))
            .when(!selected, |d| d.hover(|d| d.bg(t.island_bg_hover)))
            .when_some(icon, |d, icon| {
                d.child(Icon::new(icon).text_color(t.text_muted))
            })
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when(default, |d| {
                d.child(div().text_xs().text_color(t.text_muted).child("default"))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = at;
                cx.notify();
            }))
    }

    fn render_list(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let custom = self.selected != Entry::Builtin;
        let label = |input: &Entity<InputState>| -> SharedString {
            let name = input.read(cx).value().trim().to_owned();
            if name.is_empty() {
                "(unnamed)".into()
            } else {
                name.into()
            }
        };
        v_flex()
            .w(zpx(220.))
            .flex_none()
            .gap_2()
            .child(
                v_flex()
                    .id("node-shell-list")
                    .h(zpx(360.))
                    .overflow_y_scroll()
                    .gap_0p5()
                    .p_1()
                    .border_1()
                    .border_color(t.separator)
                    .rounded_md()
                    .child(self.render_entry(Entry::Builtin, BUILTIN.into(), cx))
                    .children(
                        self.pods
                            .iter()
                            .enumerate()
                            .map(|(i, p)| self.render_entry(Entry::Pod(i), label(&p.name), cx)),
                    )
                    .children(
                        self.commands
                            .iter()
                            .enumerate()
                            .map(|(i, c)| self.render_entry(Entry::Command(i), label(&c.name), cx)),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("node-shell-add")
                            .small()
                            .outline()
                            .icon(IconName::Container)
                            .tooltip("New pod, from the built-in manifest")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add(false, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("node-shell-add-command")
                            .small()
                            .outline()
                            .icon(IconName::SquareTerminal)
                            .tooltip("New command, run on this machine (e.g. ssh)")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_command(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("node-shell-duplicate")
                            .small()
                            .outline()
                            .icon(IconName::Copy)
                            .tooltip("Duplicate the selected pod or command")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add(true, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("node-shell-delete")
                            .small()
                            .outline()
                            .icon(IconName::Trash)
                            .tooltip("Delete the selected pod or command")
                            .disabled(!custom)
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                    )
                    .child(
                        Button::new("node-shell-default")
                            .small()
                            .outline()
                            .icon(IconName::Star)
                            .tooltip("Use the selected pod or command when Shell is clicked")
                            .disabled(self.default == self.selected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.default = this.selected;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_selected(&self, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let field = |label: AnyElement, input: &Entity<InputState>| {
            h_flex()
                .gap_2()
                .items_center()
                .child(div().w(zpx(80.)).text_color(t.text_muted).child(label))
                .child(div().flex_1().min_w_0().child(Input::new(input).small()))
        };
        let text = |label: &'static str| label.into_any_element();
        match self.selected {
            Entry::Pod(i) if i < self.pods.len() => {
                let p = &self.pods[i];
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(field(text("Name"), &p.name))
                    .child(
                        Editor::new(&p.manifest)
                            .h(zpx(272.))
                            .aria_label("Node-shell pod manifest"),
                    )
                    .child(field(text("Container"), &p.container))
                    .child(field(text("Command"), &p.command))
                    .into_any_element()
            }
            Entry::Command(i) if i < self.commands.len() => {
                let c = &self.commands[i];
                let command_label = h_flex()
                    .gap_1()
                    .items_center()
                    .child("Command")
                    .child(placeholder_help("node-command-help", cx))
                    .into_any_element();
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(div().text_color(t.text_muted).child(
                        "Runs on this machine in a terminal tab, instead of starting a pod: \
                         e.g. ssh to the node. Placeholders such as {node} are filled in for \
                         the node; hover ? for the list.",
                    ))
                    .child(field(text("Name"), &c.name))
                    .child(field(command_label, &c.command))
                    .into_any_element()
            }
            _ => v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(div().text_color(t.text_muted).child(
                    "The built-in pod runs busybox privileged in kube-system and enters the \
                     host's namespaces. It can't be changed: duplicate it to make your own.",
                ))
                .child(
                    Editor::new(&self.builtin)
                        .readonly(true)
                        .h(zpx(360.))
                        .aria_label("Built-in node-shell pod"),
                )
                .into_any_element(),
        }
    }
}

/// The placeholders a node-shell command can use, one per line.
pub fn placeholder_help_text() -> String {
    use std::fmt::Write as _;
    let mut text = String::from("Placeholders (and environment variables):\n");
    for p in node_command::PLACEHOLDERS {
        let _ = writeln!(text, "{{{}}}  ${}  {}", p.name, p.env, p.about);
    }
    text.push('\n');
    text.push_str(node_command::SYNTAX);
    text
}

/// A "?" icon whose tooltip lists the placeholders of node-shell commands.
pub fn placeholder_help(id: &'static str, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .id(id)
        .child(
            Icon::new(IconName::CircleQuestionMark)
                .size(zpx(14.))
                .text_color(t.text_muted),
        )
        .tooltip(|window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(placeholder_help_text()).build(window, cx)
        })
}

impl Render for NodeShellsEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        v_flex()
            .gap_2()
            .child(div().text_color(t.text_muted).child(
                "A node shell starts a pod from a manifest: orlens pins it to the node \
                 (spec.nodeName), labels it, and makes its name a prefix so shells don't \
                 collide. The command is split on spaces; blank runs the host's shell. \
                 A node shell can instead run a command on this machine, such as ssh.",
            ))
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(self.render_list(cx))
                    .child(self.render_selected(cx)),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(div().text_color(t.danger).child(e))
            })
    }
}

impl AppShell {
    /// Open the node shells editor.
    pub fn open_node_shells_editor(window: &mut Window, cx: &mut Context<Self>) {
        // One dialog at a time: e.g. Settings makes way.
        window.close_dialog(cx);
        let editor = cx.new(|cx| NodeShellsEditor::new(window, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            let on_ok = editor.clone();
            dialog
                .title("Node Shells")
                .w(dpx(880., window, cx))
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
    use super::Entry;
    use super::NodeShellsEditor;
    use crate::settings::{NodeShellCommand, NodeShellPod, NodeShellSettings};

    fn pod(name: &str, manifest: &str) -> NodeShellPod {
        NodeShellPod {
            name: name.into(),
            manifest: manifest.into(),
            ..NodeShellPod::default()
        }
    }

    #[test]
    fn problems_are_found() {
        let ok = "spec:\n  containers:\n  - name: c\n";
        let check = |pods: Vec<NodeShellPod>| {
            NodeShellsEditor::problem(&NodeShellSettings {
                default: None,
                pods,
                commands: Vec::new(),
            })
            .map(|(e, _)| e)
        };
        assert_eq!(check(vec![pod("a", ok), pod("b", ok)]), None);
        assert_eq!(check(vec![pod("a", ok), pod("", ok)]), Some(Entry::Pod(1)));
        assert_eq!(check(vec![pod("built-in", ok)]), Some(Entry::Pod(0)));
        assert_eq!(check(vec![pod("a", ok), pod("a", ok)]), Some(Entry::Pod(1)));
        assert_eq!(check(vec![pod("a", "spec: {}\n")]), Some(Entry::Pod(0)));
    }

    #[test]
    fn command_problems_are_found() {
        let ok = "spec:\n  containers:\n  - name: c\n";
        let cmd = |name: &str, command: &str| NodeShellCommand {
            name: name.into(),
            command: command.into(),
        };
        let check = |commands: Vec<NodeShellCommand>| {
            NodeShellsEditor::problem(&NodeShellSettings {
                default: None,
                pods: vec![pod("a", ok)],
                commands,
            })
            .map(|(e, _)| e)
        };
        assert_eq!(check(vec![cmd("ssh", "ssh {node}")]), None);
        assert_eq!(check(vec![cmd("a", "ssh {node}")]), Some(Entry::Command(0)));
        assert_eq!(check(vec![cmd("ssh", "")]), Some(Entry::Command(0)));
        assert_eq!(
            check(vec![cmd("ssh", "ssh {nod}")]),
            Some(Entry::Command(0))
        );
        assert_eq!(
            check(vec![cmd("x", "ssh {node}"), cmd("x", "ssh {node}")]),
            Some(Entry::Command(1))
        );
    }
}
