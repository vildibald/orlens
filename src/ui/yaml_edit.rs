//! The dock's YAML tabs: the fixed YAML tab shows the drawer's object
//! read-only; Edit opens the object in an editor tab of its own, where it is
//! edited and applied: Edit → Review (a server-side dry-run apply, shown as
//! a diff) → Apply.
//!
//! Each editor tab is pinned to its object, not to the table cursor, so
//! several objects can be edited at once while the drawer follows the
//! selection.
//!
//! An editor tab can also create a new object: from an empty skeleton (the
//! dock's New resource button) or a template of the page's kind (the page's
//! + button). Review dry-runs the create; Create sends it.

use std::fmt::Write as _;
use std::rc::Rc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::diff::{Diff, DiffFile, DiffState};
use gpui_kit::component::highlighter::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::input::{Editor, EditorState, Position};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use k8s_openapi::serde_json::Value;

use super::theme::{Tokens, tokens, zpx};
use crate::app::{AppShell, DockTab, FullObject};
use crate::backend::Backend;
use crate::backend::apply::{
    self, ApplyError, ApplyOpts, ObjectRef, YamlError, apply_body, create_body, field_line,
};
use crate::backend::discovery::ApiResourceInfo;
use crate::backend::store::{Uid, details};
use crate::backend::template;
use crate::ui::guard;
use crate::ui::resource_table::{ApplyTarget, Extra};

/// The dock's fixed YAML tab: the drawer's object, read-only.
pub struct YamlTab {
    /// Emptied when the drawer closes.
    pub editor: Entity<EditorState>,
    /// Whether the object shows `metadata.managedFields`.
    pub show_managed_fields: bool,
}

impl YamlTab {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            editor: yaml_editor(window, cx),
            show_managed_fields: false,
        }
    }
}

pub fn yaml_editor(window: &mut Window, cx: &mut App) -> Entity<EditorState> {
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language("yaml")
            .folding(true)
            .soft_wrap(false)
            .line_number(true)
    })
}

/// An object open in an editor tab of the dock.
pub struct YamlEditTab {
    pub id: u64,
    pub view: Entity<YamlEditor>,
    _sub: Subscription,
}

type Then = Rc<dyn Fn(&mut Window, &mut App)>;

/// Ask whether to drop unapplied edits (`what` names them), then run `then`.
fn confirm_discard(what: &str, window: &mut Window, cx: &mut App, then: Then) {
    let description = format!("Your edits to {what} have not been applied.");
    window.open_alert_dialog(cx, move |alert, _, _| {
        let then = then.clone();
        alert
            .title("Discard YAML changes?")
            .description(description.clone())
            .ok_text("Discard")
            .ok_variant(ButtonVariant::Danger)
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                then(window, cx);
                true
            })
    });
}

impl AppShell {
    /// The YAML text of the drawer's object.
    fn object_yaml(&self) -> String {
        match (&self.selected_row, &self.full_object) {
            (Some(_), FullObject::Loaded(e)) => {
                details::yaml(e.object.clone(), self.yaml.show_managed_fields)
            }
            _ => String::new(),
        }
    }

    /// Show the drawer object's YAML in the fixed YAML tab.
    pub fn refresh_yaml(&self, window: &mut Window, cx: &mut Context<Self>) {
        let yaml = self.object_yaml();
        self.set_yaml(yaml, window, cx);
    }

