//! Node-shell pods: the "Node Shell Pods" dialog editing the custom pods of
//! settings.toml (`[node_shell]`) next to the read-only built-in one, and
//! the menus picking which pod a node shell starts.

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

use super::theme::tokens;
use super::yaml_edit::yaml_editor;
use crate::app::AppShell;
use crate::backend::exec::{builtin_node_shell_manifest, custom_node_shell_pod};
use crate::settings::{AppSettings, NodeShellPod, NodeShellSettings};

/// The built-in pod's name in lists and menus; no custom pod may take it.
pub const BUILTIN: &str = "Built-in";

/// A pod a node shell can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeShellChoice {
    Builtin,
    /// The custom pod of this name.
    Custom(String),
}

impl From<Option<String>> for NodeShellChoice {
    fn from(name: Option<String>) -> Self {
        name.map_or(Self::Builtin, Self::Custom)
    }
}

/// Every pod a node shell can start: the built-in one, then the custom
/// ones; each with its label and whether it is the default.
pub fn choices(cx: &App) -> Vec<(NodeShellChoice, SharedString, bool)> {
    let shells = &AppSettings::get(cx).node_shell;
    let default = shells.default_pod().map(|p| p.name.as_str());
    std::iter::once((NodeShellChoice::Builtin, BUILTIN.into(), default.is_none()))
        .chain(shells.pods.iter().map(|p| {
            (
                NodeShellChoice::Custom(p.name.clone()),
                p.name.clone().into(),
                default == Some(p.name.as_str()),
            )
        }))
        .collect()
}

