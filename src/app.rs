use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::table::TableEvent;
use gpui_kit::component::{IndexPath, WindowExt as _};
#[allow(unused_imports)]
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::clients::{KubeconfigSummary, Logins};
use crate::backend::context_tabs::secret_request;
use crate::backend::custom_namespaces;
use crate::backend::discovery::{self, API_NAV_PREFIX, ApiResourceInfo};
use crate::backend::filters::{self, CompiledFilter, FILTER_NAV_PREFIX, ObjectFilter};
use crate::backend::freelens;
use crate::backend::kubeconfig::{ContextInfo, Source};
use crate::backend::namespaces::{self, NsEvent};
use crate::backend::overview::WarningTarget;
use crate::backend::sections::CompiledSection;
use crate::backend::store::rows::PrinterColumn;
use crate::backend::store::{Uid, demo};
use crate::backend::trust::{self, TrustRequest, TrustScope};
use crate::backend::volumes::{VolumeTarget, poll_volumes, volume_history};
use crate::backend::{Backend, StreamGuard, bridge, stats};
use crate::settings::{AppSettings, CustomNamespace, SidebarTab};
use crate::ui::clusters::ContextsList;
use crate::ui::dock_layout::{DockLayout, Pane};
use crate::ui::filters_editor::FilterHits;
use crate::ui::guard;
use crate::ui::keymap::DoubleShift;
use crate::ui::kubeconfig_manager::KubeconfigManager;
use crate::ui::logs::LogTab;
use crate::ui::overview::{OverviewEvent, OverviewPage};
use crate::ui::port_forwards::{self, PortForward};
use crate::ui::resource_table::warm::{ViewKey, WarmViews};
use crate::ui::resource_table::{Extra, ResourceView, builtin_nav, each_table, nav_namespaced};
use crate::ui::secret_prompt::Retry;
use crate::ui::terminal::ShellTab;
use crate::ui::volume_usage::VolumeUsageState;
use crate::ui::yaml_edit::{YamlEditTab, YamlTab};
use crate::ui::{
    actions, bottom_dock, commands, details, hotbar, main_area, sidebar, status_bar,
    theme::{dpx, tokens},
};
use crate::workspace::Workspace;

/// How often the active context is re-probed to notice lost connections.
const HEARTBEAT: Duration = Duration::from_secs(30);

/// Connection state of a context, as last reported by the backend.
#[derive(Clone)]
pub enum ConnState {
    Connecting,
    /// The exec auth plugin waits for an interactive login; holds the URL
    /// it printed, if any.
    WaitingForLogin(Option<String>),
    /// The context's auth would run a program from a loaded kubeconfig
    /// that the user has not trusted yet.
    NeedsTrust(Arc<TrustRequest>),
    /// Connected; holds the API server's git version.
    Connected(String),
    Error(String),
}

/// Contexts from the kubeconfig.
pub enum Contexts {
    Loading,
    Loaded(Vec<ContextInfo>),
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockTab {
    Yaml,
    /// The YAML editor tab with this id.
    YamlEdit(u64),
    /// The log tab with this id.
    Logs(u64),
    /// The shell tab with this id.
    Shell(u64),
}

/// An object to select once the view that lists it (nav id `nav`) has
/// loaded: by uid, else by namespace and name.
pub struct PendingReveal {
    nav: SharedString,
    uid: Option<Uid>,
    namespace: String,
    name: String,
}

/// What a context showed when the user switched away from it, restored
/// when it is shown again. Its dock tabs stay open meanwhile, hidden.
struct SavedView {
    dock: DockLayout,
    dock_open: bool,
    namespace: Option<String>,
    custom_ns: Option<custom_namespaces::Pick>,
    nav_selected: SharedString,
    nav_title: SharedString,
    nav_expanded: Vec<SharedString>,
}

/// The selected row's full object, fetched on demand while the drawer is open.
pub enum FullObject {
    Loading,
    Loaded(Box<Extra>),
    Error(String),
}

pub struct AppShell {
    pub contexts: Contexts,
    /// Context the UI is showing; `None` until the kubeconfig is loaded.
    pub active_context: Option<SharedString>,
    /// Status of every context probed this session.
    pub conn: HashMap<SharedString, ConnState>,
    /// Contexts waiting for an interactive login, as the backend reports them.
    logins: Logins,
    /// State of each context in `logins` from before its login, restored
    /// when the login ends.
    pre_login: HashMap<SharedString, ConnState>,
    /// Feeds `logins`; dropping it stops the subscription.
    _login_watch: (Task<()>, StreamGuard),
    pub context_select: Entity<SelectState<SearchableVec<String>>>,
    /// The list of all contexts (the hotbar's first button).
    pub contexts_list: ContextsList,
    /// Nav id of the selected item (static label, or `ApiResourceInfo::nav_id`).
    pub nav_selected: SharedString,
    /// Title shown above the resource table.
    pub nav_title: SharedString,
    /// Static groups the user collapsed (open by default).
    pub nav_collapsed: Vec<SharedString>,
    /// Discovered API groups the user expanded (collapsed by default).
    pub nav_expanded: Vec<SharedString>,
    /// Discovery result for the active cluster.
    pub api_resources: ApiResources,
    /// The `[[sections]]` of settings.toml, compiled.
    pub custom_sections: Vec<CompiledSection>,
    /// The `[[filters]]` of settings.toml (and the active context's), compiled.
    pub custom_filters: Vec<CompiledFilter>,
    /// Which kinds hold objects each custom filter passes, by filter name.
    pub filter_hits: HashMap<String, FilterHits>,
    /// Running probes of `filter_hits`, by filter name; dropping one stops it.
    pub(crate) filter_probes: HashMap<String, Task<()>>,
    /// The sidebar tab shown.
    pub sidebar_tab: SidebarTab,
    /// `None` = all namespaces.
    pub namespace: Option<String>,
    /// The custom namespace value picked instead of a namespace, if any;
    /// `namespace` is `None` meanwhile.
    pub custom_ns: Option<custom_namespaces::Pick>,
    /// The usable custom namespaces of settings.toml (and the active
    /// context's).
    pub custom_ns_defs: Vec<CustomNamespace>,
    /// Values found for each custom namespace, by its name.
    pub custom_ns_values: BTreeMap<String, BTreeSet<String>>,
    /// What the last scan found, by label and kind.
    pub custom_ns_scanned: custom_namespaces::Scanned,
    /// The selector's custom entries, as last listed.
    custom_ns_items: Vec<custom_namespaces::Pick>,
    /// The running scan of `custom_ns_values`; dropping it stops it.
    pub(crate) custom_ns_scan: Option<Task<()>>,
    pub namespace_select: Entity<SelectState<SearchableVec<String>>>,
    /// Namespace names of the active context, kept live by `ns_watch`.
    namespaces: BTreeSet<String>,
    /// Namespace watch of the active context; dropping it stops the watch.
    ns_watch: Option<(Task<()>, StreamGuard)>,
    _subscriptions: Vec<Subscription>,
    pub search: Entity<InputState>,
    /// Row shown in the details drawer: the table's cursor row.
    pub selected_row: Option<Uid>,
    /// Live table for the selected nav item; dropping it stops the watch.
    pub view: ResourceView,
    /// Subscriptions to `view`'s table, replaced with it.
    view_subs: Vec<Subscription>,
    /// What `view` shows, so it can be kept in `warm` when left.
    view_key: Option<ViewKey>,
    /// Recently shown views, still watching, so going back is instant.
    warm: WarmViews,
    /// Columns of discovered resources' views, so a view that left `warm`
    /// starts without looking them up again.
    dynamic_columns: HashMap<ViewKey, Vec<PrinterColumn>>,
    /// The Workloads Overview or Cluster page, when one is open; dropping
    /// it stops its watches.
    pub overview: Option<OverviewPage>,
    overview_sub: Option<Subscription>,
    /// What `overview` shows, so it can be kept in `warm_overviews` when left.
    overview_key: Option<ViewKey>,
    /// Recently shown overview pages, kept watching like `warm`, so returning to one
    /// doesn't list everything again.
    warm_overviews: WarmViews<(OverviewPage, Subscription)>,
    /// An object an overview page asked to show, selected once its view
    /// has loaded.
    pending_reveal: Option<PendingReveal>,
    pub full_object: FullObject,
    /// (namespace, name) of the drawer's object, to find it again when it is
    /// deleted and recreated under a new uid.
    drawer_ident: Option<(String, String)>,
    full_object_task: Task<()>,
    /// Usage of the claims behind the drawer's PVC or pod; `None` for other
    /// objects and pods that mount no claim.
    pub volume_usage: Option<VolumeUsageState>,
    /// Whether the drawer shows Secret values; reset whenever it changes row.
    pub reveal_secret: bool,
    pub dock_open: bool,
    /// Which pane each dock tab sits in and which tab each shows.
    pub dock: DockLayout,
    /// The dock's YAML tab.
    pub yaml: YamlTab,
    /// Pod logs open in the dock, one tab each, in opening order.
    pub logs: Vec<LogTab>,
    /// Objects open in YAML editor tabs, in opening order.
    pub yaml_edits: Vec<YamlEditTab>,
    /// Shells open in the dock, one tab each, in opening order.
    pub shells: Vec<ShellTab>,
    /// The view of each context other than the active one that was shown
    /// this session.
    saved_views: HashMap<SharedString, SavedView>,
    /// Active port forwards, in starting order; they survive context switches.
    pub port_forwards: Vec<PortForward>,
    /// Id of the last editor, log or shell tab opened.
    pub next_tab_id: u64,
    /// Width of each dock pane's tab bar at the last frame; object tab
    /// labels shorten to share it.
    pub dock_bar_width: [Rc<Cell<Pixels>>; 2],
    /// Divider states, kept so their sizes can be saved.
    pub sidebar_split: Entity<ResizableState>,
    pub dock_split: Entity<ResizableState>,
    /// The divider between the main area and the details drawer.
    pub drawer_split: Entity<ResizableState>,
    /// The divider between the dock's two panes.
    pub dock_panes: Entity<ResizableState>,
    /// The root element's focus, so app shortcuts work before anything
    /// else is focused.
    focus: FocusHandle,
    /// Tracks Shift taps for Search Everywhere.
    pub double_shift: DoubleShift,
    kubeconfig_task: Task<()>,
    conn_task: Task<()>,
    discovery_task: Task<()>,
    /// Starts a discovered resource's view once its columns are known.
    view_task: Task<()>,
    heartbeat: Task<()>,
    /// Watch count and memory shown in the status bar.
    pub status: StatusStats,
    /// Refreshes `status` every [`STATUS_REFRESH`].
    _status_task: Task<()>,
    /// The window's split view this shell is a pane of; dangling when the
    /// shell is the window's root (tests).
    pub(crate) workspace: WeakEntity<Workspace>,
    /// Whether the window shows another pane beside this one.
    pub in_split: bool,
}

/// Process numbers for the status bar, sampled on a timer.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusStats {
    pub watches: usize,
    pub resident_bytes: Option<u64>,
}

impl StatusStats {
    fn sample() -> Self {
        Self {
            watches: stats::active_watches(),
            resident_bytes: stats::resident_bytes(),
        }
    }
}

/// How often the status bar's watch count and memory are re-read.
const STATUS_REFRESH: Duration = Duration::from_secs(2);

/// Re-sample [`StatusStats`], re-rendering only when they changed.
fn status_refresh(cx: &Context<AppShell>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(STATUS_REFRESH).await;
            let next = StatusStats::sample();
            let alive = this.update(cx, |this, cx| {
                if this.status != next {
                    this.status = next;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        }
    })
}

/// What to do with the kubeconfig file that defines a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KubeconfigUse {
    /// Open it in the system editor.
    Edit,
    /// Copy its content to the clipboard.
    Copy,
}