    pub fn toggle_managed_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.yaml.show_managed_fields = !self.yaml.show_managed_fields;
        self.refresh_yaml(window, cx);
        cx.notify();
    }

    /// Edit the drawer's object in its own tab, or show the tab already
    /// editing it.
    pub fn yaml_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(uid), FullObject::Loaded(extra), Some(context)) =
            (&self.selected_row, &self.full_object, &self.active_context)
        else {
            return;
        };
        if guard::refuse(context, window, cx) {
            return;
        }
        let Some(target) = self.view.apply_target(uid, cx) else {
            return;
        };
        let open = self.yaml_edits.iter().find(|t| {
            let v = t.view.read(cx);
            v.context == **context
                && v.target().is_some_and(|t| {
                    t.kind == target.kind
                        && t.namespace == target.namespace
                        && t.name == target.name
                })
        });
        if let Some(tab) = open {
            self.show_dock_tab(DockTab::YamlEdit(tab.id), window, cx);
            return;
        }
        let (uid, context) = (uid.clone(), context.to_string());
        let view = cx.new(|cx| YamlEditor::new(uid, target, context, &extra.object, window, cx));
        self.add_yaml_edit(view, window, cx);
    }

    /// Open an editor tab that creates a new object: a template of `kind`
    /// (its spec fields read from the cluster's `OpenAPI` schema), or for
    /// `None` an empty skeleton of any kind.
    pub fn yaml_new(
        &mut self,
        kind: Option<ApiResourceInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(context) = self.active_context.as_ref().map(ToString::to_string) else {
            return;
        };
        if guard::refuse(&context, window, cx) {
            return;
        }
        let ns = self.namespace.clone().unwrap_or_else(|| "default".into());
        let view = cx.new(|cx| YamlEditor::new_object(kind, ns, context, window, cx));
        self.add_yaml_edit(view, window, cx);
    }

    /// Show editor `view` in a new dock tab.
    fn add_yaml_edit(&mut self, view: Entity<YamlEditor>, window: &Window, cx: &mut Context<Self>) {
        self.next_tab_id += 1;
        let id = self.next_tab_id;
        let sub = cx.subscribe_in(&view, window, move |this, _, ev, window, cx| match ev {
            YamlEditorEvent::Close => this.remove_yaml_edit(id, cx),
            YamlEditorEvent::Applied(uid) => {
                this.remove_yaml_edit(id, cx);
                // Show the new state in the drawer and the YAML tab.
                if this.selected_row.as_ref() == Some(uid) {
                    this.open_drawer(uid.clone(), window, cx);
                }
            }
        });
        self.yaml_edits.push(YamlEditTab {
            id,
            view,
            _sub: sub,
        });
        self.add_dock_tab(DockTab::YamlEdit(id), cx);
    }

    /// Close editor tab `id`, asking first if it has unapplied changes.
    pub fn close_yaml_edit(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.yaml_edits.iter().find(|t| t.id == id) {
            tab.view.update(cx, |v, cx| v.cancel(window, cx));
        }
    }

    /// Drop editor tab `id`, showing its neighbour if it was shown.
    fn remove_yaml_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.yaml_edits.iter().position(|t| t.id == id) else {
            return;
        };
        self.forget_dock_tab(DockTab::YamlEdit(id), cx);
        self.yaml_edits.remove(ix);
        cx.notify();
    }

    /// Close the editor tabs whose context fails `keep`, dropping their edits.
    pub fn close_yaml_edits(&mut self, keep: impl Fn(&str) -> bool, cx: &mut Context<Self>) {
        let gone: Vec<u64> = self
            .yaml_edits
            .iter()
            .filter(|t| !keep(&t.view.read(cx).context))
            .map(|t| t.id)
            .collect();
        for id in gone {
            self.remove_yaml_edit(id, cx);
        }
    }
}

pub enum YamlEditorEvent {
    /// Applied: the tab is done; the object behind the uid changed.
    Applied(Uid),
    /// Cancelled, with any changes dropped.
    Close,
}

/// An edit of one object's YAML, or a new object's.
pub struct YamlEditor {
    mode: Mode,
    /// Context the object lives in.
    pub context: String,
    editor: Entity<EditorState>,
    /// The YAML the edit started from; the diff's "before" side (empty
    /// when creating).
    original: String,
    stage: Stage,
    /// A request is running.
    busy: bool,
    /// The last attempt failed because the object changed meanwhile.
    stale: bool,
    /// Errors not shown as editor diagnostics.
    errors: Vec<String>,
    task: Task<()>,
    diff_sub: Option<Subscription>,
}

impl EventEmitter<YamlEditorEvent> for YamlEditor {}

enum Mode {
    /// Editing an existing object.
    Edit {
        /// Table row of the object, to refresh the drawer after applying.
        uid: Uid,
        target: ApplyTarget,
        /// What the edit must keep (kind, name, …).
        live: ObjectRef,
    },
    /// Creating a new object.
    Create {
        /// The kind the template is of; `None` for any kind.
        kind: Option<String>,
        /// Namespace of a namespaced object whose YAML names none.
        default_ns: String,
        /// The template is still being built.
        loading: bool,
    },
}