/// The pods as menu items, the default one checked, each running `pick`;
/// then "Edit Node Shell Pods…".
pub fn menu_items(
    menu: PopupMenu,
    shell: &WeakEntity<AppShell>,
    pick: impl Fn(NodeShellChoice, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> PopupMenu {
    let mut menu = menu.label("Start the shell in");
    for (choice, label, default) in choices(cx) {
        let pick = pick.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .checked(default)
                .on_click(move |_, window, cx| pick(choice.clone(), window, cx)),
        );
    }
    let shell = shell.clone();
    menu.separator()
        .item(
            PopupMenuItem::new("Edit Node Shell Pods…").on_click(move |_, window, cx| {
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
    /// The pod shown; `None` is the built-in one.
    selected: Option<usize>,
    /// The default pod; `None` is the built-in one.
    default: Option<usize>,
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
            selected: None,
            default: None,
            error: None,
            subs: Vec::new(),
        };
        for p in &settings.pods {
            this.push_pod(p, window, cx);
        }
        this.default = settings
            .default_pod()
            .and_then(|d| settings.pods.iter().position(|p| p.name == d.name));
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

    /// Add a pod made from the selected one (the built-in one's manifest
    /// for a new pod) and show it.
    fn add(&mut self, copy: bool, window: &mut Window, cx: &mut Context<Self>) {
        let base = match (copy, self.selected) {
            (true, Some(i)) => self.pods[i].pod(cx),
            _ => NodeShellPod {
                manifest: builtin_node_shell_manifest(),
                ..NodeShellPod::default()
            },
        };
        let taken: Vec<String> = self.value(cx).pods.into_iter().map(|p| p.name).collect();
        let stem = if copy && !base.name.is_empty() {
            format!("{} copy", base.name)
        } else {
            "custom".to_owned()
        };
        // One of these is free: there are fewer pods than candidates.
        let name = std::iter::once(stem.clone())
            .chain((2..=taken.len() + 1).map(|n| format!("{stem} {n}")))
            .find(|n| !taken.contains(n))
            .unwrap_or(stem);
        self.push_pod(&NodeShellPod { name, ..base }, window, cx);
        self.selected = Some(self.pods.len() - 1);
        self.error = None;
        if let Some(p) = self.pods.last() {
            p.name.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.selected else {
            return;
        };
        self.pods.remove(i);
        self.default = match self.default {
            Some(d) if d == i => None,
            Some(d) if d > i => Some(d - 1),
            d => d,
        };
        self.selected = i
            .checked_sub(1)
            .or_else(|| (!self.pods.is_empty()).then_some(0));
        self.error = None;
        cx.notify();
    }

    fn value(&self, cx: &App) -> NodeShellSettings {
        let pods: Vec<NodeShellPod> = self.pods.iter().map(|p| p.pod(cx)).collect();
        NodeShellSettings {
            default: self
                .default
                .and_then(|d| pods.get(d))
                .map(|p| p.name.clone()),
            pods,
        }
    }

    /// Why `settings` can't be saved, if so: a blank, taken or reserved
    /// name, or a manifest that is not a pod with a container.
    fn problem(settings: &NodeShellSettings) -> Option<(usize, String)> {
        for (i, p) in settings.pods.iter().enumerate() {
            if p.name.is_empty() {
                return Some((i, "Every pod needs a name.".into()));
            }
            if p.name.eq_ignore_ascii_case(BUILTIN) {
                return Some((i, format!("\"{BUILTIN}\" names the built-in pod.")));
            }
            if settings.pods[..i].iter().any(|q| q.name == p.name) {
                return Some((i, format!("Two pods are named \"{}\".", p.name)));
            }
            if let Err(e) = custom_node_shell_pod(&p.manifest, "node") {
                return Some((i, format!("{}: {e:#}.", p.name)));
            }
        }
        None
    }

    /// Save, or show why not; returns whether the dialog may close.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let settings = self.value(cx);
        if let Some((i, e)) = Self::problem(&settings) {
            self.selected = Some(i);
            self.error = Some(e);
            cx.notify();
            return false;
        }
        if let Err(e) = AppSettings::set_node_shell(cx, settings) {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Node shell pods not saved"),
                cx,
            );
        }
        true
    }

    fn render_entry(
        &self,
        ix: Option<usize>,
        label: SharedString,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let selected = self.selected == ix;
        let default = self.default == ix;
        h_flex()
            .id(("node-shell-entry", ix.map_or(0, |i| i + 1)))
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |d| d.bg(t.accent_bg))
            .when(!selected, |d| d.hover(|d| d.bg(t.island_bg_hover)))
            .when(ix.is_none(), |d| {
                d.child(Icon::new(IconName::Lock).text_color(t.text_muted))
            })
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when(default, |d| {
                d.child(div().text_xs().text_color(t.text_muted).child("default"))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = ix;
                cx.notify();
            }))
    }

    fn render_list(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let custom = self.selected.is_some();
        v_flex()
            .w(px(220.))
            .flex_none()
            .gap_2()
            .child(
                v_flex()
                    .id("node-shell-list")
                    .h(px(360.))
                    .overflow_y_scroll()
                    .gap_0p5()
                    .p_1()
                    .border_1()
                    .border_color(t.separator)
                    .rounded_md()
                    .child(self.render_entry(None, BUILTIN.into(), cx))
                    .children(self.pods.iter().enumerate().map(|(i, p)| {
                        let name = p.name.read(cx).value().trim().to_owned();
                        let label = if name.is_empty() {
                            "(unnamed)".into()
                        } else {
                            name
                        };
                        self.render_entry(Some(i), label.into(), cx)
                    })),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("node-shell-add")
                            .small()
                            .outline()
                            .icon(IconName::Plus)
                            .tooltip("New pod, from the built-in manifest")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add(false, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("node-shell-duplicate")
                            .small()
                            .outline()
                            .icon(IconName::Copy)
                            .tooltip("Duplicate the selected pod")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add(true, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("node-shell-delete")
                            .small()
                            .outline()
                            .icon(IconName::Delete)
                            .tooltip("Delete the selected pod")
                            .disabled(!custom)
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                    )
                    .child(
                        Button::new("node-shell-default")
                            .small()
                            .outline()
                            .icon(IconName::Star)
                            .tooltip("Use the selected pod when Shell is clicked")
                            .disabled(self.default == self.selected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.default = this.selected;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_pod(&self, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_2()
                .items_center()
                .child(div().w(px(80.)).text_color(t.text_muted).child(label))
                .child(div().flex_1().min_w_0().child(Input::new(input).small()))
        };
        let Some(p) = self.selected.and_then(|i| self.pods.get(i)) else {
            return v_flex()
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
                        .h(px(360.))
                        .aria_label("Built-in node-shell pod"),
                )
                .into_any_element();
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(field("Name", &p.name))
            .child(
                Editor::new(&p.manifest)
                    .h(px(272.))
                    .aria_label("Node-shell pod manifest"),
            )
            .child(field("Container", &p.container))
            .child(field("Command", &p.command))
            .into_any_element()
    }
}

impl Render for NodeShellsEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        v_flex()
            .gap_2()
            .child(div().text_color(t.text_muted).child(
                "A node shell starts a pod from a manifest: orlens pins it to the node \
                 (spec.nodeName), labels it, and makes its name a prefix so shells don't \
                 collide. The command is split on spaces; blank runs the host's shell.",
            ))
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(self.render_list(cx))
                    .child(self.render_pod(cx)),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(div().text_color(t.danger).child(e))
            })
    }
}

impl AppShell {
    /// Open the node-shell pods editor.
    pub fn open_node_shells_editor(window: &mut Window, cx: &mut Context<Self>) {
        // One dialog at a time: e.g. Settings makes way.
        window.close_dialog(cx);
        let editor = cx.new(|cx| NodeShellsEditor::new(window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            let on_ok = editor.clone();
            dialog
                .title("Node Shell Pods")
                .w(px(880.))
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
    use super::NodeShellsEditor;
    use crate::settings::{NodeShellPod, NodeShellSettings};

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
            })
            .map(|(i, _)| i)
        };
        assert_eq!(check(vec![pod("a", ok), pod("b", ok)]), None);
        assert_eq!(check(vec![pod("a", ok), pod("", ok)]), Some(1));
        assert_eq!(check(vec![pod("built-in", ok)]), Some(0));
        assert_eq!(check(vec![pod("a", ok), pod("a", ok)]), Some(1));
        assert_eq!(check(vec![pod("a", "spec: {}\n")]), Some(0));
    }
}