pub enum ApiResources {
    /// No context is active.
    Idle,
    Loading,
    Loaded(Vec<ApiResourceInfo>),
    Error(String),
}

impl AppShell {
    /// The window's first pane: loads the kubeconfigs and opens the
    /// default context.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut shell = Self::build(window, cx);
        shell.reload_kubeconfig(window, cx);
        shell
    }

    /// A pane opened beside another: it shares the loaded `contexts` (loading
    /// the kubeconfigs again would rebuild every client the other pane uses)
    /// and starts on the contexts list.
    pub fn new_pane(
        contexts: Vec<ContextInfo>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut shell = Self::build(window, cx);
        shell.workspace = workspace;
        let names: Vec<String> = contexts.iter().map(|c| c.name.clone()).collect();
        shell.context_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(names), window, cx);
        });
        shell.contexts = Contexts::Loaded(contexts);
        shell.contexts_list.open = true;
        shell
    }

    /// The loaded contexts, empty while they load or failed to.
    pub fn loaded_contexts(&self) -> &[ContextInfo] {
        match &self.contexts {
            Contexts::Loaded(list) => list,
            _ => &[],
        }
    }

    #[allow(clippy::too_many_lines)]
    fn build(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(filter_placeholder("Pods")));
        let yaml = YamlTab::new(window, cx);
        let namespace_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(ns_items(&BTreeSet::new(), None)),
                Some(IndexPath::default()),
                window,
                cx,
            )
            .searchable(true)
        });
        let ns_sub = cx.subscribe_in(
            &namespace_select,
            window,
            |this, _, ev: &SelectEvent<SearchableVec<String>>, window, cx| {
                let SelectEvent::Confirm(value) = ev;
                this.pick_ns_item(value.as_deref(), window, cx);
            },
        );
        let search_sub = cx.subscribe(&search, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let query = input.read(cx).value().to_string();
                this.view.set_query(&query, cx);
            }
        });
        let (context_select, ctx_sub) = Self::context_selector(window, cx);
        // Dividers save on mouse-up; the rest of the layout is saved here.
        cx.on_app_quit(|this, cx| {
            this.persist_layout(cx);
            async {}
        })
        .detach();
        let layout = AppSettings::get(cx).layout.clone();
        let mut shell = Self {
            contexts: Contexts::Loading,
            active_context: None,
            conn: HashMap::new(),
            logins: Logins::new(),
            pre_login: HashMap::new(),
            _login_watch: Self::watch_logins(cx),
            context_select,
            contexts_list: ContextsList::new(window, cx),
            nav_selected: "Pods".into(),
            nav_title: "Pods".into(),
            nav_collapsed: layout.nav_collapsed.into_iter().map(Into::into).collect(),
            nav_expanded: vec![],
            api_resources: ApiResources::Idle,
            custom_sections: Vec::new(),
            custom_filters: Vec::new(),
            filter_hits: HashMap::new(),
            filter_probes: HashMap::new(),
            sidebar_tab: layout.sidebar_tab,
            namespace: None,
            custom_ns: None,
            custom_ns_defs: Vec::new(),
            custom_ns_values: BTreeMap::new(),
            custom_ns_scanned: BTreeMap::new(),
            custom_ns_items: Vec::new(),
            custom_ns_scan: None,
            namespace_select,
            namespaces: BTreeSet::new(),
            ns_watch: None,
            _subscriptions: vec![ns_sub, ctx_sub, search_sub],
            search,
            selected_row: None,
            view: ResourceView::None,
            view_subs: Vec::new(),
            view_key: None,
            warm: WarmViews::default(),
            dynamic_columns: HashMap::new(),
            overview: None,
            overview_sub: None,
            overview_key: None,
            warm_overviews: WarmViews::default(),
            pending_reveal: None,
            full_object: FullObject::Loading,
            drawer_ident: None,
            full_object_task: Task::ready(()),
            volume_usage: None,
            reveal_secret: false,
            dock_open: layout.dock_open,
            dock: DockLayout::default(),
            saved_views: HashMap::new(),
            yaml,
            logs: Vec::new(),
            yaml_edits: Vec::new(),
            shells: Vec::new(),
            port_forwards: Vec::new(),
            next_tab_id: 0,
            dock_bar_width: [Rc::new(Cell::new(px(0.))), Rc::new(Cell::new(px(0.)))],
            sidebar_split: cx.new(|_| ResizableState::default()),
            dock_split: cx.new(|_| ResizableState::default()),
            drawer_split: cx.new(|_| ResizableState::default()),
            dock_panes: cx.new(|_| ResizableState::default()),
            focus: cx.focus_handle(),
            double_shift: DoubleShift::default(),
            kubeconfig_task: Task::ready(()),
            conn_task: Task::ready(()),
            discovery_task: Task::ready(()),
            view_task: Task::ready(()),
            heartbeat: Task::ready(()),
            status: StatusStats::sample(),
            _status_task: status_refresh(cx),
            workspace: WeakEntity::new_invalid(),
            in_split: false,
        };
        shell.focus.focus(window, cx);
        shell.compile_sections(window, cx);
        shell.compile_filters(window, cx);
        shell.load_custom_namespaces(window, cx);
        shell.restart_watch(window, cx);
        shell
    }

    /// The sidebar's context picker, and the subscription that opens the
    /// context picked in it.
    fn context_selector(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<SelectState<SearchableVec<String>>>, Subscription) {
        let select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::<String>::new()), None, window, cx)
                .searchable(true)
        });
        let sub = cx.subscribe_in(
            &select,
            window,
            |this, _, ev: &SelectEvent<SearchableVec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(name)) = ev {
                    this.pick_context(name.clone().into(), window, cx);
                }
            },
        );
        (select, sub)
    }

    /// (Re)read the kubeconfig, loaded sources and the context tabs of
    /// settings. Keeps the active context if
    /// it still exists, otherwise opens the default kubeconfig's current (or
    /// first) context; with no default kubeconfig nothing is opened.
    pub fn reload_kubeconfig(&mut self, window: &Window, cx: &Context<Self>) {
        let tabs = AppSettings::get(cx).context_tabs.clone();
        let load = Backend::global(cx).request(async move |pool| pool.set_tabs(tabs).await);
        self.kubeconfig_task = cx.spawn_in(window, async move |this, cx| {
            let res = load.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.on_kubeconfig_loaded(res, window, cx);
                cx.notify();
            });
        });
    }

    pub fn on_kubeconfig_loaded(
        &mut self,
        res: Result<KubeconfigSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Loading rebuilt the clients the other pane uses too.
        if let Ok(summary) = &res {
            let summary = summary.clone();
            self.for_other_panes(window, cx, move |this, window, cx| {
                this.load_contexts(Ok(summary.clone()), false, window, cx);
            });
        }
        self.load_contexts(res, true, window, cx);
    }

    /// Show the contexts of a kubeconfig load. `origin`: this pane asked
    /// for the load, so it reports its warnings and opens the default
    /// context when its own is gone; another pane shows the contexts list
    /// instead.
    fn load_contexts(
        &mut self,
        res: Result<KubeconfigSummary>,
        origin: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let summary = match res {
            Ok(s) => s,
            Err(e) => {
                self.contexts = Contexts::Error(format!("{e:#}"));
                return;
            }
        };
        if origin && !summary.warnings.is_empty() {
            window.push_notification(
                Notification::warning(summary.warnings.join("\n"))
                    .title("Some kubeconfigs were skipped"),
                cx,
            );
        }
        let names: Vec<String> = summary.contexts.iter().map(|c| c.name.clone()).collect();
        // Tabs of contexts that are gone could not reconnect or apply.
        let exists = |c: &str| names.iter().any(|n| n == c);
        self.close_yaml_edits(exists, cx);
        self.close_logs(exists, cx);
        self.close_shells(exists, cx);
        self.saved_views.retain(|c, _| exists(c));
        self.port_forwards.retain(|p| exists(&p.spec.context));
        let keep = self
            .active_context
            .clone()
            .filter(|a| names.iter().any(|n| n == a.as_ref()));
        // A reload (e.g. a kubeconfig loaded from the contexts list) leaves
        // the list open; the first load closes it on the current context.
        let list_open = self.contexts_list.open && keep.is_some();
        let target = keep.or_else(|| summary.current.filter(|_| origin).map(Into::into));
        // Clients were rebuilt, so every old status and watch is stale.
        self.conn.clear();
        self.forget_views(|_| false);
        self.context_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(names), window, cx);
        });
        self.contexts = Contexts::Loaded(summary.contexts);
        if let Some(name) = target {
            self.switch_context(name, window, cx);
        } else {
            self.clear_active_context(window, cx);
            self.contexts_list.open |= !origin;
        }
        self.contexts_list.open |= list_open;
    }

    /// Show no cluster: close every context's tabs, stop probing and
    /// watching and empty the main area.
    fn clear_active_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_yaml_edits(|_| false, cx);
        self.close_logs(|_| false, cx);
        self.close_shells(|_| false, cx);
        self.saved_views.clear();
        self.forget_views(|_| false);
        self.deactivate(window, cx);
    }

    /// Leave the active context without closing other contexts' tabs: stop
    /// probing and watching and empty the main area.
    fn deactivate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dock = DockLayout::default();
        self.active_context = None;
        self.api_resources = ApiResources::Idle;
        self.conn_task = Task::ready(());
        self.discovery_task = Task::ready(());
        self.heartbeat = Task::ready(());
        self.namespace = None;
        self.custom_ns = None;
        self.ns_watch = None;
        self.namespaces.clear();
        self.custom_ns_scan = None;
        self.custom_ns_values.clear();
        self.custom_ns_scanned.clear();
        self.refresh_ns_items(window, cx);
        self.context_select.update(cx, |s, cx| {
            s.set_selected_index(None, window, cx);
        });
        self.restart_watch(window, cx);
    }

    /// Ask for kubeconfig files (or one folder of them) and load them.
    pub fn pick_kubeconfig(&mut self, folder: bool, window: &Window, cx: &Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: !folder,
            prompt: Some("Load".into()),
        });
        self.kubeconfig_task = cx.spawn_in(window, async move |this, cx| {
            let picked = match paths.await {
                Ok(Ok(Some(p))) => p,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(e)) => {
                    let _ = this.update_in(cx, |_, window, cx| {
                        notify_error(format!("Cannot open file picker: {e:#}"), window, cx);
                    });
                    return;
                }
            };
            let sources = picked
                .into_iter()
                .map(|p| {
                    if folder {
                        Source::Folder(p)
                    } else {
                        Source::File(p)
                    }
                })
                .collect();
            let _ = this.update_in(cx, |this, window, cx| this.add_sources(sources, window, cx));
        });
    }

    /// Open the dialog listing loaded kubeconfigs, with a remove action each.
    pub fn manage_kubeconfigs(window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let manager = cx.new(|cx| KubeconfigManager::new(shell, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog
                .title("Loaded kubeconfigs")
                .w(dpx(640., window, cx))
                .child(manager.clone())
        });
    }

    /// Open a dialog to paste kubeconfig YAML.
    pub fn paste_kubeconfig(window: &mut Window, cx: &mut Context<Self>) {
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(16)
                .placeholder("apiVersion: v1\nkind: Config\n…")
        });
        let shell = cx.entity().downgrade();
        let first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                text.focus_handle(cx).focus(window, cx);
            }
            let (on_ok_text, on_ok_shell) = (text.clone(), shell.clone());
            dialog
                .title("Paste kubeconfig")
                .w(dpx(640., window, cx))
                .child(Textarea::new(&text).font_family(tokens(cx).font_mono))
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new().child(Button::new("load").primary().label("Load")),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let yaml = on_ok_text.read(cx).value().to_string();
                    if yaml.trim().is_empty() {
                        return false;
                    }
                    let _ = on_ok_shell.update(cx, |this, cx| {
                        this.add_sources(vec![Source::Raw(yaml)], window, cx);
                    });
                    true
                })
        });
    }

    /// Load the kubeconfigs registered in Freelens (pasted ones are copied
    /// into orlens, the rest loaded by path). Unreadable ones are skipped.
    pub fn import_freelens(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = freelens::default_dir() else {
            let msg = "Cannot find Freelens data: the home folder is unknown".to_owned();
            notify_error(msg, window, cx);
            return;
        };
        let load = Backend::global(cx).request(async move |pool| {
            let found = tokio::task::spawn_blocking(move || freelens::sources(&dir))
                .await
                .context("Freelens reader panicked")??;
            let mut summary = pool.import_sources(found.sources).await?;
            summary.warnings.extend(found.warnings);
            Ok(summary)
        });
        self.load_sources(load, window, cx);
    }

    /// Load `sources` on top of the kubeconfig. Errors leave the contexts as they were.
    fn add_sources(&mut self, sources: Vec<Source>, window: &Window, cx: &Context<Self>) {
        let load = Backend::global(cx).request(async move |pool| pool.add_sources(sources).await);
        self.load_sources(load, window, cx);
    }

    /// Apply the result of loading more kubeconfigs and tell how many
    /// contexts it added.
    fn load_sources(
        &mut self,
        load: impl Future<Output = Result<KubeconfigSummary>> + 'static,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let before = match &self.contexts {
            Contexts::Loaded(list) => list.len(),
            _ => 0,
        };
        self.kubeconfig_task = cx.spawn_in(window, async move |this, cx| {
            let res = load.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(summary) => {
                        let added = summary.contexts.len().saturating_sub(before);
                        let msg = match added {
                            0 => "No new contexts (names already loaded)".to_owned(),
                            1 => "Loaded 1 context".to_owned(),
                            n => format!("Loaded {n} contexts"),
                        };
                        window.push_notification(Notification::success(msg), cx);
                        this.on_kubeconfig_loaded(Ok(summary), window, cx);
                    }
                    Err(e) => notify_error(format!("{e:#}"), window, cx),
                }
                cx.notify();
            });
        });
    }

    /// The user picked context `name` in the selector.
    pub fn pick_context(
        &mut self,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_context.as_ref() == Some(&name) {
            return;
        }
        self.switch_context(name, window, cx);
    }

    /// Show the list of all contexts in the main pane; the details drawer
    /// belongs to a resource of the active context, so it closes.
    pub fn open_clusters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.contexts_list.open = true;
        self.clear_selection(window, cx);
        cx.notify();
    }

    /// Open context `name` from the hotbar or the contexts list: switch to
    /// it, or just leave the list if it is already active.
    pub fn open_context(
        &mut self,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_context.as_ref() == Some(&name) {
            self.contexts_list.open = false;
            cx.notify();
        } else {
            self.pick_context(name, window, cx);
        }
    }

    /// Make `name` the active context: put the previous context's view
    /// away and restore `name`'s (its dock tabs, namespace and nav item),
    /// probe the API server, then run discovery once it answers.
    pub fn switch_context(
        &mut self,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.contexts_list.open = false;
        let prev = self.active_context.replace(name.clone());
        self.compile_sections(window, cx);
        if prev.as_ref() != Some(&name) {
            if let Some(prev) = prev {
                // A login nobody waits for any more would only time out.
                if self.logins.contains_key(prev.as_ref()) {
                    self.cancel_login_unless_shown(prev.clone(), window, cx);
                }
                let saved = self.save_view();
                self.saved_views.insert(prev, saved);
            }
            let saved = self.saved_views.remove(&name);
            self.restore_view(saved, window, cx);
        }
        self.conn.insert(name.clone(), ConnState::Connecting);
        self.api_resources = ApiResources::Loading;
        // After discovery is reset: probes wait for this cluster's kinds.
        self.compile_filters(window, cx);
        self.ns_watch = None;
        self.namespaces.clear();
        self.custom_ns_scan = None;
        self.custom_ns_values.clear();
        self.custom_ns_scanned.clear();
        self.load_custom_namespaces(window, cx);
        self.refresh_ns_items(window, cx);
        // Starts nothing until the probe succeeds, except in demo mode.
        self.restart_watch(window, cx);
        if demo::demo_pods().is_some() {
            self.start_ns_watch(&name, window, cx);
        }
        self.sync_ns_selection(window, cx);
        self.context_select.update(cx, |s, cx| {
            if s.selected_value().map(String::as_str) != Some(name.as_ref()) {
                s.set_selected_value(&name.to_string(), window, cx);
            }
        });

        // Probe first, discover after: discovery needs a working client, and
        // the probe's errors explain auth failures.
        self.discovery_task = Task::ready(());
        self.heartbeat = heartbeat(name.clone(), window, cx);
        // A context of a command tab may want its kubeconfig fetched again
        // (e.g. to renew credentials) before connecting.
        let refetch = self.wants_refetch(&name, cx).then(|| {
            let ctx = name.to_string();
            Backend::global(cx).request(async move |pool| pool.refetch_for(ctx).await)
        });
        let mut probe_now = refetch.is_none().then(|| probe(&name, true, cx));
        self.conn_task = cx.spawn_in(window, async move |this, cx| {
            let res = match (refetch, probe_now.take()) {
                (Some(fetch), _) => match fetch.await {
                    Err(e) => Err(e.context("fetching the kubeconfig again")),
                    Ok(summary) => {
                        let Ok(probe) = this.update_in(cx, |this, window, cx| {
                            if let Some(s) = summary {
                                this.update_contexts(s, window, cx);
                            }
                            probe(&name, true, cx)
                        }) else {
                            return;
                        };
                        probe.await
                    }
                },
                (None, Some(probe)) => probe.await,
                (None, None) => return,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let ok = res.is_ok();
                // Its tab's fetch command wants a password: ask, then connect again.
                if let Some(req) = res.as_ref().err().and_then(secret_request) {
                    let n = name.clone();
                    let retry: Retry = Rc::new(move |this, window, cx| {
                        if this.active_context.as_ref() == Some(&n) {
                            this.switch_context(n.clone(), window, cx);
                        }
                    });
                    Self::ask_tab_secret(req, retry, window, cx);
                }
                this.set_conn(&name, res);
                if this.active_context.as_ref() == Some(&name) {
                    if ok {
                        this.restart_watch(window, cx);
                        this.start_ns_watch(&name, window, cx);
                        this.scan_custom_namespaces(window, cx);
                        this.start_discovery(name.clone(), window, cx);
                    } else {
                        this.api_resources = ApiResources::Error("cluster not reachable".into());
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Context `name`, if loaded.
    pub fn context_info(&self, name: &str) -> Option<&ContextInfo> {
        match &self.contexts {
            Contexts::Loaded(list) => list.iter().find(|c| c.name == name),
            _ => None,
        }
    }

    /// The context tab of settings that context `name` came from.
    pub fn context_tab(&self, name: &str, cx: &App) -> Option<crate::settings::ContextTab> {
        let tab = self.context_info(name)?.tab.as_ref()?.tab.clone();
        AppSettings::get(cx)
            .context_tabs
            .iter()
            .find(|t| t.name == tab)
            .cloned()
    }

    /// The node shell the active context's tab starts by default, if it
    /// sets one.
    pub fn active_tab_node_shell(&self, cx: &App) -> Option<String> {
        self.context_tab(self.active_context.as_deref()?, cx)?
            .node_shell
    }

    /// Whether connecting to `name` first fetches its kubeconfig again:
    /// it came from a command tab's item and the tab asks for that.
    fn wants_refetch(&self, name: &str, cx: &App) -> bool {
        demo::demo_pods().is_none()
            && self
                .context_info(name)
                .and_then(|c| c.tab.as_ref())
                .is_some_and(|o| o.item.is_some())
            && self
                .context_tab(name, cx)
                .is_some_and(|t| t.fetch_on_connect)
    }

    /// Show a reloaded context list without switching contexts (a fetch
    /// before connecting reloaded it).
    fn update_contexts(
        &mut self,
        summary: KubeconfigSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let other = summary.clone();
        self.for_other_panes(window, cx, move |this, window, cx| {
            this.set_contexts(other.clone(), window, cx);
        });
        self.set_contexts(summary, window, cx);
    }

    /// Show `summary`'s contexts, keeping the active one.
    fn set_contexts(
        &mut self,
        summary: KubeconfigSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names: Vec<String> = summary.contexts.iter().map(|c| c.name.clone()).collect();
        self.context_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(names), window, cx);
            if let Some(active) = &self.active_context {
                s.set_selected_value(&active.to_string(), window, cx);
            }
        });
        self.contexts = Contexts::Loaded(summary.contexts);
    }

    /// The active context's view, to restore when it is shown again.
    fn save_view(&mut self) -> SavedView {
        SavedView {
            dock: std::mem::take(&mut self.dock),
            dock_open: self.dock_open,
            namespace: self.namespace.take(),
            custom_ns: self.custom_ns.take(),
            nav_selected: self.nav_selected.clone(),
            nav_title: self.nav_title.clone(),
            nav_expanded: std::mem::take(&mut self.nav_expanded),
        }
    }

    /// Show the just-activated context's `saved` view; a context not shown
    /// before starts on all namespaces, the current nav item and the dock
    /// open or closed as it is.
    fn restore_view(
        &mut self,
        saved: Option<SavedView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(saved) = saved {
            self.dock = saved.dock;
            self.dock_open = saved.dock_open;
            self.namespace = saved.namespace;
            self.custom_ns = saved.custom_ns;
            self.nav_expanded = saved.nav_expanded;
            if self.nav_selected != saved.nav_selected {
                self.nav_selected = saved.nav_selected;
                self.nav_title = saved.nav_title;
                let placeholder = filter_placeholder(&self.nav_title);
                self.search
                    .update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
            }
        }
        let all = self.dock_tabs(cx);
        self.dock.retain(&all);
        // Keys must not go to a terminal that is now hidden.
        match self.dock.current() {
            DockTab::Shell(id) if self.dock_open => self.focus_shell(id, window, cx),
            _ => self.focus.focus(window, cx),
        }
    }

    /// Drop the cached client and reconnect to the active context.
    pub fn retry(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(name) = self.active_context.clone() else {
            return;
        };
        let ctx = name.to_string();
        let invalidate = Backend::global(cx).request(async move |pool| {
            pool.invalidate(Some(&ctx)).await;
            Ok(())
        });
        self.conn.insert(name.clone(), ConnState::Connecting);
        self.conn_task = cx.spawn_in(window, async move |this, cx| {
            let _ = invalidate.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.active_context.as_ref() == Some(&name) {
                    // Its client is gone for the other pane too.
                    let n = name.clone();
                    this.for_other_panes(window, cx, move |this, window, cx| {
                        if this.active_context.as_ref() == Some(&n) {
                            this.forget_views(|c| c != n.as_ref());
                            this.switch_context(n.clone(), window, cx);
                        }
                    });
                    this.forget_views(|c| c != name.as_ref());
                    this.switch_context(name, window, cx);
                }
            });
        });
        cx.notify();
    }

    /// Trust the active context's auth program with `scope` and connect.
    pub fn trust_and_connect(&mut self, scope: TrustScope, window: &Window, cx: &Context<Self>) {
        let Some(name) = self.active_context.clone() else {
            return;
        };
        let Some(ConnState::NeedsTrust(req)) = self.conn.get(&name).cloned() else {
            return;
        };
        let trust = Backend::global(cx).request(async move |pool| pool.trust(&req, scope).await);
        self.conn_task = cx.spawn_in(window, async move |this, cx| {
            let res = trust.await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(()) => this.retry(window, cx),
                Err(e) => window.push_notification(
                    Notification::error(format!("{e:#}")).title("Cannot trust auth program"),
                    cx,
                ),
            });
        });
    }

    /// Stop connecting to, or disconnect from, context `name`: kill its
    /// login, drop its client, close its tabs and port forwards and forget
    /// its status. The active context is left for the contexts list.
    pub fn disconnect(&mut self, name: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let ctx = name.to_string();
        let disconnect = Backend::global(cx).request(async move |pool| {
            pool.disconnect(&ctx).await;
            Ok(())
        });
        cx.background_executor()
            .spawn(async move {
                let _ = disconnect.await;
            })
            .detach();
        let other = name.clone();
        self.for_other_panes(window, cx, move |this, window, cx| {
            this.forget_context(&other, window, cx);
        });
        self.forget_context(name, window, cx);
    }

    /// Context `name` was disconnected: close its tabs and port forwards
    /// and forget its status; the active context is left for the contexts
    /// list.
    fn forget_context(&mut self, name: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let keep = |c: &str| c != name.as_ref();
        self.close_yaml_edits(keep, cx);
        self.close_logs(keep, cx);
        self.close_shells(keep, cx);
        self.port_forwards.retain(|p| keep(&p.spec.context));
        self.saved_views.remove(name);
        self.forget_views(keep);
        if self.active_context.as_ref() == Some(name) {
            self.deactivate(window, cx);
            self.contexts_list.open = true;
        }
        self.conn.remove(name);
        self.pre_login.remove(name);
        cx.notify();
    }

    /// Ask whether to delete context `name` from the kubeconfig that
    /// defines it, saying which file changes or goes; then delete it.
    pub fn confirm_delete_context(name: SharedString, window: &Window, cx: &Context<Self>) {
        let ctx = name.to_string();
        let origin = Backend::global(cx).request(async move |pool| pool.context_origin(ctx).await);
        cx.spawn_in(window, async move |this, cx| {
            let res = origin.await;
            let _ = this.update_in(cx, |_, window, cx| {
                let origin = match res {
                    Ok(o) => o,
                    Err(e) => {
                        window.push_notification(
                            Notification::error(format!("{e:#}")).title("Cannot delete context"),
                            cx,
                        );
                        return;
                    }
                };
                let description = if origin.deletes_file {
                    format!(
                        "{} holds no other context and will be deleted. This cannot be undone.",
                        origin.location
                    )
                } else {
                    format!(
                        "It is removed from {}; the other contexts there stay. \
                         This cannot be undone.",
                        origin.location
                    )
                };
                let title = format!("Delete context {name}?");
                let weak = cx.entity().downgrade();
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let (weak, name) = (weak.clone(), name.clone());
                    alert
                        .title(title.clone())
                        .description(description.clone())
                        .ok_text("Delete")
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true)
                        .on_ok(move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.delete_context(name.clone(), window, cx);
                            });
                            true
                        })
                });
            });
        })
        .detach();
    }

    /// Open the kubeconfig file that defines context `name` in the system
    /// editor, or copy its content to the clipboard.
    pub fn with_kubeconfig(name: &str, what: KubeconfigUse, window: &Window, cx: &Context<Self>) {
        let ctx = name.to_owned();
        let file = Backend::global(cx).request(async move |pool| pool.context_file(ctx).await);
        cx.spawn_in(window, async move |_, cx| {
            let res = file.await;
            let _ = cx.update(|window, cx| {
                let file = match res {
                    Ok(f) => f,
                    Err(e) => {
                        window.push_notification(
                            Notification::error(format!("{e:#}")).title("No kubeconfig found"),
                            cx,
                        );
                        return;
                    }
                };
                match (what, &file.path) {
                    (KubeconfigUse::Edit, Some(path)) => cx.open_with_system(path),
                    (KubeconfigUse::Edit, None) => window.push_notification(
                        Notification::warning(
                            "The context comes from a kubeconfig pasted for this session \
                             only, which has no file to edit.",
                        )
                        .title("No kubeconfig file"),
                        cx,
                    ),
                    (KubeconfigUse::Copy, _) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(file.text));
                        window.push_notification(
                            Notification::info(format!("Copied {}", file.location)),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Disconnect from context `name`, delete it from its kubeconfig and reload.
    fn delete_context(&mut self, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.disconnect(&name, window, cx);
        if let Err(e) = AppSettings::set_pinned(cx, &name, false) {
            window.push_notification(
                Notification::error(format!("{e:#}")).title("Pinned contexts not saved"),
                cx,
            );
        }
        AppSettings::update(cx, |s| {
            s.context_avatars.remove(name.as_ref());
            s.remove_from_hotbars(name.as_ref());
        });
        let ctx = name.to_string();
        let delete = Backend::global(cx).request(async move |pool| pool.delete_context(ctx).await);
        self.kubeconfig_task = cx.spawn_in(window, async move |this, cx| {
            let res = delete.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(summary) => {
                        window.push_notification(
                            Notification::success(format!("Deleted context {name}")),
                            cx,
                        );
                        this.on_kubeconfig_loaded(Ok(summary), window, cx);
                    }
                    Err(e) => window.push_notification(
                        Notification::error(format!("{e:#}")).title("Cannot delete context"),
                        cx,
                    ),
                }
                cx.notify();
            });
        });
    }

    fn set_conn(&mut self, name: &SharedString, res: Result<String>) {
        let state = match res {
            Ok(version) => ConnState::Connected(version),
            Err(e) => trust::trust_request(&e)
                .map_or_else(|| ConnState::Error(format!("{e:#}")), ConnState::NeedsTrust),
        };
        // Shown once the login ends.
        if self.logins.contains_key(name.as_ref()) {
            self.pre_login.insert(name.clone(), state);
            return;
        }
        self.conn.insert(name.clone(), state);
    }

    fn start_discovery(&mut self, name: SharedString, window: &Window, cx: &Context<Self>) {
        self.api_resources = ApiResources::Loading;
        let ctx = name.to_string();
        let discover = Backend::global(cx)
            .request(async move |pool| discovery::discover(pool.client(Some(&ctx)).await?).await);
        self.discovery_task = cx.spawn_in(window, async move |this, cx| {
            let res = discover.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.active_context.as_ref() != Some(&name) {
                    return;
                }
                this.api_resources = match res {
                    Ok(list) => ApiResources::Loaded(list),
                    Err(e) => ApiResources::Error(format!("{e:#}")),
                };
                this.probe_filters(None, cx);
                this.custom_namespaces_discovered(window, cx);
                // A discovered resource's view waits for discovery to know
                // what it shows.
                if this.base_nav().starts_with(API_NAV_PREFIX) {
                    this.restart_watch(window, cx);
                }
                cx.notify();
            });
        });
    }

    /// The nav id of the kind the selected item lists: the selected id,
    /// or for a custom filter's item the kind's own nav id.
    pub fn base_nav(&self) -> &str {
        filters::split_nav(&self.nav_selected).map_or(&self.nav_selected, |(_, base)| base)
    }

    /// The custom filter the selected item looks through, if it is a
    /// filter's item and the filter still exists.
    pub fn active_filter(&self) -> Option<Arc<ObjectFilter>> {
        let (name, _) = filters::split_nav(&self.nav_selected)?;
        self.custom_filters
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.filter.clone())
    }

    /// The discovered resource behind the selected nav item, if it is one
    /// and the active cluster serves it.
    pub fn selected_api_resource(&self) -> Option<&ApiResourceInfo> {
        let ApiResources::Loaded(list) = &self.api_resources else {
            return None;
        };
        let base = self.base_nav();
        base.starts_with(API_NAV_PREFIX)
            .then(|| list.iter().find(|r| r.nav_id() == base))
            .flatten()
    }

    /// The resource the selected page lists (a built-in view or a
    /// discovered one), if the active cluster serves it.
    pub fn current_kind_info(&self) -> Option<&ApiResourceInfo> {
        let base = self.base_nav();
        if base.starts_with(API_NAV_PREFIX) {
            return self.selected_api_resource();
        }
        let ApiResources::Loaded(list) = &self.api_resources else {
            return None;
        };
        list.iter()
            .find(|r| crate::ui::resource_table::builtin_nav(&r.group, &r.plural) == Some(base))
    }

    /// Whether the selected view is namespaced (unknown views count as
    /// namespaced).
    pub fn view_namespaced(&self) -> bool {
        let base = self.base_nav();
        if base.starts_with(API_NAV_PREFIX) {
            self.selected_api_resource().is_none_or(|r| r.namespaced)
        } else if base == port_forwards::NAV_ID {
            false
        } else {
            nav_namespaced(base)
        }
    }

    /// Show what selector entry `item` stands for: all namespaces, one
    /// namespace or a custom namespace's value.
    pub fn pick_ns_item(
        &mut self,
        item: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let custom = item
            .and_then(|v| self.custom_ns_items.iter().find(|p| p.item() == v))
            .cloned();
        let ns = item
            .filter(|v| *v != main_area::ALL_NAMESPACES && custom.is_none())
            .map(str::to_owned);
        if custom != self.custom_ns {
            // A custom namespace narrows cluster-scoped views too.
            self.namespace = ns;
            self.custom_ns = custom;
            self.restart_watch(window, cx);
        } else if ns != self.namespace {
            self.namespace = ns;
            // Cluster-scoped views don't depend on the namespace.
            if self.view_namespaced() {
                self.restart_watch(window, cx);
            }
        }
    }

    /// The active custom filter, narrowed to the picked custom namespace.
    pub fn effective_filter(&self) -> Option<Arc<ObjectFilter>> {
        let filter = self.active_filter();
        let Some(pick) = &self.custom_ns else {
            return filter;
        };
        let sel = pick.selector();
        Some(Arc::new(filter.map_or_else(
            || ObjectFilter::labels_only(&sel),
            |f| f.with_extra_labels(&sel),
        )))
    }

    /// The namespaces the active custom filter pins the view to, if any.
    pub fn pinned_namespaces(&self) -> Option<Vec<String>> {
        self.active_filter()
            .map(|f| f.namespaces.clone())
            .filter(|ns| !ns.is_empty() && self.view_namespaced())
    }

    /// Keep `logins` up to date.
    fn watch_logins(cx: &Context<Self>) -> (Task<()>, StreamGuard) {
        let (rx, guard) = Backend::global(cx).stream(|pool| pool.login_states());
        let task = bridge::spawn_batched(cx, rx, |this: &mut Self, batch, _| {
            if let Some(logins) = batch.into_iter().last() {
                this.on_logins(logins);
            }
        });
        (task, guard)
    }

    /// Stop `name`'s interactive login; its connect then fails until Retry.
    pub fn cancel_login(name: &SharedString, cx: &App) {
        let ctx = name.to_string();
        let cancel = Backend::global(cx).request(async move |pool| {
            pool.cancel_login(&ctx);
            Ok(())
        });
        cx.background_executor()
            .spawn(async move {
                let _ = cancel.await;
            })
            .detach();
    }

    /// Show contexts in `logins` as waiting for login; restore the others'
    /// state from before their login.
    fn on_logins(&mut self, logins: Logins) {
        for (ctx, url) in &logins {
            let name = SharedString::from(ctx.clone());
            let prev = self
                .conn
                .insert(name.clone(), ConnState::WaitingForLogin(url.clone()));
            if let Some(prev) = prev.filter(|p| !matches!(p, ConnState::WaitingForLogin(_))) {
                self.pre_login.insert(name, prev);
            }
        }
        let ended: Vec<SharedString> = self
            .conn
            .iter()
            .filter(|(n, s)| {
                matches!(s, ConnState::WaitingForLogin(_)) && !logins.contains_key(n.as_ref())
            })
            .map(|(n, _)| n.clone())
            .collect();
        for name in ended {
            let state = self
                .pre_login
                .remove(&name)
                .unwrap_or(ConnState::Connecting);
            self.conn.insert(name, state);
        }
        self.pre_login
            .retain(|n, _| logins.contains_key(n.as_ref()));
        self.logins = logins;
    }

    /// Connection state of the active context.
    pub fn active_conn(&self) -> Option<&ConnState> {
        self.active_context.as_ref().and_then(|n| self.conn.get(n))
    }

    pub fn select_nav(
        &mut self,
        id: SharedString,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.nav_selected != id;
        self.contexts_list.open = false;
        self.nav_selected = id;
        self.nav_title = title;
        if changed {
            let placeholder = filter_placeholder(&self.nav_title);
            self.search
                .update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
            self.restart_watch(window, cx);
        }
        cx.notify();
    }

    /// Start keeping `namespaces` in sync with context `name`. In demo mode
    /// the synthetic namespaces are used instead.
    fn start_ns_watch(&mut self, name: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if demo::demo_pods().is_some() {
            self.ns_watch = None;
            self.namespaces = demo::demo_namespaces().into_iter().collect();
            self.refresh_ns_items(window, cx);
            return;
        }
        if self.ns_watch.is_some() {
            return;
        }
        let ctx = name.to_string();
        let (rx, guard) =
            Backend::global(cx).stream(move |pool| namespaces::watch_namespaces(pool, ctx));
        let task =
            bridge::spawn_batched_in(cx, window, rx, |this: &mut Self, batch, window, cx| {
                this.apply_ns_events(batch);
                this.refresh_ns_items(window, cx);
            });
        self.ns_watch = Some((task, guard));
    }

    fn apply_ns_events(&mut self, batch: Vec<NsEvent>) {
        for ev in batch {
            match ev {
                NsEvent::Reset(names) => self.namespaces = names.into_iter().collect(),
                NsEvent::Add(n) => {
                    self.namespaces.insert(n);
                }
                NsEvent::Remove(n) => {
                    self.namespaces.remove(&n);
                }
                // E.g. RBAC forbids listing namespaces: offer the context's
                // default namespace, so the view can still be scoped to it.
                NsEvent::Error(_) if self.namespaces.is_empty() => {
                    self.namespaces.extend(self.context_default_namespace());
                }
                NsEvent::Error(_) => {}
            }
        }
    }

    /// The active context's namespace from the kubeconfig, if set.
    fn context_default_namespace(&self) -> Option<String> {
        let Contexts::Loaded(list) = &self.contexts else {
            return None;
        };
        let active = self.active_context.as_deref()?;
        list.iter().find(|c| c.name == active)?.namespace.clone()
    }

    /// Push `namespaces` into the selector, keeping the current selection.
    pub(crate) fn refresh_ns_items(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.custom_ns_items = custom_namespaces::picks(
            &self.custom_ns_defs,
            &self.custom_ns_values,
            self.custom_ns.as_ref(),
        );
        let mut items = ns_items(&self.namespaces, self.namespace.as_deref());
        items.extend(
            self.custom_ns_items
                .iter()
                .map(custom_namespaces::Pick::item),
        );
        self.namespace_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(items), window, cx);
        });
    }

    /// (Re)start the watch for the current nav item, context and namespace.
    /// The previous view is kept in `warm`, and a view kept there is shown
    /// again instead of starting a new watch.
    pub fn restart_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_selection(window, cx);
        let view = std::mem::take(&mut self.view);
        if let Some(key) = self.view_key.take()
            && !matches!(view, ResourceView::None)
        {
            self.warm.put(key, view);
        }
        self.view_subs.clear();
        self.view_task = Task::ready(());
        if let (Some(key), Some(page), Some(sub)) = (
            self.overview_key.take(),
            self.overview.take(),
            self.overview_sub.take(),
        ) {
            self.warm_overviews.put(key, (page, sub));
        }
        let connected = matches!(self.active_conn(), Some(ConnState::Connected(_)));
        // Demo mode needs no cluster.
        let ctx = (connected || demo::demo_pods().is_some())
            .then(|| self.active_context.clone().unwrap_or_default());
        if let Some(ctx) = ctx {
            let through_filter = self.nav_selected.starts_with(FILTER_NAV_PREFIX);
            let custom_filter = self.active_filter();
            let ns = if self.view_namespaced() {
                match &custom_filter {
                    Some(f) => f.watch_namespace(self.namespace.as_deref()),
                    None => self.namespace.clone(),
                }
            } else {
                None
            };
            let filter = if through_filter && custom_filter.is_none() {
                None
            } else {
                self.effective_filter()
            };
            let key = ViewKey {
                context: ctx.to_string(),
                nav: self.nav_selected.to_string(),
                namespace: ns.clone(),
                filter: filter.clone(),
            };
            if let Some(view) = self.warm.take(&key) {
                self.set_view(key, view, window, cx);
            } else if through_filter && custom_filter.is_none() {
                // The filter is gone: listing the kind unfiltered would
                // mislead.
            } else if self.base_nav().starts_with(API_NAV_PREFIX) {
                // Until discovery has loaded (or if the cluster doesn't serve
                // the resource) there is nothing to show.
                if let Some(info) = self.selected_api_resource().cloned() {
                    self.start_dynamic_view(key, info, window, cx);
                }
            } else if OverviewPage::is_page(&self.nav_selected) {
                // Overview pages need a cluster, even in demo mode.
                if self.active_context.is_some() {
                    let nav = self.nav_selected.clone();
                    let page = self
                        .warm_overviews
                        .take(&key)
                        .or_else(|| OverviewPage::start(&nav, &ctx, ns.as_deref(), window, cx));
                    if let Some((page, sub)) = page {
                        self.overview = Some(page);
                        self.overview_sub = Some(sub);
                        self.overview_key = Some(key);
                    }
                }
            } else {
                let base = self.base_nav().to_owned();
                let view =
                    ResourceView::start(&base, &ctx, ns.as_deref(), filter.as_ref(), window, cx);
                self.set_view(key, view, window, cx);
            }
        }
        cx.notify();
    }

    /// Read the extra columns of `info` (CRD printer columns, or the server's
    /// Table columns), unless known from before, then start its table.
    /// Superseded by the next [`Self::restart_watch`], which drops the task.
    fn start_dynamic_view(
        &mut self,
        key: ViewKey,
        info: ApiResourceInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Columns don't depend on the filter: its views share them.
        let cols_key = ViewKey {
            nav: info.nav_id(),
            filter: None,
            ..key.clone()
        };
        if let Some(cols) = self.dynamic_columns.get(&cols_key).cloned() {
            let (ctx, ns) = (&key.context, key.namespace.as_deref());
            let filter = key.filter.clone();
            let view =
                ResourceView::start_dynamic(&info, cols, ctx, ns, filter.as_ref(), window, cx);
            self.set_view(key, view, window, cx);
            return;
        }
        let lookup = {
            let (ctx, info, ns) = (key.context.clone(), info.clone(), key.namespace.clone());
            Backend::global(cx).request(async move |pool| {
                let client = pool.client(Some(&ctx)).await?;
                Ok(discovery::printer_columns(client, &info, ns.as_deref()).await)
            })
        };
        self.view_task = cx.spawn_in(window, async move |this, cx| {
            let cols = lookup.await.unwrap_or_default();
            let _ = this.update_in(cx, |this, window, cx| {
                // Empty columns may be a failed lookup: try again next time.
                if !cols.is_empty() {
                    this.dynamic_columns.insert(cols_key, cols.clone());
                }
                let (ctx, ns) = (&key.context, key.namespace.as_deref());
                let filter = key.filter.clone();
                let view =
                    ResourceView::start_dynamic(&info, cols, ctx, ns, filter.as_ref(), window, cx);
                this.set_view(key, view, window, cx);
                cx.notify();
            });
        });
    }

    /// Drop the views, warm or shown, and the known columns of contexts for
    /// which `keep` is false, e.g. once their clients are replaced.
    fn forget_views(&mut self, keep: impl Fn(&str) -> bool) {
        self.warm.retain_contexts(&keep);
        self.warm_overviews.retain_contexts(&keep);
        self.dynamic_columns.retain(|k, _| keep(&k.context));
        if self.view_key.as_ref().is_some_and(|k| !keep(&k.context)) {
            self.view = ResourceView::None;
            self.view_key = None;
            self.view_subs.clear();
        }
        if self
            .overview_key
            .as_ref()
            .is_some_and(|k| !keep(&k.context))
        {
            self.overview = None;
            self.overview_sub = None;
            self.overview_key = None;
        }
    }

    /// Show `view` of `key`, applying the current filter and following its
    /// cursor.
    fn set_view(
        &mut self,
        key: ViewKey,
        view: ResourceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.view = view;
        self.view_key = Some(key);
        let query = self.search.read(cx).value().to_string();
        self.view.set_query(&query, cx);
        self.view_subs = each_table!(&self.view, t => vec![
            cx.subscribe_in(t, window, |this, _, ev: &TableEvent, window, cx| match ev {
                TableEvent::SelectRow(_)
                | TableEvent::DoubleClickedRow(_)
                | TableEvent::ClearSelection => this.sync_drawer(window, cx),
                _ => {}
            }),
            // Row and selection counts in the top bar; a pending reveal
            // once the rows have arrived.
            cx.observe_in(t, window, |this, _, window, cx| {
                this.follow_recreated(window, cx);
                this.try_pending_reveal(window, cx);
                cx.notify();
            }),
        ], Vec::new());
        self.try_pending_reveal(window, cx);
    }

    /// If the drawer's object was deleted and recreated under the same name,
    /// show the new object instead of the stale manifest of the old one.
    fn follow_recreated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(uid), Some((namespace, name))) = (&self.selected_row, &self.drawer_ident) else {
            return;
        };
        if self.view.ident(uid, cx).is_some() {
            return;
        }
        let Some(new) = self.view.find_uid(namespace, name, cx) else {
            return;
        };
        self.view.select_uid(&new, cx);
        self.open_drawer(new, window, cx);
    }

    /// Select the object an overview page asked for, once the view lists it.
    fn try_pending_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Dropped if the user went to another view meanwhile.
        if self
            .pending_reveal
            .as_ref()
            .is_some_and(|p| p.nav != self.nav_selected)
        {
            self.pending_reveal = None;
        }
        if self.pending_reveal.is_none() || !self.view.synced(cx) {
            return;
        }
        let Some(p) = self.pending_reveal.take() else {
            return;
        };
        let uid = p
            .uid
            .filter(|u| self.view.select_uid(u, cx))
            .or_else(|| self.view.find_uid(&p.namespace, &p.name, cx));
        if let Some(uid) = uid {
            self.reveal_object(&uid, window, cx);
        }
    }

    /// Act on a request of an overview page: open a view, or open the view
    /// listing an object and select it there.
    pub fn on_overview_event(
        &mut self,
        ev: &OverviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (nav, title, reveal) = match ev {
            OverviewEvent::Open(nav) => {
                self.select_nav((*nav).into(), (*nav).into(), window, cx);
                return;
            }
            OverviewEvent::RevealEvent(uid) => (
                SharedString::from("Events"),
                SharedString::from("Events"),
                PendingReveal {
                    nav: "Events".into(),
                    uid: Some(uid.clone()),
                    namespace: String::new(),
                    name: String::new(),
                },
            ),
            OverviewEvent::Reveal(WarningTarget::Node(name)) => (
                "Nodes".into(),
                "Nodes".into(),
                PendingReveal {
                    nav: "Nodes".into(),
                    uid: None,
                    namespace: String::new(),
                    name: name.to_string(),
                },
            ),
            OverviewEvent::Reveal(WarningTarget::Object {
                kind,
                api_version,
                namespace,
                name,
                uid,
            }) => {
                let group = api_version.rsplit_once('/').map_or("", |(g, _)| g);
                let found = match &self.api_resources {
                    ApiResources::Loaded(list) => {
                        list.iter().find(|r| r.group == group && *r.kind == **kind)
                    }
                    _ => None,
                };
                let Some(info) = found else {
                    window.push_notification(
                        Notification::error(format!(
                            "Cannot open {kind} {name}: its resource was not discovered"
                        )),
                        cx,
                    );
                    return;
                };
                let (nav, title): (SharedString, SharedString) =
                    builtin_nav(&info.group, &info.plural).map_or_else(
                        || (info.nav_id().into(), sidebar::api_title(info).into()),
                        |n| (n.into(), n.into()),
                    );
                (
                    nav.clone(),
                    title,
                    PendingReveal {
                        nav,
                        uid: uid.clone(),
                        namespace: namespace.to_string(),
                        name: name.to_string(),
                    },
                )
            }
        };
        // The object must be in the listed namespaces.
        if self
            .namespace
            .as_deref()
            .is_some_and(|ns| !reveal.namespace.is_empty() && ns != reveal.namespace)
            // Whether it has the custom namespace's label is not known.
            || self.custom_ns.is_some()
        {
            self.namespace = None;
            self.custom_ns = None;
            self.namespace_select.update(cx, |s, cx| {
                s.set_selected_value(&main_area::ALL_NAMESPACES.to_owned(), window, cx);
            });
        }
        self.pending_reveal = Some(reveal);
        if self.nav_selected == nav {
            self.restart_watch(window, cx);
        } else {
            self.select_nav(nav, title, window, cx);
        }
    }

    /// Switch to Nodes and select node `name`.
    pub fn reveal_node(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.on_overview_event(
            &OverviewEvent::Reveal(WarningTarget::Node(name.into())),
            window,
            cx,
        );
    }

    /// Point the details drawer at the table's cursor row.
    pub fn sync_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.view.cursor(cx) {
            Some(uid) if self.selected_row.as_ref() != Some(&uid) => {
                self.open_drawer(uid, window, cx);
            }
            Some(_) => {}
            None => self.close_drawer(window, cx),
        }
    }

    /// Copy the selected rows' names to the clipboard.
    pub fn copy_selection(&self, qualified: bool, cx: &Context<Self>) {
        if let Some(text) = self.view.copy_selection(qualified, cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Show `uid` in the drawer, fetching its full object.
    pub fn open_drawer(&mut self, uid: Uid, window: &mut Window, cx: &mut Context<Self>) {
        let fetch = self
            .active_context
            .as_ref()
            .and_then(|ctx| self.view.fetch_extra(&uid, ctx, cx));
        self.drawer_ident = self.view.ident(&uid, cx);
        self.selected_row = Some(uid);
        self.full_object = FullObject::Loading;
        self.reveal_secret = false;
        self.volume_usage = None;
        let pod = matches!(self.view, ResourceView::Pods(_));
        if matches!(self.view, ResourceView::Pvcs(_))
            && let Some((namespace, name)) = self.drawer_ident.clone()
        {
            self.start_volume_usage(VolumeTarget::Claim { namespace, name }, cx);
        }
        self.refresh_yaml(window, cx);
        self.full_object_task = fetch.map_or_else(
            || Task::ready(()),
            |fut| {
                bridge::spawn_request_in(
                    cx,
                    window,
                    fut,
                    move |this: &mut Self, res, window, cx| {
                        if pod
                            && let Ok(extra) = &res
                            && let Some(target) = VolumeTarget::of_pod(&extra.object)
                        {
                            this.start_volume_usage(target, cx);
                        }
                        this.full_object = match res {
                            Ok(extra) => FullObject::Loaded(Box::new(extra)),
                            Err(e) => FullObject::Error(format!("{e:#}")),
                        };
                        this.refresh_yaml(window, cx);
                    },
                )
            },
        );
        cx.notify();
    }

    /// Ask to delete the selected objects, then delete them.
    pub fn confirm_delete(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(req) = self.view.selected_targets(cx) else {
            return;
        };
        let Some(context) = self.active_context.clone() else {
            return;
        };
        if guard::refuse(&context, window, cx) {
            return;
        }
        let title = format!("Delete {}?", req.count_label());
        let description = format!(
            "{} This cannot be undone.",
            actions::describe_targets(&req, &context)
        );
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (req, context) = (req.clone(), context.clone());
            alert
                .title(title.clone())
                .description(description.clone())
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    if guard::refuse(&context, window, cx) {
                        return true;
                    }
                    let fut = req.delete(context.to_string(), cx);
                    let label = req.count_label();
                    let done = format!("Deleted {label}");
                    actions::run_and_report(
                        fut,
                        done,
                        "delete",
                        label,
                        req.targets.len(),
                        window,
                        cx,
                    );
                    true
                })
        });
    }

    /// Clear the table selection and close the drawer.
    pub fn clear_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view.clear_selection(cx);
        self.close_drawer(window, cx);
    }

    /// Close the drawer and drop the fetched full object and its YAML.
    fn close_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_row = None;
        self.drawer_ident = None;
        self.full_object = FullObject::Loading;
        self.full_object_task = Task::ready(());
        self.volume_usage = None;
        self.reveal_secret = false;
        self.refresh_yaml(window, cx);
        cx.notify();
    }

    /// Poll the usage of `target`'s claims for the drawer, and read their
    /// last hour from Prometheus if there is one. Not in demo mode.
    fn start_volume_usage(&mut self, target: VolumeTarget, cx: &Context<Self>) {
        let Some(context) = self.active_context.as_ref().map(ToString::to_string) else {
            return;
        };
        if demo::demo_pods().is_some() {
            return;
        }
        let (namespace, claims, links) = match &target {
            VolumeTarget::Pod {
                namespace, claims, ..
            } => (namespace.clone(), claims.clone(), true),
            VolumeTarget::Claim { namespace, name } => {
                (namespace.clone(), vec![name.clone()], false)
            }
        };
        let mut state = VolumeUsageState::new(claims.clone(), links);
        let backend = Backend::global(cx);
        let ctx = context.clone();
        let (rx, guard) = backend.stream(move |pool| poll_volumes(pool, ctx, target));
        let task = bridge::spawn_batched(cx, rx, |this: &mut Self, batch, _| {
            if let Some(s) = this.volume_usage.as_mut() {
                for ev in batch {
                    s.apply(ev);
                }
            }
        });
        state.poll = Some((task, guard));
        let over = AppSettings::get(cx).prometheus.get(&context).cloned();
        let (rx, guard) = backend.stream(move |pool| {
            futures::stream::once(volume_history(pool, context, over, namespace, claims))
        });
        let task = bridge::spawn_batched(cx, rx, |this: &mut Self, batch, _| {
            let Some(s) = this.volume_usage.as_mut() else {
                return;
            };
            // Without a Prometheus the chart fills from the polls alone.
            for (claim, points) in batch.into_iter().flatten().flatten() {
                s.add_history(&claim, points);
            }
        });
        state.backfill = Some((task, guard));
        self.volume_usage = Some(state);
    }

    /// Switch to Persistent Volume Claims and select claim `name` in
    /// `namespace`.
    pub fn reveal_pvc(
        &mut self,
        namespace: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_overview_event(
            &OverviewEvent::Reveal(WarningTarget::Object {
                kind: "PersistentVolumeClaim".into(),
                api_version: "v1".into(),
                namespace: namespace.into(),
                name: name.into(),
                uid: None,
            }),
            window,
            cx,
        );
    }

    /// Replace the YAML tab's text.
    pub fn set_yaml(&self, yaml: String, window: &mut Window, cx: &mut Context<Self>) {
        self.yaml
            .editor
            .update(cx, |e, cx| e.set_value(yaml, window, cx));
    }
}