enum Stage {
    Editing,
    /// The dry run succeeded: what applying `body` changes.
    Reviewing {
        diff: Entity<DiffState>,
        body: Value,
        /// Take over fields other managers own.
        force: bool,
        additions: usize,
        deletions: usize,
    },
}

impl YamlEditor {
    fn new(
        uid: Uid,
        target: ApplyTarget,
        context: String,
        object: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let original = details::yaml(object.clone(), false);
        let editor = yaml_editor(window, cx);
        editor.update(cx, |e, cx| {
            e.set_value(original.clone(), window, cx);
            e.focus(window, cx);
        });
        Self {
            mode: Mode::Edit {
                uid,
                target,
                live: ObjectRef::from_value(object),
            },
            context,
            editor,
            original,
            stage: Stage::Editing,
            busy: false,
            stale: false,
            errors: Vec::new(),
            task: Task::ready(()),
            diff_sub: None,
        }
    }

    /// An editor creating a new object: `kind`'s template, filled in from
    /// its schema once fetched, or for `None` an empty skeleton.
    fn new_object(
        kind: Option<ApiResourceInfo>,
        default_ns: String,
        context: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = kind.as_ref().map_or_else(
            || template::to_yaml(&template::skeleton(None, None, Some(&default_ns))),
            |k| template::template(k, Some(&default_ns), None),
        );
        let editor = yaml_editor(window, cx);
        editor.update(cx, |e, cx| {
            e.set_value(text.clone(), window, cx);
            e.focus(window, cx);
        });
        let task = kind.clone().map_or_else(
            || Task::ready(()),
            |info| {
                let (ctx, ns) = (context.clone(), default_ns.clone());
                let fut = Backend::global(cx).request(async move |pool| {
                    let client = pool.client(Some(&ctx)).await?;
                    template::fetch_schema(client, &info)
                        .await
                        .map(|s| template::template(&info, Some(&ns), Some(&s)))
                });
                cx.spawn_in(window, async move |this, cx| {
                    let res = fut.await;
                    let _ =
                        this.update_in(cx, |this, window, cx| this.on_template(res, window, cx));
                })
            },
        );
        Self {
            mode: Mode::Create {
                loading: kind.is_some(),
                kind: kind.map(|k| k.kind),
                default_ns,
            },
            context,
            editor,
            // Template text is not an edit: it closes without asking.
            original: text,
            stage: Stage::Editing,
            busy: false,
            stale: false,
            errors: Vec::new(),
            task,
            diff_sub: None,
        }
    }

    /// The schema-built template arrived: show it, unless the skeleton was
    /// edited meanwhile.
    fn on_template(
        &mut self,
        res: anyhow::Result<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Mode::Create { loading, .. } = &mut self.mode {
            *loading = false;
        }
        match res {
            Ok(text) if !self.dirty(cx) => {
                self.original.clone_from(&text);
                self.editor
                    .update(cx, |e, cx| e.set_value(text, window, cx));
            }
            Ok(_) => {}
            Err(e) => self.errors.push(format!(
                "No schema for the template, only its skeleton: {e:#}"
            )),
        }
        cx.notify();
    }

    /// The object being edited; `None` when creating one.
    pub const fn target(&self) -> Option<&ApplyTarget> {
        match &self.mode {
            Mode::Edit { target, .. } => Some(target),
            Mode::Create { .. } => None,
        }
    }

    /// The kind being created; `None` when editing or for any kind.
    pub fn create_kind(&self) -> Option<&str> {
        match &self.mode {
            Mode::Edit { .. } => None,
            Mode::Create { kind, .. } => kind.as_deref(),
        }
    }

    const fn is_create(&self) -> bool {
        matches!(self.mode, Mode::Create { .. })
    }

    /// `Deployment default/web`, or `new Deployment` when creating.
    fn label(&self) -> String {
        match &self.mode {
            Mode::Edit { target, .. } => target.label(),
            Mode::Create { kind, .. } => format!("new {}", kind.as_deref().unwrap_or("resource")),
        }
    }

