//! User settings kept across restarts in `~/.orlens/settings.toml`: window
//! geometry, island sizes, dock state, collapsed nav groups, keymap
//! overrides, read-only contexts, contexts pinned to the hotbar, custom
//! sidebar sections (global, or for one context), the overview pages' choices, Prometheus overrides
//! and custom node-shell pods.
//! Every field has a default, so old or partial files load.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use gpui_kit::{App, Bounds, Global, Pixels, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};

use crate::backend::kubeconfig_store;

pub const FILE_NAME: &str = "settings.toml";

/// The smallest and largest UI zoom.
pub const ZOOM_RANGE: (f32, f32) = (0.5, 3.0);

/// `zoom` within [`ZOOM_RANGE`]; 1.0 for NaN or infinities (e.g. a bad
/// settings file).
pub const fn clamp_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() {
        zoom.clamp(ZOOM_RANGE.0, ZOOM_RANGE.1)
    } else {
        1.0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Double-tapping Shift opens Search Everywhere.
    pub double_shift: bool,
    /// UI zoom factor: 1.0 is 100%; see [`clamp_zoom`].
    pub zoom: f32,
    /// Light or dark colors, or whichever the system uses.
    pub theme: ThemePref,
    /// Accent color of selections, focus and primary buttons.
    #[serde(skip_serializing_if = "AccentPref::is_default")]
    pub accent: AccentPref,
    pub layout: Layout,
    /// Keystroke (e.g. `"ctrl-shift-a"`) to action name (e.g.
    /// `"FindAction"`); an empty name removes that default binding.
    pub keymap: BTreeMap<String, String>,
    /// Contexts where nothing may be changed: no delete, edit, scale,
    /// restart, cordon/drain, port-forward or shell.
    pub read_only_contexts: BTreeSet<String>,
    /// Contexts shown in the hotbar, in the order they were pinned; the
    /// hotbar shows those of the selected tab.
    pub pinned_contexts: Vec<String>,
    /// The selected tab of the contexts window and the hotbar; `None` is
    /// "Kubeconfigs".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tab: Option<String>,
    /// Sidebar sections of discovered resources, in sidebar order; a
    /// resource goes to the first section that matches it.
    pub sections: Vec<SidebarSection>,
    /// Sidebar sections of one context only, keyed by context name; they
    /// come after the global `sections`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub context_sections: BTreeMap<String, Vec<SidebarSection>>,
    /// Custom filters: sidebar views of the objects that match label and
    /// field selectors, in the sidebar's Custom Filters tab.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<FilterSection>,
    /// Custom filters of one context only, keyed by context name; they come
    /// after the global `filters`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub context_filters: BTreeMap<String, Vec<FilterSection>>,
    /// Custom namespaces: groupings of objects by the value of a label,
    /// offered at the bottom of the namespace selector.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_namespaces: Vec<CustomNamespace>,
    /// Custom namespaces of one context only, keyed by context name; they
    /// come after the global `custom_namespaces`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub context_custom_namespaces: BTreeMap<String, Vec<CustomNamespace>>,
    /// Style of the overview pages and the Cluster page's chart choices.
    pub overview: OverviewSettings,
    /// Where each context's Prometheus is, when auto-detection should not
    /// be used; keyed by context name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub prometheus: BTreeMap<String, PrometheusOverride>,
    /// Node-shell pods besides the built-in one, local node-shell commands,
    /// and which one Shell uses.
    #[serde(skip_serializing_if = "NodeShellSettings::is_empty")]
    pub node_shell: NodeShellSettings,
    /// Tabs of the contexts window besides "Kubeconfigs", each filled from
    /// a folder or by commands.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context_tabs: Vec<ContextTab>,
    /// Initials and colour of contexts' avatars chosen by the user, keyed
    /// by context name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub context_avatars: BTreeMap<String, ContextAvatar>,
    /// Hotbars of the user's own, each a named, ordered set of contexts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_hotbars: Vec<CustomHotbar>,
    /// The custom hotbar the hotbar shows; `None` is the default one (the
    /// pinned contexts of the selected tab).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_hotbar: Option<String>,
}

/// A hotbar of the user's own: a name and its contexts, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomHotbar {
    pub name: String,
    pub contexts: Vec<String>,
}

/// A context's avatar as the user chose it; unset parts are derived from
/// the context's name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextAvatar {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initials: Option<String>,
    /// `#rrggbb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl ContextAvatar {
    pub const fn is_empty(&self) -> bool {
        self.initials.is_none() && self.color.is_none()
    }
}

/// A tab of the contexts window: its contexts come from `folder`, or from
/// the items `list_command` prints, each fetched with `fetch_command`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextTab {
    pub name: String,
    /// A folder of kubeconfigs (`~` is the home folder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Prints one item per line; blank lines and `#` comments are skipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_command: Option<String>,
    /// Prints a kubeconfig's path (its last line), or kubeconfig YAML, for
    /// item `{name}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetch_command: Option<String>,
    /// Fetch again each time one of the tab's contexts is opened, e.g. to
    /// renew short-lived credentials.
    pub fetch_on_connect: bool,
    /// The node shell (pod or command name) Shell starts on this tab's
    /// contexts; the global default if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_shell: Option<String>,
    /// Typed when the list command asks for a password; else asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_password: Option<Secret>,
    /// Typed when the fetch command asks for a password; else asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetch_password: Option<Secret>,
}

/// A tab's list or fetch command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabCommand {
    List,
    Fetch,
}

impl TabCommand {
    pub const fn label(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Fetch => "fetch",
        }
    }
}

/// A password kept in settings: base64 in the file, which hides it from a
/// glance but is not encryption. Never printed by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine as _;
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine as _;
        let text = String::deserialize(d)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(serde::de::Error::custom)?;
        String::from_utf8(bytes)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

impl Default for ContextTab {
    fn default() -> Self {
        Self {
            name: String::new(),
            folder: None,
            list_command: None,
            fetch_command: None,
            fetch_on_connect: true,
            node_shell: None,
            list_password: None,
            fetch_password: None,
        }
    }
}

impl ContextTab {
    /// Whether the tab is filled by commands (else from a folder).
    pub const fn is_command(&self) -> bool {
        self.folder.is_none()
    }