fn notify_error(msg: String, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(msg).title("Cannot load kubeconfig"), cx);
}

fn filter_placeholder(title: &str) -> String {
    format!("Filter {title}…")
}

/// Selector items: "All namespaces", the known names in order, and the
/// current selection if it is not among them (e.g. it was just deleted).
fn ns_items(names: &BTreeSet<String>, selected: Option<&str>) -> Vec<String> {
    let mut items = Vec::with_capacity(names.len() + 2);
    items.push(main_area::ALL_NAMESPACES.to_owned());
    items.extend(names.iter().cloned());
    if let Some(sel) = selected.filter(|s| !names.contains(*s)) {
        items.push(sel.to_owned());
    }
    items
}

/// Probe `name`. `interactive` (the user picked the context) allows a new
/// login after a cancelled one; background re-probes never reopen it.
fn probe(
    name: &SharedString,
    interactive: bool,
    cx: &App,
) -> impl Future<Output = Result<String>> + use<> {
    let ctx = name.to_string();
    Backend::global(cx).request(async move |pool| {
        if interactive {
            pool.allow_login(&ctx);
        }
        pool.probe(&ctx).await
    })
}

/// Re-probe `name` periodically; recovers discovery when a failed context comes back.
fn heartbeat(name: SharedString, window: &Window, cx: &Context<AppShell>) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        loop {
            cx.background_executor().timer(HEARTBEAT).await;
            let Ok(fut) = this.update(cx, |this, cx| {
                // The login's own connect reports the result.
                let waiting = this.logins.contains_key(name.as_ref());
                (!waiting).then(|| probe(&name, false, cx))
            }) else {
                break;
            };
            let Some(fut) = fut else {
                continue;
            };
            let res = fut.await;
            let alive = this
                .update_in(cx, |this, window, cx| {
                    let ok = res.is_ok();
                    this.set_conn(&name, res);
                    let active = this.active_context.as_ref() == Some(&name);
                    if active && ok && matches!(this.api_resources, ApiResources::Error(_)) {
                        this.start_discovery(name.clone(), window, cx);
                    }
                    if active && ok && matches!(this.view, ResourceView::None) {
                        this.restart_watch(window, cx);
                    }
                    if active && ok {
                        this.start_ns_watch(&name, window, cx);
                        this.scan_custom_namespaces(window, cx);
                    }
                    cx.notify();
                })
                .is_ok();
            if !alive {
                break;
            }
        }
    })
}