    /// Whether the edit changed the text it started from.
    pub fn dirty(&self, cx: &App) -> bool {
        *self.editor.read(cx).value() != *self.original
    }

    /// Send `body`: an apply of the edited object, or a create. A create
    /// asks the server which resource its `apiVersion` and `kind` name, and
    /// puts a namespaced object without a namespace in the default one.
    fn send(
        &self,
        mut body: Value,
        opts: ApplyOpts,
        cx: &App,
    ) -> BoxFuture<'static, Result<Value, ApplyError>> {
        let default_ns = match &self.mode {
            Mode::Edit { target, .. } => {
                return target.apply(self.context.clone(), body, opts, cx);
            }
            Mode::Create { default_ns, .. } => default_ns.clone(),
        };
        let context = self.context.clone();
        let fut = Backend::global(cx).request(async move |pool| {
            let client = pool.client(Some(&context)).await?;
            let got = ObjectRef::from_value(&body);
            let (group, version) = got
                .api_version
                .rsplit_once('/')
                .unwrap_or(("", got.api_version.as_str()));
            let gvk = kube::api::GroupVersionKind::gvk(group, version, &got.kind);
            let (ar, caps) = match kube::discovery::pinned_kind(&client, &gvk).await {
                Ok(found) => found,
                Err(e) => {
                    return Ok(Err(ApplyError::Other(anyhow::anyhow!(
                        "The cluster serves no kind {} in {}: {e}",
                        got.kind,
                        got.api_version
                    ))));
                }
            };
            let namespaced = caps.scope == kube::discovery::Scope::Namespaced;
            let mut namespace = got.namespace;
            if namespaced && namespace.is_empty() {
                namespace = default_ns;
                if let Some(meta) = body.get_mut("metadata").and_then(Value::as_object_mut) {
                    meta.insert("namespace".into(), namespace.clone().into());
                }
            }
            Ok(apply::create(client, &ar, namespaced, &namespace, &body, opts.dry_run).await)
        });
        async move { fut.await.map_err(ApplyError::from)? }.boxed()
    }

    /// Run `then` now if the edit has no unapplied changes, otherwise once
    /// the user agrees to drop them.
    fn confirm_discard(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !self.dirty(cx) {
            cx.defer_in(window, move |this, window, cx| then(this, window, cx));
            return;
        }
        let this = cx.entity().downgrade();
        confirm_discard(
            &self.label(),
            window,
            cx,
            Rc::new(move |window, cx| {
                let _ = this.update(cx, |this, cx| then(this, window, cx));
            }),
        );
    }

    /// Cancel: close the tab, after confirming if the edit changed anything.
    pub fn cancel(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_discard(window, cx, |_, _, cx| cx.emit(YamlEditorEvent::Close));
    }

    /// Back from the review to the editor, keeping the text.
    fn back(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Editing;
        self.diff_sub = None;
        cx.notify();
    }

    /// Check the edited YAML, then dry-run apply it and show what changes.
    fn review(&mut self, force: bool, window: &Window, cx: &mut Context<Self>) {
        if self.refused(cx) {
            return;
        }
        let Some((body, text)) = self.checked_body(cx) else {
            return;
        };
        self.busy = true;
        let opts = ApplyOpts {
            dry_run: true,
            force,
        };
        let fut = self.send(body.clone(), opts, cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            let res = fut.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.on_dry_run(res, body, force, &text, window, cx);
            });
        });
        cx.notify();
    }

    /// Whether changes to this tab's context are blocked (it may have
    /// turned read-only since the tab opened); if so, says why.
    fn refused(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(why) = guard::mutation_blocked(&self.context, cx) else {
            return false;
        };
        self.errors = vec![format!("{why}: nothing is applied.")];
        cx.notify();
        true
    }

    /// The editor's text and its apply body, with earlier errors cleared;
    /// `None` (and the reason shown) if it cannot be applied.
    fn checked_body(&mut self, cx: &mut Context<Self>) -> Option<(Value, String)> {
        let text = self.editor.read(cx).value().to_string();
        self.errors.clear();
        self.stale = false;
        let res = match &self.mode {
            Mode::Edit { live, .. } => apply_body(&text, live),
            Mode::Create { .. } => create_body(&text),
        };
        let diags = match &res {
            Err(YamlError::Parse { line, col, msg }) => {
                let at = Position::new(*line, *col);
                let end = Position::new(*line, col + 1);
                self.errors
                    .push("The YAML does not parse; see the marked line.".into());
                vec![Diagnostic::new(at..end, msg.clone()).with_severity(DiagnosticSeverity::Error)]
            }
            Err(e @ YamlError::Mismatch(_)) => {
                self.errors.push(e.to_string());
                Vec::new()
            }
            Ok(_) => Vec::new(),
        };
        self.set_diagnostics(diags, cx);
        cx.notify();
        res.ok().map(|body| (body, text))
    }

    /// Apply the editor's text right away, taking over fields other
    /// managers own, once the user confirms: no dry run, no diff.
    fn force_apply(&self, window: &mut Window, cx: &mut Context<Self>) {
        let label = self.label();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(format!("Force apply {label}?"))
                .description(
                    "The YAML in the editor is applied as is, without a review. \
                     Fields other managers own are taken over by orlens.",
                )
                .ok_text("Force apply")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        if let Some((body, text)) = this.checked_body(cx) {
                            this.run_apply(body, true, text, window, cx);
                        }
                    });
                    true
                })
        });
    }

    fn on_dry_run(
        &mut self,
        res: Result<Value, ApplyError>,
        body: Value,
        force: bool,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        let result = match res {
            Ok(r) => r,
            Err(e) => {
                self.on_apply_error(e, text, window, cx);
                return;
            }
        };
        let after = details::yaml(result, false);
        let name = format!("{}.yaml", ObjectRef::from_value(&body).name);
        let patch = apply::unified_diff(&self.original, &after, &name);
        let files: Vec<DiffFile> = DiffFile::parse(&patch)
            .unwrap_or_default()
            .into_iter()
            .map(|f| f.with_language("yaml"))
            .collect();
        let (additions, deletions) = files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.additions(), d + f.deletions()));
        if additions + deletions == 0 {
            window.push_notification(Notification::info("No changes to apply"), cx);
            cx.notify();
            return;
        }
        let diff = cx.new(|cx| DiffState::new(files, cx).with_context_lines(Some(3)));
        self.diff_sub = Some(cx.observe(&diff, |_, _, cx| cx.notify()));
        self.stage = Stage::Reviewing {
            diff,
            body,
            force,
            additions,
            deletions,
        };
        cx.notify();
    }

    /// Apply the reviewed change for real.
    fn apply(&mut self, window: &Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().to_string();
        let Stage::Reviewing { body, force, .. } = &self.stage else {
            return;
        };
        let (body, force) = (body.clone(), *force);
        self.run_apply(body, force, text, window, cx);
    }

    /// Apply `body` (from editor text `text`) for real.
    fn run_apply(
        &mut self,
        body: Value,
        force: bool,
        text: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.refused(cx) {
            return;
        }
        let opts = ApplyOpts {
            dry_run: false,
            force,
        };
        let fut = self.send(body, opts, cx);
        self.busy = true;
        self.task = cx.spawn_in(window, async move |this, cx| {
            let res = fut.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.on_applied(res, &text, window, cx);
            });
        });
        cx.notify();
    }

    fn on_applied(
        &mut self,
        res: Result<Value, ApplyError>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        let obj = match res {
            Ok(obj) => obj,
            Err(e) => {
                self.on_apply_error(e, text, window, cx);
                return;
            }
        };
        match &self.mode {
            Mode::Edit { uid, target, .. } => {
                let label = target.label();
                window.push_notification(Notification::success(format!("Applied {label}")), cx);
                cx.emit(YamlEditorEvent::Applied(uid.clone()));
            }
            Mode::Create { .. } => {
                let o = ObjectRef::from_value(&obj);
                let path = if o.namespace.is_empty() {
                    o.name
                } else {
                    format!("{}/{}", o.namespace, o.name)
                };
                let msg = format!("Created {} {path}", o.kind);
                window.push_notification(Notification::success(msg), cx);
                cx.emit(YamlEditorEvent::Close);
            }
        }
    }

    /// Show why a dry run or apply failed, back in the editor.
    fn on_apply_error(
        &mut self,
        e: ApplyError,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stage = Stage::Editing;
        self.diff_sub = None;
        let mut diags = Vec::new();
        match e {
            ApplyError::Conflicts(conflicts) => {
                self.errors
                    .push("Fields owned by other managers would change.".into());
                Self::confirm_force(&conflicts, window, cx);
            }
            ApplyError::Stale(msg) => {
                self.stale = true;
                self.errors.push(format!(
                    "The object changed on the server since the edit started ({msg}). \
                     Reload to edit the latest version."
                ));
            }
            ApplyError::Invalid { message, causes } => {
                self.errors.push(message);
                for (field, msg) in causes {
                    match field.as_deref().and_then(|f| field_line(text, f)) {
                        Some(line) => diags.push(line_diagnostic(text, line, msg)),
                        None => self.errors.push(msg),
                    }
                }
            }
            ApplyError::Other(e) => self.errors.push(format!("{e:#}")),
        }
        self.set_diagnostics(diags, cx);
        cx.notify();
    }

    /// Ask whether to take over the conflicting fields, and review again
    /// with force if so.
    fn confirm_force(conflicts: &[String], window: &mut Window, cx: &mut Context<Self>) {
        const SHOWN: usize = 8;
        let mut description = conflicts
            .iter()
            .take(SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        if conflicts.len() > SHOWN {
            let _ = write!(description, "\n…and {} more", conflicts.len() - SHOWN);
        }
        description.push_str("\n\nForce apply makes orlens the owner of these fields.");
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Fields owned by other managers")
                .description(description.clone())
                .ok_text("Force apply")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.review(true, window, cx));
                    true
                })
        });
    }

    /// Restart the edit from the object's current state on the server.
    fn reload(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_discard(window, cx, |this, window, cx| {
            let Some(target) = this.target() else {
                return;
            };
            let fut = target.fetch(this.context.clone(), cx);
            this.busy = true;
            this.task = cx.spawn_in(window, async move |this, cx| {
                let res = fut.await;
                let _ = this.update_in(cx, |this, window, cx| this.on_reloaded(res, window, cx));
            });
            cx.notify();
        });
    }

    fn on_reloaded(
        &mut self,
        res: anyhow::Result<Extra>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.errors.clear();
        match res {
            Ok(extra) => {
                self.stale = false;
                self.stage = Stage::Editing;
                self.diff_sub = None;
                if let Mode::Edit { live, .. } = &mut self.mode {
                    *live = ObjectRef::from_value(&extra.object);
                }
                self.original = details::yaml(extra.object, false);
                let text = self.original.clone();
                self.editor
                    .update(cx, |e, cx| e.set_value(text, window, cx));
                self.set_diagnostics(Vec::new(), cx);
            }
            Err(e) => self.errors.push(format!("Cannot reload: {e:#}")),
        }
        cx.notify();
    }

    /// Replace the editor's diagnostics.
    fn set_diagnostics(&self, diags: Vec<Diagnostic>, cx: &mut Context<Self>) {
        self.editor.update(cx, |state, cx| {
            let text = state.text().clone();
            if let Some(set) = state.diagnostics_mut() {
                set.reset(&text);
                set.extend(diags);
            }
            cx.notify();
        });
    }

    /// Title and buttons: editing (Reload, Cancel, Force apply, Review) or
    /// reviewing (Back, Apply).
    /// The toolbar's title, and why nothing can be applied if so.
    fn title_row(&self, t: &Tokens, blocked: Option<&'static str>) -> Div {
        let loading = matches!(self.mode, Mode::Create { loading: true, .. });
        let title = match &self.stage {
            Stage::Editing if loading => format!(
                "New {}: loading its schema…",
                self.label().trim_start_matches("new ")
            ),
            Stage::Editing if self.is_create() => format!("Creating {}", self.label()),
            Stage::Editing => format!("Editing {}", self.label()),
            Stage::Reviewing {
                additions,
                deletions,
                force,
                ..
            } => format!(
                "Review {}: +{additions} −{deletions}{}",
                self.label(),
                if *force { " (force)" } else { "" }
            ),
        };
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(t.separator)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(zpx(12.))
                    .text_color(t.text_muted)
                    .child(title),
            )
            .when_some(blocked, |r, why| {
                r.child(div().text_size(zpx(12.)).text_color(t.warning).child(why))
            })
    }

    fn toolbar(&self, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let blocked = guard::mutation_blocked(&self.context, cx);
        let row = self.title_row(&t, blocked);
        match &self.stage {
            Stage::Editing => row
                .when(self.stale, |r| {
                    r.child(
                        Button::new("reload-yaml")
                            .small()
                            .ghost()
                            .label("Reload")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                    )
                })
                .child(
                    Button::new("cancel-yaml")
                        .small()
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                )
                .when(!self.is_create(), |r| {
                    r.child(
                        Button::new("force-apply-yaml")
                            .small()
                            .ghost()
                            .label("Force apply")
                            .disabled(self.busy || blocked.is_some())
                            .tooltip(
                                "Apply the editor's YAML now, without a review, taking over \
                             conflicting fields",
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.force_apply(window, cx)),
                            ),
                    )
                })
                .child(
                    Button::new("review-yaml")
                        .small()
                        .primary()
                        .label("Review")
                        .loading(self.busy)
                        .disabled(
                            blocked.is_some()
                                || matches!(self.mode, Mode::Create { loading: true, .. }),
                        )
                        .tooltip(if self.is_create() {
                            "Dry-run the create on the server and show the object"
                        } else {
                            "Dry-run the change on the server and show the diff"
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.review(false, window, cx);
                        })),
                ),
            Stage::Reviewing { force, .. } => row
                .child(
                    Button::new("back-yaml")
                        .small()
                        .ghost()
                        .label("Back")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                )
                .child(
                    Button::new("apply-yaml")
                        .small()
                        .when_else(*force, ButtonVariants::danger, ButtonVariants::primary)
                        .label(if self.is_create() { "Create" } else { "Apply" })
                        .loading(self.busy)
                        .disabled(blocked.is_some())
                        .tooltip(if self.is_create() {
                            "Create the object, as field manager \"orlens\""
                        } else {
                            "Server-side apply as field manager \"orlens\". Removing a field \
                             another manager owns does not delete it."
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                ),
        }
    }
}