    /// The password saved for `command`, if any.
    pub fn password(&self, command: TabCommand) -> Option<&str> {
        match command {
            TabCommand::List => self.list_password.as_ref(),
            TabCommand::Fetch => self.fetch_password.as_ref(),
        }
        .map(|s| s.0.as_str())
    }

    /// The folder, with a leading `~` made the home folder.
    pub fn folder_path(&self) -> Option<std::path::PathBuf> {
        let f = self.folder.as_deref()?.trim();
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
        Some(match (f.strip_prefix('~'), home) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
                std::path::PathBuf::from(home).join(rest.trim_start_matches('/'))
            }
            _ => std::path::PathBuf::from(f),
        })
    }
}

/// The user's node-shell pods and commands, and the one a node's Shell
/// button starts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeShellSettings {
    /// Name of the pod or command Shell starts; `None` (or a name no
    /// longer listed) is the built-in pod.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub pods: Vec<NodeShellPod>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<NodeShellCommand>,
}

/// A node shell run on this machine instead of in a pod, e.g. `ssh {node}`:
/// placeholders are filled in for the node (see
/// [`crate::backend::node_command`]) and the result runs with `/bin/sh -c`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeShellCommand {
    pub name: String,
    pub command: String,
}

/// The built-in node-shell pod's name in settings: a tab's `node_shell`
/// may pick it over a global default.
pub const BUILTIN_NAME: &str = "Built-in";

/// What a node shell of the user's settings starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeShellKind<'a> {
    Builtin,
    Pod(&'a NodeShellPod),
    Command(&'a NodeShellCommand),
}

/// A node-shell pod of the user's: a Pod manifest that orlens pins to the
/// node (it sets `spec.nodeName`, its labels and a `generateName`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeShellPod {
    pub name: String,
    /// The Pod manifest, in YAML.
    pub manifest: String,
    /// Command run in the pod; the built-in host shell if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Container to exec into; the first one if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

impl NodeShellSettings {
    pub const fn is_empty(&self) -> bool {
        self.default.is_none() && self.pods.is_empty() && self.commands.is_empty()
    }

    /// The pod or command named `name`; the built-in pod for `None` or a
    /// name not listed.
    pub fn shell(&self, name: Option<&str>) -> NodeShellKind<'_> {
        let Some(name) = name else {
            return NodeShellKind::Builtin;
        };
        if let Some(p) = self.pods.iter().find(|p| p.name == name) {
            return NodeShellKind::Pod(p);
        }
        self.commands
            .iter()
            .find(|c| c.name == name)
            .map_or(NodeShellKind::Builtin, NodeShellKind::Command)
    }

    /// The pod or command Shell starts.
    pub fn default_shell(&self) -> NodeShellKind<'_> {
        self.shell(self.default.as_deref())
    }

    /// The pod or command Shell starts on a context of a tab whose default
    /// is `tab_default`: that one if listed, else [`Self::default_shell`].
    pub fn default_shell_for(&self, tab_default: Option<&str>) -> NodeShellKind<'_> {
        match self.shell(tab_default) {
            NodeShellKind::Builtin if tab_default != Some(BUILTIN_NAME) => self.default_shell(),
            k => k,
        }
    }

    /// The name of the pod or command Shell starts; `None` for the
    /// built-in pod.
    pub fn default_name(&self) -> Option<&str> {
        Self::name_of(self.default_shell())
    }

    /// [`Self::default_name`] on a tab whose default is `tab_default`.
    pub fn default_name_for(&self, tab_default: Option<&str>) -> Option<&str> {
        Self::name_of(self.default_shell_for(tab_default))
    }

    const fn name_of(k: NodeShellKind<'_>) -> Option<&str> {
        match k {
            NodeShellKind::Builtin => None,
            NodeShellKind::Pod(p) => Some(p.name.as_str()),
            NodeShellKind::Command(c) => Some(c.name.as_str()),
        }
    }
}

/// The color theme the user picked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    Dark,
    Light,
    /// Follow the system's light/dark appearance.
    System,
}

/// The accent color: one of Ubuntu's (Yaru) accents, Orange by default, or
/// Indigo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccentPref {
    #[serde(alias = "orlens")]
    Indigo,
    #[default]
    Orange,
    Bark,
    Gold,
    Burgundy,
    Viridian,
    PrussianGreen,
    Blue,
    Purple,
    Magenta,
    Red,
}

impl AccentPref {
    /// All accents, in the order they are shown.
    pub const ALL: [Self; 11] = [
        Self::Orange,
        Self::Bark,
        Self::Gold,
        Self::Burgundy,
        Self::Viridian,
        Self::PrussianGreen,
        Self::Blue,
        Self::Purple,
        Self::Magenta,
        Self::Red,
        Self::Indigo,
    ];

    // serde's `skip_serializing_if` passes a reference.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Indigo => "Indigo",
            Self::Orange => "Orange",
            Self::Bark => "Bark",
            Self::Gold => "Gold",
            Self::Burgundy => "Burgundy",
            Self::Viridian => "Viridian",
            Self::PrussianGreen => "Prussian Green",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Magenta => "Magenta",
            Self::Red => "Red",
        }
    }

    /// The accent as 0xRRGGBB.
    pub const fn rgb(self) -> u32 {
        match self {
            Self::Indigo => 0x005b_5bd6,
            Self::Orange => 0x00e9_5420,
            Self::Bark => 0x0078_7859,
            Self::Gold => 0x00d4_a017,
            Self::Burgundy => 0x009b_1b3a,
            Self::Viridian => 0x0003_875b,
            Self::PrussianGreen => 0x0030_8280,
            Self::Blue => 0x0000_73e5,
            Self::Purple => 0x0077_64d8,
            Self::Magenta => 0x00b3_4cb3,
            Self::Red => 0x00da_3450,
        }
    }
}

/// How the Workloads Overview and Cluster pages draw, and what the Cluster
/// page's metrics chart shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverviewSettings {
    pub style: OverviewStyle,
    pub metric: MetricKind,
    pub node_role: NodeRole,
    pub range: MetricsRange,
}

/// Pie charts, or cards with bars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverviewStyle {
    #[default]
    Charts,
    Cards,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MetricKind {
    #[default]
    Cpu,
    Memory,
}

/// Nodes whose metrics the Cluster page shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeRole {
    /// Control plane nodes.
    Master,
    #[default]
    Worker,
}