impl AppShell {
    /// Run `f` on the window's other pane, if split, once the current
    /// update is over, so that no pane is borrowed meanwhile.
    fn for_other_panes(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !self.in_split {
            return;
        }
        let (workspace, me) = (self.workspace.clone(), cx.entity_id());
        window.defer(cx, move |window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let others: Vec<Entity<Self>> = workspace
                .read(cx)
                .panes()
                .iter()
                .filter(|p| p.entity_id() != me)
                .cloned()
                .collect();
            for pane in others {
                pane.update(cx, |this, cx| f(this, window, cx));
            }
        });
    }

    /// Cancel `name`'s login unless the other pane shows `name` (and so
    /// still waits for it).
    fn cancel_login_unless_shown(
        &self,
        name: SharedString,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.in_split {
            Self::cancel_login(&name, cx);
            return;
        }
        let workspace = self.workspace.clone();
        window.defer(cx, move |_, cx| {
            let shown = workspace.upgrade().is_some_and(|w| {
                w.read(cx)
                    .panes()
                    .iter()
                    .any(|p| p.read(cx).active_context.as_ref() == Some(&name))
            });
            if !shown {
                Self::cancel_login(&name, cx);
            }
        });
    }

    /// Show `context` (or, for `None`, the contexts list) in a pane beside
    /// this one, splitting the window if it is not split yet.
    pub fn open_split(
        &self,
        context: Option<SharedString>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (workspace, me) = (self.workspace.clone(), cx.entity_id());
        window.defer(cx, move |window, cx| {
            if let Some(w) = workspace.upgrade() {
                w.update(cx, |w, cx| w.split(me, context, window, cx));
            }
        });
    }

    /// Close this pane of a split window; the other one fills the window.
    pub fn close_split(&self, window: &Window, cx: &mut Context<Self>) {
        let (workspace, me) = (self.workspace.clone(), cx.entity_id());
        window.defer(cx, move |window, cx| {
            if let Some(w) = workspace.upgrade() {
                w.update(cx, |w, cx| w.close_pane(me, window, cx));
            }
        });
    }

    /// Give this pane the keyboard: its terminal if the dock shows a shell,
    /// else its root.
    pub fn focus_pane(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.dock.current() {
            DockTab::Shell(id) if self.dock_open => self.focus_shell(id, window, cx),
            _ => self.focus.focus(window, cx),
        }
    }

    /// The active context's dock tabs: YAML, then editor, log and shell
    /// tabs, each in opening order. Other contexts' tabs stay open, hidden.
    pub fn dock_tabs(&self, cx: &App) -> Vec<DockTab> {
        let active = self.active_context.as_deref();
        std::iter::once(DockTab::Yaml)
            .chain(
                self.yaml_edits
                    .iter()
                    .filter(|e| active == Some(e.view.read(cx).context.as_str()))
                    .map(|e| DockTab::YamlEdit(e.id)),
            )
            .chain(
                self.logs
                    .iter()
                    .filter(|l| active.is_some() && l.view.read(cx).context() == active)
                    .map(|l| DockTab::Logs(l.id)),
            )
            .chain(
                self.shells
                    .iter()
                    .filter(|s| active == Some(s.view.read(cx).context()))
                    .map(|s| DockTab::Shell(s.id)),
            )
            .collect()
    }

    /// Open the dock on `tab` (an existing tab), focusing it if a shell.
    pub fn show_dock_tab(&mut self, tab: DockTab, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.show(tab);
        self.dock_open = true;
        if let DockTab::Shell(id) = tab {
            self.focus_shell(id, window, cx);
        }
        cx.notify();
    }

    /// Show a just-opened `tab` in the focused pane.
    pub fn add_dock_tab(&mut self, tab: DockTab, cx: &mut Context<Self>) {
        self.dock.add(tab);
        self.dock_open = true;
        cx.notify();
    }

    /// `tab` is about to be dropped: its pane shows a neighbour instead.
    pub fn forget_dock_tab(&mut self, tab: DockTab, cx: &App) {
        let all = self.dock_tabs(cx);
        self.dock.remove(tab, &all);
    }

    /// Move `tab` to the other dock pane, splitting the dock if needed.
    pub fn move_dock_tab(&mut self, tab: DockTab, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.dock_tabs(cx);
        self.dock.move_to_other(tab, &all);
        self.show_dock_tab(tab, window, cx);
    }

    /// Close `tab`, as its ✕ button does; the YAML tab stays.
    pub fn close_dock_tab(&mut self, tab: DockTab, window: &mut Window, cx: &mut Context<Self>) {
        match tab {
            DockTab::Yaml => {}
            DockTab::YamlEdit(id) => self.close_yaml_edit(id, window, cx),
            DockTab::Logs(id) => self.close_log_tab(id, cx),
            DockTab::Shell(id) => self.close_shell_tab(id, cx),
        }
    }

    /// Give the shell's root focus if nothing has it, so dispatched actions
    /// reach the shell's handlers.
    pub fn focus_if_unfocused(&self, window: &mut Window, cx: &mut App) {
        if window.focused(cx).is_none() {
            self.focus.focus(window, cx);
        }
    }

    /// Focus dock pane `pane`, and its terminal if it shows a shell.
    pub fn focus_dock_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        self.dock.focus(pane);
        if let DockTab::Shell(id) = self.dock.current() {
            self.focus_shell(id, window, cx);
        }
        cx.notify();
    }

    /// Save the layout state the shell owns (divider sizes save themselves
    /// on mouse-up), with the window geometry kept in memory meanwhile.
    pub fn persist_layout(&self, cx: &mut App) {
        let dock_open = self.dock_open;
        let collapsed: Vec<String> = self.nav_collapsed.iter().map(ToString::to_string).collect();
        let sidebar_tab = self.sidebar_tab;
        AppSettings::set(cx, |s| {
            s.layout.dock_open = dock_open;
            s.layout.nav_collapsed = collapsed;
            s.layout.sidebar_tab = sidebar_tab;
        });
        let _ = cx.global::<AppSettings>().save();
    }

    /// Whether the main pane shows the contexts list, which has no
    /// resources nor dock to go with it.
    pub fn contexts_view_shown(&self, cx: &App) -> bool {
        self.contexts_list.open
            && matches!(&self.contexts, Contexts::Loaded(l)
                if !l.is_empty() || !AppSettings::get(cx).context_tabs.is_empty())
    }

    /// The main area, the details drawer to its right, and the dock below.
    fn right_column(&self, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let layout = &AppSettings::get(cx).layout;
        let drawer_width = px(layout.drawer_width.clamp(240., 1000.));
        let dock_height = px(layout.dock_height);
        let drawer = self
            .selected_row
            .as_ref()
            .and_then(|uid| details::render(self, uid, cx));

        // Main island, plus the resizable details drawer to its right when a row is selected.
        let main = main_area::render(self, cx).flex_1().min_w_0().h_full();
        let work_area = match drawer {
            Some(drawer) => h_resizable("main-drawer")
                .with_state(&self.drawer_split)
                .on_resize(|state, _, cx| {
                    if let Some(&w) = state.read(cx).sizes().get(1) {
                        AppSettings::update(cx, |s| s.layout.drawer_width = w.into());
                    }
                })
                .child(
                    resizable_panel()
                        .size_range(px(200.)..Pixels::MAX)
                        .child(div().size_full().min_w_0().pr(t.gap / 2.).child(main)),
                )
                .child(
                    resizable_panel()
                        .size(drawer_width)
                        .size_range(px(240.)..px(1000.))
                        .child(div().size_full().pl(t.gap / 2.).child(drawer.size_full())),
                )
                .into_any_element(),
            None => h_flex()
                .size_full()
                .min_w_0()
                .child(main)
                .into_any_element(),
        };
        let work_area = div().size_full().min_w_0().child(work_area);

        if self.contexts_view_shown(cx) {
            work_area.into_any_element()
        } else if self.dock_open {
            v_resizable("main-dock")
                .with_state(&self.dock_split)
                .on_resize(|state, _, cx| {
                    if let Some(&h) = state.read(cx).sizes().get(1) {
                        AppSettings::update(cx, |s| s.layout.dock_height = h.into());
                    }
                })
                .child(resizable_panel().child(div().size_full().pb(t.gap / 2.).child(work_area)))
                .child(
                    resizable_panel()
                        .size(dock_height)
                        .size_range(px(120.)..px(800.))
                        .child(
                            div()
                                .size_full()
                                .pt(t.gap / 2.)
                                .child(bottom_dock::render(self, cx).size_full()),
                        ),
                )
                .into_any_element()
        } else {
            v_flex()
                .size_full()
                .gap(t.gap)
                .child(div().flex_1().min_h_0().child(work_area))
                .child(bottom_dock::render(self, cx))
                .into_any_element()
        }
    }
}