impl Render for YamlEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = match &self.stage {
            Stage::Reviewing { diff, .. } => div()
                .size_full()
                .child(Diff::new(diff).line_number(true).syntax_highlight(true))
                .into_any_element(),
            Stage::Editing => Editor::new(&self.editor)
                .readonly(self.busy || matches!(self.mode, Mode::Create { loading: true, .. }))
                .bordered(false)
                .h_full()
                .aria_label("Resource YAML")
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .child(self.toolbar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .when(!self.errors.is_empty(), |d| {
                d.child(
                    v_flex()
                        .id("yaml-errors")
                        .max_h(px(120.))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .border_t_1()
                        .border_color(t.separator)
                        .text_size(zpx(12.))
                        .text_color(t.danger)
                        .children(self.errors.iter().map(|e| div().child(e.clone()))),
                )
            })
    }
}

/// An error spanning line `line` of `text`.
fn line_diagnostic(text: &str, line: u32, msg: String) -> Diagnostic {
    let len = text
        .lines()
        .nth(line as usize)
        .map_or(0, |l| u32::try_from(l.chars().count()).unwrap_or(u32::MAX));
    Diagnostic::new(Position::new(line, 0)..Position::new(line, len), msg)
        .with_severity(DiagnosticSeverity::Error)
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
    use super::Stage;
    use crate::backend::testutil as cluster;
    use crate::ui::testutil::{settle, shell_on_pod};
    use k8s_openapi::api::core::v1::{ConfigMap, Pod};

    // The scenario lives in a plain fn: `#[gpui::test]` overflows rustc's
    // stack expanding long bodies.
    #[gpui::test]
    async fn edits_reviews_and_applies_a_pod_label(cx: &mut gpui::TestAppContext) {
        edit_a_pod_label(cx).await;
    }

    #[gpui::test]
    async fn creates_a_config_map_from_yaml(cx: &mut gpui::TestAppContext) {
        create_a_config_map(cx).await;
    }

    async fn create_a_config_map(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, _uid)) =
            shell_on_pod(cx, "yaml-new", "yaml-new-pod", "sleep 3600").await
        else {
            return;
        };
        let yaml = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: created-cm\n  \
                    labels:\n    empty:\ndata:\n  key: value\n  unset:\n";
        let open_and_review = |vcx: &mut gpui::VisualTestContext| {
            app.update_in(vcx, |shell, window, cx| shell.yaml_new(None, window, cx));
            let editor = app.read_with(vcx, |shell, _| {
                shell.yaml_edits.last().unwrap().view.clone()
            });
            editor.update_in(vcx, |e, window, cx| {
                e.editor.update(cx, |s, cx| s.set_value(yaml, window, cx));
                e.review(false, window, cx);
            });
            editor
        };

        // Dry run, review, create; the empty values are left out.
        let editor = open_and_review(&mut vcx);
        settle(&mut vcx, 3000).await;
        editor.read_with(&vcx, |e, _| {
            assert!(
                matches!(&e.stage, Stage::Reviewing { additions, .. } if *additions > 0),
                "errors: {:?}",
                e.errors
            );
        });
        editor.update_in(&mut vcx, |e, window, cx| e.apply(window, cx));
        settle(&mut vcx, 3000).await;
        let client = cluster::block_on(cluster::client()).unwrap();
        let cm = cluster::block_on(
            kube::Api::<ConfigMap>::namespaced(client, "default").get("created-cm"),
        )
        .unwrap();
        let data = cm.data.unwrap();
        assert_eq!(data.get("key").map(String::as_str), Some("value"));
        assert!(!data.contains_key("unset"));
        app.read_with(&vcx, |shell, _| {
            assert!(
                shell.yaml_edits.is_empty(),
                "created objects close their tab"
            )
        });

        // Creating it again fails and keeps the tab open.
        let editor = open_and_review(&mut vcx);
        settle(&mut vcx, 3000).await;
        editor.read_with(&vcx, |e, _| {
            assert!(matches!(e.stage, Stage::Editing));
            assert!(
                e.errors.iter().any(|m| m.contains("already exists")),
                "{:?}",
                e.errors
            );
        });
    }

    async fn edit_a_pod_label(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, _uid)) = shell_on_pod(cx, "yaml", "yaml-pod", "sleep 3600").await
        else {
            return;
        };
        app.update_in(&mut vcx, |shell, window, cx| shell.yaml_edit(window, cx));
        settle(&mut vcx, 500).await;
        let editor = app.read_with(&vcx, |shell, _| shell.yaml_edits[0].view.clone());

        // Invalid YAML is refused before anything is sent.
        editor.update_in(&mut vcx, |e, window, cx| {
            e.editor
                .update(cx, |s, cx| s.set_value("a: [unclosed", window, cx));
            e.review(false, window, cx);
        });
        settle(&mut vcx, 500).await;
        editor.read_with(&vcx, |e, _| assert!(matches!(e.stage, Stage::Editing)));

        // A real change: dry-run, review, apply.
        editor.update_in(&mut vcx, |e, window, cx| {
            let edited = e.original.replace(
                "    app: yaml-pod",
                "    app: yaml-pod\n    edited: \"yes\"",
            );
            assert_ne!(edited, e.original);
            e.editor.update(cx, |s, cx| s.set_value(edited, window, cx));
            e.review(false, window, cx);
        });
        settle(&mut vcx, 3000).await;
        editor.read_with(&vcx, |e, _| {
            assert!(matches!(&e.stage, Stage::Reviewing { additions, .. } if *additions > 0));
        });
        editor.update_in(&mut vcx, |e, window, cx| e.apply(window, cx));
        settle(&mut vcx, 3000).await;

        let client = cluster::block_on(cluster::client()).unwrap();
        let pod =
            cluster::block_on(kube::Api::<Pod>::namespaced(client, "default").get("yaml-pod"))
                .unwrap();
        assert_eq!(
            pod.metadata
                .labels
                .unwrap()
                .get("edited")
                .map(String::as_str),
            Some("yes")
        );
        app.read_with(&vcx, |shell, _| {
            assert!(shell.yaml_edits.is_empty(), "applied edits close their tab")
        });
    }
}