/// The time span of the Cluster page's metrics: the last `n` seconds, or
/// a fixed span in Unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MetricsRange {
    Last(u32),
    Custom { start: i64, end: i64 },
}

impl Default for MetricsRange {
    fn default() -> Self {
        Self::Last(3600)
    }
}

/// A context's Prometheus service, reached through the API server's
/// service proxy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrometheusOverride {
    /// Which provider's queries to use (`lens`, `helm14`, `helm`,
    /// `operator`, `stacklight`, `openshift`, `gke`); auto-detected if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// `namespace/service:port`; found by the provider if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Path prefix of the Prometheus API behind the service (e.g. `/prometheus`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    pub https: bool,
}

/// A sidebar section listing the discovered resources its matchers pick.
/// Named like a built-in group (e.g. `Network`), it adds to that group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarSection {
    pub name: String,
    pub resources: Vec<ResourceMatcher>,
}

/// Picks resources by API group (`core` for the core group), version and
/// kind. Each field is a wildcard pattern (`*`, `?`) that matches the
/// whole value, or a regex between slashes that matches anywhere unless
/// anchored (`/^v1/`); both ignore case. A missing or empty
/// field matches anything. Kept as written: patterns are checked when
/// used, so a bad one doesn't make the whole file unreadable.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceMatcher {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// A custom namespace: objects with the same value of `label` belong to
/// one namespace, shown as `{name}: {value}` in the namespace selector.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomNamespace {
    pub name: String,
    /// The grouping label key, e.g. `app.kubernetes.io/part-of`.
    pub label: String,
    /// Kinds scanned for the label's values on top of the default ones
    /// (namespaces, pods, services, configmaps, secrets, PVCs, workloads).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<ResourceMatcher>,
}

/// A custom filter: lists the objects of the kinds `resources` pick (every
/// kind when empty) that match the selectors. Unlike a [`SidebarSection`],
/// it does not move those kinds out of the other sidebar groups.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterSection {
    pub name: String,
    /// Kubernetes label selector, e.g. `app=web,tier in (a,b),!canary`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label_selector: String,
    /// Kubernetes field selector, e.g. `status.phase=Running`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub field_selector: String,
    /// Namespaces the objects must be in; empty = any (or the picked one).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub namespaces: Vec<String>,
    /// Wildcard pattern or `/regex/` the object name must match.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub object_name: String,
    /// Kinds to look in; empty = every kind the cluster serves.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<ResourceMatcher>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            double_shift: true,
            zoom: 1.0,
            theme: ThemePref::default(),
            accent: AccentPref::default(),
            layout: Layout::default(),
            keymap: BTreeMap::new(),
            read_only_contexts: BTreeSet::new(),
            pinned_contexts: Vec::new(),
            context_tab: None,
            sections: Vec::new(),
            context_sections: BTreeMap::new(),
            filters: Vec::new(),
            context_filters: BTreeMap::new(),
            custom_namespaces: Vec::new(),
            context_custom_namespaces: BTreeMap::new(),
            overview: OverviewSettings::default(),
            prometheus: BTreeMap::new(),
            node_shell: NodeShellSettings::default(),
            context_tabs: Vec::new(),
            context_avatars: BTreeMap::new(),
            custom_hotbars: Vec::new(),
            active_hotbar: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub sidebar_width: f32,
    pub dock_height: f32,
    pub dock_open: bool,
    /// Width of the dock's right pane when split; `None` = half the dock.
    pub dock_right_width: Option<f32>,
    pub drawer_width: f32,
    /// Static nav groups the user collapsed.
    pub nav_collapsed: Vec<String>,
    /// The sidebar tab shown.
    pub sidebar_tab: SidebarTab,
    /// Last window geometry; `None` = centered at the default size.
    pub window: Option<WindowGeometry>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            sidebar_width: 220.,
            dock_height: 240.,
            dock_open: true,
            dock_right_width: None,
            drawer_width: 360.,
            nav_collapsed: Vec::new(),
            sidebar_tab: SidebarTab::default(),
            window: None,
        }
    }
}

/// The tabs of the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarTab {
    /// Built-in views, custom sections and discovered resources.
    #[default]
    Resources,
    /// The custom filters.
    Filters,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

impl WindowGeometry {
    pub fn from_bounds(b: WindowBounds) -> Self {
        let (r, maximized) = match b {
            WindowBounds::Windowed(r) => (r, false),
            WindowBounds::Maximized(r) | WindowBounds::Fullscreen(r) => (r, true),
        };
        Self {
            x: r.origin.x.into(),
            y: r.origin.y.into(),
            width: r.size.width.into(),
            height: r.size.height.into(),
            maximized,
        }
    }

    /// The bounds to open the window with; `None` if implausible (e.g. a
    /// hand-edited zero size).
    pub fn to_bounds(self, min: gpui_kit::Size<Pixels>) -> Option<WindowBounds> {
        let ok = [self.x, self.y, self.width, self.height]
            .iter()
            .all(|v| v.is_finite());
        if !ok || px(self.width) < min.width || px(self.height) < min.height {
            return None;
        }
        let r = Bounds {
            origin: point(px(self.x), px(self.y)),
            size: size(px(self.width), px(self.height)),
        };
        Some(if self.maximized {
            WindowBounds::Maximized(r)
        } else {
            WindowBounds::Windowed(r)
        })
    }
}