impl Render for AppShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let right_column = self.right_column(cx);
        let sidebar_width = px(AppSettings::get(cx).layout.sidebar_width);

        let shell = v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .text_color(t.text)
            .font_family(t.font_ui)
            .text_size(rems(1.))
            .p(t.gap)
            .gap(t.gap)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .gap(t.gap)
                    .child(hotbar::render(self, cx).w(px(48.)).h_full().flex_shrink_0())
                    // `min_w_0`: otherwise the split is at least as wide as its
                    // content (e.g. all table columns) and runs off the window.
                    .child(if self.contexts_view_shown(cx) {
                        div().flex_1().min_w_0().h_full().child(right_column)
                    } else {
                        div().flex_1().min_w_0().h_full().child(
                            h_resizable("sidebar-main")
                                .with_state(&self.sidebar_split)
                                .on_resize(|state, _, cx| {
                                    if let Some(&w) = state.read(cx).sizes().first() {
                                        AppSettings::update(cx, |s| {
                                            s.layout.sidebar_width = w.into();
                                        });
                                    }
                                })
                                .child(
                                    resizable_panel()
                                        .size(sidebar_width)
                                        .size_range(px(160.)..px(400.))
                                        .child(
                                            div()
                                                .size_full()
                                                .pr(t.gap / 2.)
                                                .child(sidebar::render(self, cx).size_full()),
                                        ),
                                )
                                .child(
                                    resizable_panel().child(
                                        div()
                                            .size_full()
                                            .min_w_0()
                                            .pl(t.gap / 2.)
                                            .child(right_column),
                                    ),
                                ),
                        )
                    }),
            )
            .child(status_bar::render(self, cx));

        let root = v_flex()
            .size_full()
            // Lets app shortcuts work while nothing inside is focused.
            .track_focus(&self.focus)
            // In a split window, a click anywhere in a pane sends shortcuts
            // to it. Bubbling: a clicked input or terminal focuses first.
            .when(self.in_split, |root| {
                root.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        if !this.focus.contains_focused(window, cx) {
                            this.focus.focus(window, cx);
                        }
                    }),
                )
            });
        commands::bind(root, cx)
            .text_color(t.text)
            .font_family(t.font_ui)
            .text_size(rems(1.))
            .child(shell)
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
    use super::{AppShell, BTreeSet, ConnState, DockTab, main_area, ns_items};
    use gpui::SharedString;

    #[test]
    fn ns_items_keep_selection() {
        let names: BTreeSet<String> = ["b", "a"].map(String::from).into();
        assert_eq!(
            ns_items(&names, None),
            [main_area::ALL_NAMESPACES, "a", "b"]
        );
        assert_eq!(
            ns_items(&names, Some("a")),
            [main_area::ALL_NAMESPACES, "a", "b"]
        );
        assert_eq!(
            ns_items(&names, Some("gone")),
            [main_area::ALL_NAMESPACES, "a", "b", "gone"]
        );
    }

    use crate::backend::testutil as cluster;
    use crate::ui::testutil;

    /// Give the backend's tokio thread and the app's tasks time to run.
    async fn settle(cx: &mut gpui::VisualTestContext, ms: u64) {
        for _ in 0..(ms / 50) {
            cx.background_executor
                .timer(std::time::Duration::from_millis(50))
                .await;
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    async fn shell_connects_to_the_cluster_and_lists_pods(cx: &mut gpui::TestAppContext) {
        let Some(pool) = cluster::pool_blocking() else {
            return;
        };
        cx.executor().allow_parking();
        cx.update(|cx| testutil::init(cx, pool, testutil::settings_dir("shell")));
        let (window, app) = testutil::open_app(cx);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        settle(&mut vcx, 5000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.pick_context(cluster::CONTEXT.into(), window, cx);
        });
        settle(&mut vcx, 5000).await;
        app.update_in(&mut vcx, |shell, _, _| {
            assert!(matches!(shell.active_conn(), Some(ConnState::Connected(_))));
        });
        for id in crate::ui::sidebar::nav_ids() {
            let id: SharedString = id.to_string().into();
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.select_nav(id.clone(), id.clone(), window, cx);
            });
            settle(&mut vcx, 400).await;
        }
    }

    #[gpui::test]
    async fn shell_opens_details_logs_shell_yaml_and_forwards(cx: &mut gpui::TestAppContext) {
        let Some(pool) = cluster::pool_blocking() else {
            return;
        };
        let client = cluster::block_on(pool.client(Some(cluster::CONTEXT))).unwrap();
        cluster::block_on(cluster::run_pod(
            &client,
            "ui-pod",
            8080,
            "echo ui-log-line; mkdir /www; echo hi > /www/index.html; httpd -f -p 8080 -h /www",
        ));
        cluster::block_on(cluster::wait_ready(&client, "default", "ui-pod"));
        cx.executor().allow_parking();
        cx.update(|cx| testutil::init(cx, pool, testutil::settings_dir("scenario")));
        let (window, app) = testutil::open_app(cx);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        settle(&mut vcx, 3000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.pick_context(cluster::CONTEXT.into(), window, cx);
        });
        settle(&mut vcx, 3000).await;

        // Wait for the pod to show up in the Pods table.
        let mut uid = None;
        for _ in 0..40 {
            uid = app.update_in(&mut vcx, |shell, _, cx| {
                shell.view.find_uid("default", "ui-pod", cx)
            });
            if uid.is_some() {
                break;
            }
            settle(&mut vcx, 500).await;
        }
        let uid = uid.expect("ui-pod listed");

        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_drawer(uid.clone(), window, cx);
            shell.open_logs(&uid, None, false, window, cx);
            shell.open_shell(&uid, None, window, cx);
            shell.toggle_managed_fields(window, cx);
            shell.yaml_edit(window, cx);
            crate::ui::palette::open(shell, crate::ui::palette::Mode::All, window, cx);
        });
        settle(&mut vcx, 6000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            assert_eq!(shell.logs.len(), 1);
            assert_eq!(shell.shells.len(), 1);
            let spec = crate::backend::portforward::ForwardSpec {
                context: cluster::CONTEXT.into(),
                namespace: "default".into(),
                target: crate::backend::portforward::ForwardTarget::Pod("ui-pod".into()),
                remote_port: 8080,
                local_port: None,
            };
            shell.start_port_forward(spec, false, window, cx);
            shell.clear_selection(window, cx);
        });
        settle(&mut vcx, 3000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            assert_eq!(shell.port_forwards.len(), 1);
            let id = shell.port_forwards[0].id;
            shell.stop_port_forward(id, cx);
            shell.close_logs(|_| false, cx);
            shell.close_shells(|_| false, cx);
            shell.close_yaml_edits(|_| false, cx);
            let _ = window;
        });
        settle(&mut vcx, 500).await;
    }

    #[gpui::test]
    async fn custom_namespace_narrows_views_by_label(cx: &mut gpui::TestAppContext) {
        let Some(pool) = cluster::pool_blocking() else {
            return;
        };
        let client = cluster::block_on(pool.client(Some(cluster::CONTEXT))).unwrap();
        cluster::block_on(cluster::run_pod(&client, "cns-ui", 8080, "sleep 3600"));
        cx.executor().allow_parking();
        cx.update(|cx| testutil::init(cx, pool, testutil::settings_dir("custom-ns")));
        let (window, app) = testutil::open_app(cx);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        settle(&mut vcx, 2000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            let res = crate::settings::AppSettings::set_all_custom_namespaces(
                cx,
                Vec::new(),
                Some((
                    cluster::CONTEXT,
                    vec![crate::settings::CustomNamespace {
                        name: "App".into(),
                        label: "app".into(),
                        ..Default::default()
                    }],
                )),
            );
            shell.custom_namespaces_changed(res, window, cx);
            shell.pick_context(cluster::CONTEXT.into(), window, cx);
        });
        let mut found = false;
        for _ in 0..40 {
            settle(&mut vcx, 500).await;
            found = app.read_with(&vcx, |shell, _| {
                shell
                    .custom_ns_values
                    .get("App")
                    .is_some_and(|v| v.contains("cns-ui"))
            });
            if found {
                break;
            }
        }
        assert!(found, "label value found");
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.pick_ns_item(Some("App: cns-ui"), window, cx);
            let pick = shell.custom_ns.clone().expect("custom namespace picked");
            assert_eq!(pick.selector(), "app=cns-ui");
            assert_eq!(shell.namespace, None);
            let key = shell.view_key.as_ref().expect("view started");
            assert_eq!(key.namespace, None, "watches every namespace");
            let filter = key.filter.as_ref().expect("label filter");
            assert_eq!(filter.selectors.labels.as_deref(), Some("app=cns-ui"));
            // Cluster-scoped kinds are narrowed too.
            shell.select_nav("Nodes".into(), "Nodes".into(), window, cx);
            let key = shell.view_key.as_ref().expect("view started");
            assert!(key.filter.is_some());
            shell.pick_ns_item(Some(main_area::ALL_NAMESPACES), window, cx);
            assert_eq!(shell.custom_ns, None);
            assert!(shell.view_key.as_ref().unwrap().filter.is_none());
        });
        settle(&mut vcx, 500).await;
    }

    #[gpui::test]
    async fn switching_contexts_keeps_their_tabs(cx: &mut gpui::TestAppContext) {
        keep_tabs_across_switches(cx).await;
    }

    async fn keep_tabs_across_switches(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, uid)) =
            testutil::shell_on_pod(cx, "keep", "keep-pod", "echo kept; sleep 3600").await
        else {
            return;
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.add_sources(
                vec![crate::backend::kubeconfig::Source::Raw(BROKEN.into())],
                window,
                cx,
            );
            shell.open_logs(&uid, None, false, window, cx);
            shell.namespace = Some("default".into());
        });
        settle(&mut vcx, 2000).await;
        let id = app.read_with(&vcx, |shell, _| shell.logs[0].id);
        app.update_in(&mut vcx, |shell, window, cx| {
            assert_eq!(shell.dock.current(), DockTab::Logs(id));
            shell.pick_context("broken".into(), window, cx);
            assert_eq!(
                shell.dock_tabs(cx),
                [DockTab::Yaml],
                "hidden in other contexts"
            );
            assert_eq!(shell.logs.len(), 1, "still open");
            assert_eq!(shell.namespace, None);
            assert!(shell.dock_open, "a new context keeps the dock as it is");
            shell.dock_open = false;
            shell.pick_context(cluster::CONTEXT.into(), window, cx);
            assert!(shell.dock_open, "the dock is open again where it was");
            assert!(shell.dock_tabs(cx).contains(&DockTab::Logs(id)));
            assert_eq!(shell.dock.current(), DockTab::Logs(id));
            assert_eq!(shell.namespace.as_deref(), Some("default"));
            shell.pick_context("broken".into(), window, cx);
            assert!(!shell.dock_open, "and stays closed where it was closed");
            shell.pick_context(cluster::CONTEXT.into(), window, cx);
        });
        settle(&mut vcx, 1000).await;
        app.update_in(&mut vcx, |shell, _, cx| shell.close_logs(|_| false, cx));
        settle(&mut vcx, 500).await;
    }

    // The scenario is a plain fn: `#[gpui::test]` overflows rustc's stack on
    // long bodies.
    #[gpui::test]
    async fn unreachable_context_dialogs_and_forwards(cx: &mut gpui::TestAppContext) {
        use_a_broken_context(cx).await;
    }

    const BROKEN: &str = "apiVersion: v1