impl Settings {
    /// Parse `text`; errors name the bad key and line.
    ///
    /// # Errors
    /// If `text` is not valid TOML or a value has the wrong type.
    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }

    /// # Errors
    /// Never in practice; every field serializes.
    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// The global sections, then those of `context` only.
    pub fn sections_for(&self, context: Option<&str>) -> Vec<SidebarSection> {
        let mut all = self.sections.clone();
        if let Some(own) = context.and_then(|c| self.context_sections.get(c)) {
            all.extend(own.iter().cloned());
        }
        all
    }

    /// The global filters, then those of `context` only.
    pub fn filters_for(&self, context: Option<&str>) -> Vec<FilterSection> {
        let mut all = self.filters.clone();
        if let Some(own) = context.and_then(|c| self.context_filters.get(c)) {
            all.extend(own.iter().cloned());
        }
        all
    }

    /// The global custom namespaces, then those of `context` only.
    pub fn custom_namespaces_for(&self, context: Option<&str>) -> Vec<CustomNamespace> {
        let mut all = self.custom_namespaces.clone();
        if let Some(own) = context.and_then(|c| self.context_custom_namespaces.get(c)) {
            all.extend(own.iter().cloned());
        }
        all
    }

    /// Whether `context` is marked read-only.
    pub fn is_read_only(&self, context: &str) -> bool {
        self.read_only_contexts.contains(context)
    }

    /// Mark `context` read-only or not; returns whether that changed.
    pub fn set_read_only(&mut self, context: &str, on: bool) -> bool {
        if on {
            self.read_only_contexts.insert(context.to_owned())
        } else {
            self.read_only_contexts.remove(context)
        }
    }

    /// Whether `context` is pinned to the hotbar.
    pub fn is_pinned(&self, context: &str) -> bool {
        self.pinned_contexts.iter().any(|c| c == context)
    }

    /// Move pinned `context` to where pinned `target` is, so it takes that
    /// slot; returns whether the order changed.
    pub fn move_pinned(&mut self, context: &str, target: &str) -> bool {
        let pins = &mut self.pinned_contexts;
        let (Some(from), Some(to)) = (
            pins.iter().position(|c| c == context),
            pins.iter().position(|c| c == target),
        ) else {
            return false;
        };
        if from == to {
            return false;
        }
        let c = pins.remove(from);
        pins.insert(to, c);
        true
    }

    /// Pin `context` to the end of the hotbar, or unpin it; returns whether
    /// that changed.
    pub fn set_pinned(&mut self, context: &str, on: bool) -> bool {
        if on {
            if self.is_pinned(context) {
                return false;
            }
            self.pinned_contexts.push(context.to_owned());
            true
        } else {
            let before = self.pinned_contexts.len();
            self.pinned_contexts.retain(|c| c != context);
            self.pinned_contexts.len() != before
        }
    }

    /// The custom hotbar the hotbar shows, if one is selected and exists.
    pub fn active_custom_hotbar(&self) -> Option<&CustomHotbar> {
        let name = self.active_hotbar.as_deref()?;
        self.custom_hotbars.iter().find(|h| h.name == name)
    }

    /// Whether `context` is in the custom hotbar `hotbar`.
    pub fn in_hotbar(&self, hotbar: &str, context: &str) -> bool {
        self.custom_hotbars
            .iter()
            .any(|h| h.name == hotbar && h.contexts.iter().any(|c| c == context))
    }

    /// Add `context` to the end of custom hotbar `hotbar`, or remove it;
    /// returns whether that changed.
    pub fn set_in_hotbar(&mut self, hotbar: &str, context: &str, on: bool) -> bool {
        let Some(h) = self.custom_hotbars.iter_mut().find(|h| h.name == hotbar) else {
            return false;
        };
        let present = h.contexts.iter().any(|c| c == context);
        if on && !present {
            h.contexts.push(context.to_owned());
            true
        } else if !on && present {
            h.contexts.retain(|c| c != context);
            true
        } else {
            false
        }
    }

    /// Move `context` of custom hotbar `hotbar` to where `target` is;
    /// returns whether the order changed.
    pub fn move_in_hotbar(&mut self, hotbar: &str, context: &str, target: &str) -> bool {
        let Some(h) = self.custom_hotbars.iter_mut().find(|h| h.name == hotbar) else {
            return false;
        };
        let (Some(from), Some(to)) = (
            h.contexts.iter().position(|c| c == context),
            h.contexts.iter().position(|c| c == target),
        ) else {
            return false;
        };
        if from == to {
            return false;
        }
        let c = h.contexts.remove(from);
        h.contexts.insert(to, c);
        true
    }

    /// Add an empty custom hotbar; false if the name is blank or taken.
    pub fn add_hotbar(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.custom_hotbars.iter().any(|h| h.name == name) {
            return false;
        }
        self.custom_hotbars.push(CustomHotbar {
            name: name.to_owned(),
            contexts: Vec::new(),
        });
        true
    }

    /// Rename custom hotbar `from` to `to`; false if `from` is unknown or
    /// `to` is blank or taken.
    pub fn rename_hotbar(&mut self, from: &str, to: &str) -> bool {
        let to = to.trim();
        if to.is_empty() || to == from || self.custom_hotbars.iter().any(|h| h.name == to) {
            return false;
        }
        let Some(h) = self.custom_hotbars.iter_mut().find(|h| h.name == from) else {
            return false;
        };
        to.clone_into(&mut h.name);
        if self.active_hotbar.as_deref() == Some(from) {
            self.active_hotbar = Some(to.to_owned());
        }
        true
    }

    /// Delete custom hotbar `name`; the default hotbar is shown if it was
    /// the selected one.
    pub fn delete_hotbar(&mut self, name: &str) -> bool {
        let before = self.custom_hotbars.len();
        self.custom_hotbars.retain(|h| h.name != name);
        if self.active_hotbar.as_deref() == Some(name) {
            self.active_hotbar = None;
        }
        self.custom_hotbars.len() != before
    }

    /// Remove `context` from every custom hotbar.
    pub fn remove_from_hotbars(&mut self, context: &str) {
        for h in &mut self.custom_hotbars {
            h.contexts.retain(|c| c != context);
        }
    }

    /// Set `context`'s avatar (an empty one removes it); returns whether
    /// that changed.
    pub fn set_avatar(&mut self, context: &str, avatar: ContextAvatar) -> bool {
        if avatar.is_empty() {
            self.context_avatars.remove(context).is_some()
        } else {
            self.context_avatars
                .insert(context.to_owned(), avatar.clone())
                != Some(avatar)
        }
    }
}

/// The settings in use and where they live.
pub struct AppSettings {
    pub value: Settings,
    /// `None` if the home directory is unknown; nothing is saved then.
    dir: Option<PathBuf>,
    /// The file could not be parsed: keep the user's file as it is.
    frozen: bool,
    /// Why the file was not used, to show once the window is up.
    pub load_error: Option<String>,
}

impl Global for AppSettings {}

impl AppSettings {
    /// Read `dir/settings.toml`; a missing file gives the defaults, a
    /// malformed one gives the defaults and an error, and is never
    /// overwritten.
    pub fn load(dir: Option<PathBuf>) -> Self {
        let read = dir
            .as_deref()
            .map(|d| std::fs::read_to_string(d.join(FILE_NAME)));
        let (value, load_error) = match read {
            None => (Settings::default(), None),
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
            Some(Err(e)) => (Settings::default(), Some(format!("{e}"))),
            Some(Ok(text)) => match Settings::parse(&text) {
                Ok(s) => (s, None),
                Err(e) => (Settings::default(), Some(format!("{e:#}"))),
            },
        };
        Self {
            value,
            frozen: load_error.is_some(),
            dir,
            load_error,
        }
    }

    /// Load from `~/.orlens` and install as the app's global.
    pub fn init(cx: &mut App) {
        cx.set_global(Self::load(kubeconfig_store::orlens_dir()));
    }

    pub fn get(cx: &App) -> &Settings {
        &cx.global::<Self>().value
    }

    /// The settings file's path, if the home directory is known.
    pub fn path(&self) -> Option<PathBuf> {
        self.dir.as_deref().map(|d| d.join(FILE_NAME))
    }

    /// Re-read the file. On a parse error the current settings stay and
    /// the error is returned.
    ///
    /// # Errors
    /// If the file cannot be read or parsed.
    pub fn reload(&mut self) -> Result<()> {
        let Some(path) = self.path() else {
            return Ok(());
        };
        let value = match std::fs::read_to_string(&path) {
            Ok(text) => Settings::parse(&text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e.into()),
        };
        self.value = value;
        self.frozen = false;
        self.load_error = None;
        Ok(())
    }

    /// Change the settings with `f` and write them out if they changed.
    /// Write errors are ignored: losing a divider position is no reason to
    /// interrupt the user.
    pub fn update(cx: &mut App, f: impl FnOnce(&mut Settings)) {
        if Self::set(cx, f) {
            let _ = cx.global::<Self>().save();
        }
    }

    /// Change the settings in memory only (e.g. while the window is being
    /// dragged); returns whether anything changed. Saved by the next
    /// [`Self::update`] or [`Self::save`].
    pub fn set(cx: &mut App, f: impl FnOnce(&mut Settings)) -> bool {
        let this = cx.global_mut::<Self>();
        let before = this.value.clone();
        f(&mut this.value);
        this.value != before
    }