kind: Config
clusters:
- name: broken
  cluster: { server: 'http://127.0.0.1:1' }
users:
- name: broken
  user: { token: x }
contexts:
- name: broken
  context: { cluster: broken, user: broken }
";

    async fn use_a_broken_context(cx: &mut gpui::TestAppContext) {
        let Some((mut vcx, app, _uid)) =
            testutil::shell_on_pod(cx, "broken", "brk-pod", "sleep 3600").await
        else {
            return;
        };
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.add_sources(
                vec![crate::backend::kubeconfig::Source::Raw(BROKEN.into())],
                window,
                cx,
            );
        });
        settle(&mut vcx, 2000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.pick_context("broken".into(), window, cx);
            // The main area says "Connecting to …" until the probe answers.
            assert!(matches!(shell.active_conn(), Some(ConnState::Connecting)));
            assert!(matches!(
                shell.view,
                crate::ui::resource_table::ResourceView::None
            ));
        });
        vcx.run_until_parked();
        settle(&mut vcx, 6000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            assert!(matches!(shell.active_conn(), Some(ConnState::Error(_))));
            shell.retry(window, cx);
        });
        settle(&mut vcx, 3000).await;
        for nav in ["Pods", "Nodes", "Cluster", "Overview"] {
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.select_nav(nav.into(), nav.into(), window, cx);
            });
            settle(&mut vcx, 500).await;
        }
        app.update_in(&mut vcx, |_shell, window, cx| {
            AppShell::manage_kubeconfigs(window, cx);
        });
        settle(&mut vcx, 1000).await;
        vcx.simulate_keystrokes("escape");
        app.update_in(&mut vcx, |_, window, cx| {
            AppShell::paste_kubeconfig(window, cx)
        });
        settle(&mut vcx, 500).await;
        vcx.simulate_keystrokes("escape");
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.open_clusters(window, cx);
            shell.pick_context(cluster::CONTEXT.into(), window, cx);
        });
        settle(&mut vcx, 4000).await;

        // A forward left running while the dock renders it.
        app.update_in(&mut vcx, |shell, window, cx| {
            let spec = crate::backend::portforward::ForwardSpec {
                context: cluster::CONTEXT.into(),
                namespace: "default".into(),
                target: crate::backend::portforward::ForwardTarget::Pod("brk-pod".into()),
                remote_port: 8080,
                local_port: None,
            };
            shell.start_port_forward(spec, false, window, cx);
        });
        settle(&mut vcx, 3000).await;
        app.update_in(&mut vcx, |shell, window, cx| {
            assert_eq!(shell.port_forwards.len(), 1);
            shell.show_dock_tab(DockTab::Yaml, window, cx);
        });
        settle(&mut vcx, 500).await;

        // Stop connecting to the broken context, then delete it.
        app.update_in(&mut vcx, |shell, window, cx| {
            shell.pick_context("broken".into(), window, cx);
            assert!(matches!(shell.active_conn(), Some(ConnState::Connecting)));
            shell.disconnect(&"broken".into(), window, cx);
            assert!(shell.active_context.is_none());
            assert!(shell.contexts_list.open);
            assert!(!shell.conn.contains_key("broken"));
            // The other context's forward survives.
            assert_eq!(shell.port_forwards.len(), 1);
            shell.delete_context("broken".into(), window, cx);
        });
        settle(&mut vcx, 2000).await;
        app.update_in(&mut vcx, |shell, _, _| {
            let super::Contexts::Loaded(list) = &shell.contexts else {
                panic!("contexts not loaded");
            };
            assert!(list.iter().all(|c| c.name != "broken"));
        });
    }

    // The scenario is a plain fn: `#[gpui::test]` overflows rustc's stack on
    // long bodies.
    #[gpui::test]
    async fn overview_pages_show_unhealthy_workloads(cx: &mut gpui::TestAppContext) {
        show_unhealthy_workloads(cx).await;
    }

    async fn show_unhealthy_workloads(cx: &mut gpui::TestAppContext) {
        use serde_json::json;
        let Some((mut vcx, app, _uid)) =
            testutil::shell_on_pod(cx, "unhealthy", "healthy-pod", "sleep 3600").await
        else {
            return;
        };
        let client = cluster::block_on(cluster::client()).unwrap();
        let container = |image: &str, cmd: serde_json::Value| json!([{"name": "c", "image": image, "command": cmd}]);
        for obj in [
            json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "bad-image"},
                "spec": {"containers": container("orlens.invalid/none:1", json!(["true"]))}}),
            json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "crasher"},
                "spec": {"containers": container("busybox:1.36", json!(["sh", "-c", "exit 1"]))}}),
            json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "failing-job"},
                "spec": {"backoffLimit": 0, "template": {"spec": {"restartPolicy": "Never",
                    "containers": container("busybox:1.36", json!(["sh", "-c", "exit 1"]))}}}}),
            json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "stuck-dep"},
                "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "stuck"}},
                    "template": {"metadata": {"labels": {"app": "stuck"}},
                        "spec": {"containers": container("orlens.invalid/none:2", json!(["true"]))}}}}),
            json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "ticker"},
                "spec": {"schedule": "* * * * *", "jobTemplate": {"spec": {"template": {"spec": {"restartPolicy": "Never",
                    "containers": container("busybox:1.36", json!(["true"]))}}}}}}),
        ] {
            cluster::block_on(cluster::create_json(&client, obj));
        }
        settle(&mut vcx, 15000).await;
        for nav in ["Overview", "Cluster", "Pods", "Jobs", "Events"] {
            app.update_in(&mut vcx, |shell, window, cx| {
                shell.select_nav(nav.into(), nav.into(), window, cx);
            });
            settle(&mut vcx, 4000).await;
        }
    }
}