    /// Mark `context` read-only or not and save at once. Unlike
    /// [`Self::update`], a failed save is reported: the user should know
    /// if a safety setting will not survive a restart.
    ///
    /// # Errors
    /// If the file cannot be written, or was malformed (the change then
    /// holds only until the app quits).
    pub fn set_read_only(cx: &mut App, context: &str, on: bool) -> Result<()> {
        if !Self::set(cx, |s| {
            s.set_read_only(context, on);
        }) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Pin `context` to the hotbar or unpin it, and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn set_pinned(cx: &mut App, context: &str, on: bool) -> Result<()> {
        if !Self::set(cx, |s| {
            s.set_pinned(context, on);
        }) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Set `context`'s avatar (an empty one removes it) and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn set_avatar(cx: &mut App, context: &str, avatar: ContextAvatar) -> Result<()> {
        if !Self::set(cx, |s| {
            s.set_avatar(context, avatar);
        }) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Apply `change` to the settings and save at once, if it changed them.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn edit_hotbars(cx: &mut App, change: impl FnOnce(&mut Settings)) -> Result<()> {
        if !Self::set(cx, change) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Move pinned `context` to the slot of `target` and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn move_pinned(cx: &mut App, context: &str, target: &str) -> Result<()> {
        if !Self::set(cx, |s| {
            s.move_pinned(context, target);
        }) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Replace the global sections and the ones of `context` (when there
    /// is one) and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn set_all_sections(
        cx: &mut App,
        global: Vec<SidebarSection>,
        context: Option<(&str, Vec<SidebarSection>)>,
    ) -> Result<()> {
        if !Self::set(cx, |s| {
            s.sections = global;
            if let Some((ctx, list)) = context {
                if list.is_empty() {
                    s.context_sections.remove(ctx);
                } else {
                    s.context_sections.insert(ctx.to_owned(), list);
                }
            }
        }) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Replace the global filters and the ones of `context` (when there
    /// is one) and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn set_all_filters(
        cx: &mut App,
        global: Vec<FilterSection>,
        context: Option<(&str, Vec<FilterSection>)>,
    ) -> Result<()> {
        if !Self::set(cx, |s| {
            s.filters = global;
            if let Some((ctx, list)) = context {
                if list.is_empty() {
                    s.context_filters.remove(ctx);
                } else {
                    s.context_filters.insert(ctx.to_owned(), list);
                }
            }
        }) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Replace the global custom namespaces and the ones of `context` (when
    /// there is one) and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn set_all_custom_namespaces(
        cx: &mut App,
        global: Vec<CustomNamespace>,
        context: Option<(&str, Vec<CustomNamespace>)>,
    ) -> Result<()> {
        if !Self::set(cx, |s| {
            s.custom_namespaces = global;
            if let Some((ctx, list)) = context {
                if list.is_empty() {
                    s.context_custom_namespaces.remove(ctx);
                } else {
                    s.context_custom_namespaces.insert(ctx.to_owned(), list);
                }
            }
        }) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Replace the node-shell pods and the default, and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn set_node_shell(cx: &mut App, node_shell: NodeShellSettings) -> Result<()> {
        if !Self::set(cx, |s| s.node_shell = node_shell) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Replace the context tabs, and save at once.
    ///
    /// # Errors
    /// As for [`Self::set_read_only`].
    pub fn set_context_tabs(cx: &mut App, tabs: Vec<ContextTab>) -> Result<()> {
        if !Self::set(cx, |s| s.context_tabs = tabs) {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Save (or with `None` forget) the password of tab `tab`'s `command`.
    ///
    /// # Errors
    /// If the settings cannot be saved.
    pub fn set_tab_password(
        cx: &mut App,
        tab: &str,
        command: TabCommand,
        password: Option<String>,
    ) -> Result<()> {
        let changed = Self::set(cx, |s| {
            if let Some(t) = s.context_tabs.iter_mut().find(|t| t.name == tab) {
                let slot = match command {
                    TabCommand::List => &mut t.list_password,
                    TabCommand::Fetch => &mut t.fetch_password,
                };
                *slot = password.map(Secret);
            }
        });
        if !changed {
            return Ok(());
        }
        Self::save_reporting(cx)
    }

    /// Save after a change the user should hear about if it is lost.
    fn save_reporting(cx: &App) -> Result<()> {
        let this = cx.global::<Self>();
        if this.frozen {
            bail!("the settings file could not be parsed, so this lasts only until orlens quits");
        }
        this.save()
    }

    /// Write the settings, unless the file on disk could not be parsed.
    ///
    /// # Errors
    /// If the file cannot be written.
    pub fn save(&self) -> Result<()> {
        match &self.dir {
            Some(dir) if !self.frozen => write(dir, &self.value),
            _ => Ok(()),
        }
    }
}

fn write(dir: &Path, s: &Settings) -> Result<()> {
    let text = format!(
        "# orlens settings; edited by the app, but safe to edit by hand.\n\n{}",
        s.to_toml()?
    );
    kubeconfig_store::write_atomic(dir, FILE_NAME, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("orlens-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn round_trip() {
        let mut s = Settings::default();
        s.layout.sidebar_width = 300.;
        s.layout.dock_right_width = Some(420.);
        s.layout.nav_collapsed = vec!["Storage".into()];
        s.layout.window = Some(WindowGeometry {
            x: 10.,
            y: 20.,
            width: 1200.,
            height: 800.,
            maximized: true,
        });
        s.keymap.insert("ctrl-k".into(), "FindAction".into());
        s.keymap.insert("ctrl-shift-a".into(), String::new());
        s.read_only_contexts.insert("prod".into());
        s.pinned_contexts = vec!["prod".into(), "dev".into()];
        s.sections = vec![SidebarSection {
            name: "Cert Manager".into(),
            resources: vec![
                ResourceMatcher {
                    group: Some("cert-manager.io".into()),
                    ..ResourceMatcher::default()
                },
                ResourceMatcher {
                    group: Some("/(^|\\.)istio\\.io$/".into()),
                    version: Some("v1*".into()),
                    kind: Some("VirtualService".into()),
                },
            ],
        }];
        s.overview = OverviewSettings {
            style: OverviewStyle::Cards,
            metric: MetricKind::Memory,
            node_role: NodeRole::Master,
            range: MetricsRange::Custom {
                start: 100,
                end: 200,
            },
        };
        s.prometheus.insert(
            "prod".into(),
            PrometheusOverride {
                provider: Some("operator".into()),
                service: Some("monitoring/prometheus:9090".into()),
                prefix: "/prom".into(),
                https: true,
            },
        );
        s.node_shell = NodeShellSettings {
            default: Some("alpine".into()),
            pods: vec![
                NodeShellPod {
                    name: "alpine".into(),
                    manifest: "spec:\n  containers:\n  - name: shell\n    image: alpine\n".into(),
                    command: Some(vec!["sh".into()]),
                    container: Some("shell".into()),
                },
                NodeShellPod {
                    name: "plain".into(),
                    manifest: "spec: {}\n".into(),
                    ..NodeShellPod::default()
                },
            ],
            commands: vec![NodeShellCommand {
                name: "ssh".into(),
                command: "ssh -F {kubeconfig_dir}/ssh-config {node}".into(),
            }],
        };
        let text = s.to_toml().unwrap();
        assert_eq!(Settings::parse(&text).unwrap(), s);
    }

    #[test]
    fn node_shell_default_falls_back_to_builtin() {
        let mut s = Settings::default();
        assert!(s.node_shell.is_empty());
        assert!(!s.to_toml().unwrap().contains("node_shell"));
        assert_eq!(s.node_shell.default_shell(), NodeShellKind::Builtin);
        s.node_shell.pods.push(NodeShellPod {
            name: "a".into(),
            ..NodeShellPod::default()
        });
        s.node_shell.default = Some("gone".into());
        assert_eq!(s.node_shell.default_shell(), NodeShellKind::Builtin);
        assert_eq!(s.node_shell.default_name(), None);
        s.node_shell.default = Some("a".into());
        assert_eq!(s.node_shell.default_name(), Some("a"));
        s.node_shell.commands.push(NodeShellCommand {
            name: "ssh".into(),
            command: "ssh {node}".into(),
        });
        s.node_shell.default = Some("ssh".into());
        assert!(matches!(
            s.node_shell.default_shell(),
            NodeShellKind::Command(c) if c.name == "ssh"
        ));
        assert_eq!(s.node_shell.default_name(), Some("ssh"));
        assert_eq!(
            s.node_shell.shell(Some("a")),
            NodeShellKind::Pod(&s.node_shell.pods[0])
        );
        assert_eq!(s.node_shell.shell(None), NodeShellKind::Builtin);
        // A tab's own default wins; the built-in pod can be picked over the
        // global default; unknown names fall back to the global default.
        assert_eq!(s.node_shell.default_name_for(Some("a")), Some("a"));
        assert_eq!(s.node_shell.default_name_for(Some(BUILTIN_NAME)), None);
        assert_eq!(s.node_shell.default_name_for(Some("gone")), Some("ssh"));
        assert_eq!(s.node_shell.default_name_for(None), Some("ssh"));
    }

    #[test]
    fn context_tabs_round_trip() {
        let mut s = Settings::default();
        assert!(!s.to_toml().unwrap().contains("context_tabs"));
        s.context_tabs = vec![
            ContextTab {
                name: "team".into(),
                list_command: Some("tool list".into()),
                fetch_command: Some("tool fetch {name}".into()),
                node_shell: Some("ssh".into()),
                fetch_password: Some(Secret("s3cret".into())),
                ..ContextTab::default()
            },
            ContextTab {
                name: "local".into(),
                folder: Some("~/kube".into()),
                fetch_on_connect: false,
                ..ContextTab::default()
            },
        ];
        let text = s.to_toml().unwrap();
        assert_eq!(Settings::parse(&text).unwrap(), s);
        // Passwords are base64 in the file, never plain, and absent if unset.
        assert!(text.contains("fetch_password = \"czNjcmV0\""), "{text}");
        assert!(!text.contains("s3cret") && !text.contains("list_password"));
        assert_eq!(
            s.context_tabs[0].password(TabCommand::Fetch),
            Some("s3cret")
        );
        assert!(!format!("{:?}", s.context_tabs[0]).contains("s3cret"));
        // Omitted, fetch_on_connect is on.
        let parsed =
            Settings::parse("[[context_tabs]]\nname = \"x\"\nlist_command = \"l\"\n").unwrap();
        assert!(parsed.context_tabs[0].fetch_on_connect);
        assert!(parsed.context_tabs[0].is_command());
        assert!(!s.context_tabs[1].is_command());
    }

    #[test]
    fn overview_settings_forms() {
        let s = Settings::parse("[overview]\nstyle = \"cards\"\nrange = 300\n").unwrap();
        assert_eq!(s.overview.style, OverviewStyle::Cards);
        assert_eq!(s.overview.range, MetricsRange::Last(300));
        assert_eq!(s.overview.node_role, NodeRole::Worker);
        let s = Settings::parse("[overview]\nrange = { start = 1, end = 2 }\n").unwrap();
        assert_eq!(s.overview.range, MetricsRange::Custom { start: 1, end: 2 });
        assert_eq!(Settings::default().overview.range, MetricsRange::Last(3600));
    }

    #[test]
    fn partial_file_keeps_defaults() {
        let s = Settings::parse("[layout]\ndock_height = 300\n").unwrap();
        assert!((s.layout.dock_height - 300.).abs() < f32::EPSILON);
        assert!((s.layout.sidebar_width - 220.).abs() < f32::EPSILON);
        assert!(s.double_shift);
        assert!(s.keymap.is_empty());
        assert!(s.read_only_contexts.is_empty());
        assert_eq!(s.pinned_contexts, Vec::<String>::new());
        assert_eq!(s.sections, Vec::<SidebarSection>::new());
        // Unknown keys (e.g. from a newer version) are ignored.
        assert!(Settings::parse("future = 1\n[layout]\nnew_thing = true\n").is_ok());
    }

    #[test]
    fn custom_hotbars_are_managed_by_name() {
        let mut s = Settings::default();
        assert!(s.add_hotbar(" Work "));
        assert!(!s.add_hotbar("Work"));
        assert!(!s.add_hotbar("  "));
        assert!(s.add_hotbar("Home"));
        assert!(!s.set_in_hotbar("Nope", "a", true));
        assert!(s.set_in_hotbar("Work", "a", true));
        assert!(!s.set_in_hotbar("Work", "a", true));
        assert!(s.set_in_hotbar("Work", "b", true));
        assert!(s.set_in_hotbar("Home", "a", true));
        assert!(s.in_hotbar("Work", "a") && !s.in_hotbar("Home", "b"));
        assert!(s.move_in_hotbar("Work", "b", "a"));
        assert_eq!(s.custom_hotbars[0].contexts, ["b", "a"]);
        assert!(!s.move_in_hotbar("Work", "b", "b"));
        s.active_hotbar = Some("Work".into());
        assert_eq!(s.active_custom_hotbar().unwrap().name, "Work");
        assert!(s.rename_hotbar("Work", "Job"));
        assert!(!s.rename_hotbar("Job", "Home"));
        assert_eq!(s.active_hotbar.as_deref(), Some("Job"));
        s.remove_from_hotbars("a");
        assert!(!s.in_hotbar("Job", "a") && !s.in_hotbar("Home", "a"));
        assert!(s.set_in_hotbar("Job", "a", true));
        assert!(s.set_in_hotbar("Job", "a", false));
        assert!(s.delete_hotbar("Job"));
        assert_eq!(s.active_hotbar, None);
        assert!(!s.delete_hotbar("Job"));
    }

    #[test]
    fn custom_hotbars_round_trip() {
        let mut s = Settings::default();
        s.add_hotbar("Work");
        s.set_in_hotbar("Work", "a", true);
        s.active_hotbar = Some("Work".into());
        let back = Settings::parse(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.custom_hotbars, s.custom_hotbars);
        assert_eq!(back.active_hotbar.as_deref(), Some("Work"));
        assert_eq!(
            Settings::default().custom_hotbars,
            Vec::<CustomHotbar>::new()
        );
    }

    #[test]
    fn malformed_file_is_not_overwritten() {
        let dir = tmp_dir("malformed");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE_NAME), "layout = [oops").unwrap();
        let s = AppSettings::load(Some(dir.clone()));
        assert!(s.load_error.is_some());
        assert_eq!(s.value, Settings::default());
        s.save().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(FILE_NAME)).unwrap(),
            "layout = [oops"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_then_load() {
        let dir = tmp_dir("save");
        let mut s = AppSettings::load(Some(dir.clone()));
        assert!(s.load_error.is_none());
        s.value.layout.dock_open = false;
        s.save().unwrap();
        let back = AppSettings::load(Some(dir.clone()));
        assert!(!back.value.layout.dock_open);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zoom_round_trips_and_clamps() {
        assert!((Settings::parse("").unwrap().zoom - 1.0).abs() < f32::EPSILON);
        let s = Settings::parse("zoom = 1.5\n[layout]\ndock_open = false\n").unwrap();
        assert!((s.zoom - 1.5).abs() < f32::EPSILON);
        let text = toml::to_string(&s).unwrap();
        assert!((Settings::parse(&text).unwrap().zoom - 1.5).abs() < f32::EPSILON);
        assert!((clamp_zoom(0.1) - ZOOM_RANGE.0).abs() < f32::EPSILON);
        assert!((clamp_zoom(9.0) - ZOOM_RANGE.1).abs() < f32::EPSILON);
        assert!((clamp_zoom(f32::NAN) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn theme_round_trips() {
        assert_eq!(Settings::parse("").unwrap().theme, ThemePref::Dark);
        for (text, pref) in [
            ("theme = \"light\"", ThemePref::Light),
            ("theme = \"system\"", ThemePref::System),
        ] {
            let s = Settings::parse(text).unwrap();
            assert_eq!(s.theme, pref);
            let text = toml::to_string(&s).unwrap();
            assert_eq!(Settings::parse(&text).unwrap().theme, pref);
        }
        assert!(Settings::parse("theme = \"pink\"").is_err());
    }

    #[test]
    fn accent_round_trips() {
        assert_eq!(Settings::parse("").unwrap().accent, AccentPref::Orange);
        for a in AccentPref::ALL {
            let s = Settings {
                accent: a,
                ..Settings::default()
            };
            let text = toml::to_string(&s).unwrap();
            assert_eq!(Settings::parse(&text).unwrap().accent, a);
        }
        let s = Settings::parse("accent = \"prussiangreen\"").unwrap();
        assert_eq!(s.accent, AccentPref::PrussianGreen);
        assert!(Settings::parse("accent = \"pink\"").is_err());
    }

    #[test]
    fn read_only_contexts() {
        let mut s = Settings::parse("read_only_contexts = [\"prod\"]\n").unwrap();
        assert!(s.is_read_only("prod"));
        assert!(!s.is_read_only("dev"));
        assert!(s.set_read_only("dev", true));
        assert!(!s.set_read_only("dev", true));
        assert!(s.set_read_only("prod", false));
        assert!(!s.is_read_only("prod"));
        assert!(s.is_read_only("dev"));
    }

    #[test]
    fn context_tab_and_avatars_round_trip() {
        let mut s = Settings {
            context_tab: Some("lab".into()),
            ..Settings::default()
        };
        let avatar = ContextAvatar {
            initials: Some("PR".into()),
            color: Some("#e06c6c".into()),
        };
        assert!(s.set_avatar("prod/eu", avatar.clone()));
        assert!(!s.set_avatar("prod/eu", avatar.clone()));
        let back = Settings::parse(&s.to_toml().unwrap()).unwrap();
        assert_eq!(back.context_tab.as_deref(), Some("lab"));
        assert_eq!(back.context_avatars.get("prod/eu"), Some(&avatar));
        assert!(s.set_avatar("prod/eu", ContextAvatar::default()));
        assert!(s.context_avatars.is_empty());
        assert!(!s.set_avatar("prod/eu", ContextAvatar::default()));
    }

    #[test]
    fn move_pinned_takes_the_target_slot() {
        let mut s = Settings::parse("pinned_contexts = [\"a\", \"b\", \"c\"]\n").unwrap();
        assert!(s.move_pinned("a", "c"));
        assert_eq!(s.pinned_contexts, ["b", "c", "a"]);
        assert!(s.move_pinned("a", "b"));
        assert_eq!(s.pinned_contexts, ["a", "b", "c"]);
        assert!(!s.move_pinned("a", "a"));
        assert!(!s.move_pinned("a", "gone"));
        assert!(!s.move_pinned("gone", "a"));
    }

    #[test]
    fn pinned_contexts() {
        let mut s = Settings::parse("pinned_contexts = [\"prod\", \"dev\"]\n").unwrap();
        assert!(s.is_pinned("prod"));
        assert!(!s.is_pinned("stage"));
        assert!(s.set_pinned("stage", true));
        assert!(!s.set_pinned("stage", true));
        assert_eq!(s.pinned_contexts, ["prod", "dev", "stage"]);
        assert!(s.set_pinned("prod", false));
        assert!(!s.set_pinned("prod", false));
        assert_eq!(s.pinned_contexts, ["dev", "stage"]);
    }

    #[test]
    fn context_sections_are_per_context() {
        let section = |name: &str| SidebarSection {
            name: name.into(),
            resources: Vec::new(),
        };
        let mut s = Settings {
            sections: vec![section("All")],
            ..Settings::default()
        };
        s.context_sections
            .insert("dev".into(), vec![section("Dev")]);
        let back = Settings::parse(&s.to_toml().unwrap()).unwrap();
        assert_eq!(back, s);
        let names =
            |ctx| -> Vec<String> { s.sections_for(ctx).into_iter().map(|x| x.name).collect() };
        assert_eq!(names(Some("dev")), ["All", "Dev"]);
        assert_eq!(names(Some("prod")), ["All"]);
        assert_eq!(names(None), ["All"]);
        assert!(Settings::default().context_sections.is_empty());
    }

    #[test]
    fn custom_namespaces_are_per_context() {
        let cns = |name: &str, label: &str| CustomNamespace {
            name: name.into(),
            label: label.into(),
            ..CustomNamespace::default()
        };
        let mut team = cns("Team", "team");
        team.resources = vec![ResourceMatcher {
            group: Some("*.cert-manager.io".into()),
            ..ResourceMatcher::default()
        }];
        let mut s = Settings {
            custom_namespaces: vec![team],
            ..Settings::default()
        };
        s.context_custom_namespaces
            .insert("dev".into(), vec![cns("App", "app.kubernetes.io/part-of")]);
        let text = s.to_toml().unwrap();
        assert!(text.contains("[[custom_namespaces]]"), "{text}");
        let back = Settings::parse(&text).unwrap();
        assert_eq!(back, s);
        let names = |ctx| -> Vec<String> {
            s.custom_namespaces_for(ctx)
                .into_iter()
                .map(|x| x.name)
                .collect()
        };
        assert_eq!(names(Some("dev")), ["Team", "App"]);
        assert_eq!(names(Some("prod")), ["Team"]);
        let empty = Settings::default().to_toml().unwrap();
        assert!(!empty.contains("custom_namespaces"), "{empty}");
    }

    #[test]
    fn sections_inline_form() {
        let s = Settings::parse(
            "[[sections]]\nname = \"Istio\"\nresources = [{ group = \"*.istio.io\" }, { kind = \"Foo\" }]\n",
        )
        .unwrap();
        assert_eq!(s.sections.len(), 1);
        assert_eq!(s.sections[0].name, "Istio");
        assert_eq!(
            s.sections[0].resources[0].group.as_deref(),
            Some("*.istio.io")
        );
        assert_eq!(s.sections[0].resources[1].group, None);
        assert_eq!(s.sections[0].resources[1].kind.as_deref(), Some("Foo"));
        // A bad regex is kept as written, not a parse error.
        assert!(
            Settings::parse("[[sections]]\nname = \"x\"\nresources = [{ kind = \"/(/\" }]\n")
                .is_ok()
        );
    }

    #[test]
    fn implausible_geometry_is_ignored() {
        let min = size(px(900.), px(600.));
        let g = WindowGeometry {
            x: 0.,
            y: 0.,
            width: 0.,
            height: 0.,
            maximized: false,
        };
        assert!(g.to_bounds(min).is_none());
        let g = WindowGeometry {
            width: 1000.,
            height: 700.,
            ..g
        };
        assert!(g.to_bounds(min).is_some());
    }
}
