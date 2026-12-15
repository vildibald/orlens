//! App-wide actions and their key bindings: JetBrains-like defaults,
//! overridden by `[keymap]` in settings.toml (applied at startup), plus the
//! double-Shift gesture for Search Everywhere.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::settings::Settings;

// The `actions!` macro derives `PartialEq` only.
#[allow(clippy::derive_partial_eq_without_eq)]
mod actions {
    gpui_kit::actions!(
        orlens,
        [
            SearchEverywhere,
            GotoKind,
            GotoObject,
            FindAction,
            ToggleDock,
            MoveTabToOtherPane,
            NextDockTab,
            PrevDockTab,
            CloseDockTab,
            FocusOtherPane,
            FocusFilter,
            OpenSettings,
            OpenSettingsFile,
            ReloadSettings,
            ToggleReadOnly,
            ShowContexts,
            SplitRight,
            CloseSplit,
            TogglePinned,
            EditSidebarSections,
            ZoomIn,
            ZoomOut,
            ZoomReset
        ]
    );
}
pub use actions::*;

/// Key context of the app shell's root element.
pub const ROOT_CONTEXT: &str = "orlens";
/// Where shortcuts that a shell needs too (e.g. ctrl-n) apply: anywhere
/// but a focused terminal.
const OUTSIDE_TERMINAL: &str = "orlens && !Terminal";

/// An action users can bind and find in the palette.
pub struct ActionInfo {
    /// Its name in settings.toml.
    pub name: &'static str,
    /// Its label in the palette.
    pub label: &'static str,
    /// Bound everywhere, terminals included (as `JetBrains` IDEs bind Find
    /// Action).
    global: bool,
    pub build: fn() -> Box<dyn Action>,
}

macro_rules! info {
    ($action:ident, $label:literal, $global:literal) => {
        ActionInfo {
            name: stringify!($action),
            label: $label,
            global: $global,
            build: || Box::new($action),
        }
    };
}

pub const ACTIONS: &[ActionInfo] = &[
    info!(SearchEverywhere, "Search Everywhere", true),
    info!(GotoKind, "Go to Resource Kind…", false),
    info!(GotoObject, "Go to Object…", false),
    info!(FindAction, "Find Action…", true),
    info!(ToggleDock, "Show/Hide Dock", false),
    info!(MoveTabToOtherPane, "Move Dock Tab to Other Pane", false),
    info!(NextDockTab, "Next Dock Tab", false),
    info!(PrevDockTab, "Previous Dock Tab", false),
    info!(CloseDockTab, "Close Dock Tab", false),
    info!(FocusOtherPane, "Focus Other Dock Pane", false),
    info!(FocusFilter, "Filter Resources", false),
    info!(OpenSettings, "Settings…", true),
    info!(OpenSettingsFile, "Open Settings File", true),
    info!(ReloadSettings, "Reload Settings", true),
    info!(
        ToggleReadOnly,
        "Toggle Read-Only for Current Context", false
    ),
    info!(ShowContexts, "Show All Contexts", false),
    info!(SplitRight, "Open Split View", false),
    info!(CloseSplit, "Close This Split Pane", false),
    info!(TogglePinned, "Pin/Unpin Current Context", false),
    info!(EditSidebarSections, "Edit Sidebar Sections…", false),
    info!(ZoomIn, "Zoom In", true),
    info!(ZoomOut, "Zoom Out", true),
    info!(ZoomReset, "Reset Zoom", true),
];

pub fn find(name: &str) -> Option<&'static ActionInfo> {
    ACTIONS.iter().find(|a| a.name == name)
}

/// Default bindings, `JetBrains` style: (keystrokes, action name).
#[cfg(target_os = "macos")]
const DEFAULTS: &[(&str, &str)] = &[
    ("cmd-shift-a", "FindAction"),
    ("cmd-o", "GotoKind"),
    ("cmd-shift-o", "GotoObject"),
    ("alt-f12", "ToggleDock"),
    ("cmd-shift-]", "NextDockTab"),
    ("cmd-shift-[", "PrevDockTab"),
    ("cmd-w", "CloseDockTab"),
    ("cmd-f", "FocusFilter"),
    ("cmd-,", "OpenSettings"),
    ("cmd-=", "ZoomIn"),
    ("cmd-+", "ZoomIn"),
    ("cmd--", "ZoomOut"),
    ("cmd-0", "ZoomReset"),
    ("cmd-\\", "SplitRight"),
];
#[cfg(not(target_os = "macos"))]
const DEFAULTS: &[(&str, &str)] = &[
    ("ctrl-shift-a", "FindAction"),
    ("ctrl-n", "GotoKind"),
    ("ctrl-shift-n", "GotoObject"),
    ("alt-f12", "ToggleDock"),
    ("alt-right", "NextDockTab"),
    ("alt-left", "PrevDockTab"),
    ("ctrl-f4", "CloseDockTab"),
    ("ctrl-f", "FocusFilter"),
    ("ctrl-alt-s", "OpenSettings"),
    ("ctrl-=", "ZoomIn"),
    ("ctrl-+", "ZoomIn"),
    ("ctrl--", "ZoomOut"),
    ("ctrl-0", "ZoomReset"),
    ("ctrl-\\", "SplitRight"),
];

/// The defaults with `overrides` applied: an action name rebinds the
/// keystrokes, an empty one removes them. Unknown names are reported and
/// skipped. Sorted by keystrokes.
pub fn resolve(
    overrides: &BTreeMap<String, String>,
) -> (Vec<(String, &'static ActionInfo)>, Vec<String>) {
    let mut map: BTreeMap<String, &'static ActionInfo> = DEFAULTS
        .iter()
        .filter_map(|(keys, name)| Some(((*keys).to_owned(), find(name)?)))
        .collect();
    let mut errors = Vec::new();
    for (keys, name) in overrides {
        let keys = keys.trim().to_owned();
        let name = name.trim();
        if name.is_empty() {
            map.remove(&keys);
        } else if let Some(info) = find(name) {
            map.insert(keys, info);
        } else {
            errors.push(format!("\"{keys}\": unknown action \"{name}\""));
        }
    }
    (map.into_iter().collect(), errors)
}

/// Problems with the `[keymap]` table, reported once the window is up.
#[derive(Default)]
pub struct KeymapErrors(pub Vec<String>);

impl Global for KeymapErrors {}

/// The bindings in effect: (keystrokes, action name).
#[derive(Default)]
struct ActiveBindings(Vec<(String, &'static str)>);

impl Global for ActiveBindings {}

/// How `action` is invoked from the keyboard (e.g. `Ctrl+Shift+A`), for
/// the palette.
pub fn hint(action: &str, settings: &Settings, cx: &App) -> Option<String> {
    if action == "SearchEverywhere" && settings.double_shift {
        return Some("Shift Shift".to_owned());
    }
    let bindings = cx.try_global::<ActiveBindings>()?;
    let (keys, _) = bindings.0.iter().find(|(_, name)| *name == action)?;
    Some(format_keys(keys))
}

/// `ctrl-shift-a` → `Ctrl+Shift+A`; strokes of a sequence are spaced.
pub fn format_keys(keys: &str) -> String {
    keys.split_whitespace()
        .map(|stroke| {
            // A trailing `-` is the minus key itself (`ctrl--`).
            let (mods, minus) = match stroke.strip_suffix("--") {
                Some(rest) => (rest, true),
                None if stroke == "-" => ("", true),
                None => (stroke, false),
            };
            mods.split('-')
                .filter(|part| !part.is_empty())
                .chain(minus.then_some("-"))
                .map(|part| {
                    let mut c = part.chars();
                    c.next()
                        .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
                })
                .collect::<Vec<_>>()
                .join("+")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Bind the default and user keymaps.
pub fn init(settings: &Settings, cx: &mut App) {
    let (bindings, mut errors) = resolve(&settings.keymap);
    let parse = |p: &str| KeyBindingContextPredicate::parse(p).ok().map(Rc::new);
    let (global, outside) = (parse(ROOT_CONTEXT), parse(OUTSIDE_TERMINAL));
    let mut loaded = Vec::with_capacity(bindings.len());
    let mut active = Vec::with_capacity(bindings.len());
    for (keys, info) in bindings {
        let context = if info.global { &global } else { &outside };
        match KeyBinding::load(&keys, (info.build)(), context.clone(), false, None, cx) {
            Ok(b) => {
                loaded.push(b);
                active.push((keys, info.name));
            }
            Err(e) => errors.push(format!("\"{keys}\": {e}")),
        }
    }
    cx.bind_keys(loaded);
    cx.set_global(ActiveBindings(active));
    cx.set_global(KeymapErrors(errors));
}

/// How soon a second Shift tap must follow the first.
const DOUBLE_TAP: Duration = Duration::from_millis(350);

/// Recognizes a double tap of Shift alone: two press-and-releases with no
/// other key or modifier in between.
#[derive(Default)]
pub struct DoubleShift {
    /// Shift is down, and nothing else was pressed since.
    clean_press: bool,
    /// When the last clean tap ended.
    last_tap: Option<Instant>,
}

impl DoubleShift {
    /// The modifiers changed to `m`; true when this completes a double tap.
    pub fn modifiers(&mut self, m: Modifiers, now: Instant) -> bool {
        let shift_only = m.shift && !(m.control || m.alt || m.platform || m.function);
        if shift_only {
            self.clean_press = true;
            return false;
        }
        if m.modified() {
            // Another modifier joined: not a tap.
            self.reset();
            return false;
        }
        // All released.
        if !std::mem::take(&mut self.clean_press) {
            return false;
        }
        match self.last_tap.take() {
            Some(t) if now.duration_since(t) <= DOUBLE_TAP => true,
            _ => {
                self.last_tap = Some(now);
                false
            }
        }
    }

    /// A key was pressed: whatever Shift was doing, it was not a tap.
    pub const fn reset(&mut self) {
        self.clean_press = false;
        self.last_tap = None;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use gpui_kit::Modifiers;

    use super::{DEFAULTS, DoubleShift, find, format_keys, resolve};

    fn shift() -> Modifiers {
        Modifiers::shift()
    }

    #[test]
    fn overrides_rebind_and_unbind() {
        let defaults = resolve(&BTreeMap::new()).0;
        let (first_keys, first) = &defaults[0];
        let mut o = BTreeMap::new();
        o.insert(first_keys.clone(), String::new());
        o.insert("ctrl-k".into(), "FindAction".into());
        o.insert("ctrl-j".into(), "NoSuchThing".into());
        let (b, errors) = resolve(&o);
        assert!(!b.iter().any(|(k, _)| k == first_keys));
        assert!(
            b.iter()
                .any(|(k, a)| k == "ctrl-k" && a.name == "FindAction")
        );
        assert_eq!(b.len(), defaults.len());
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("NoSuchThing"));
        assert!(find(first.name).is_some());
    }

    #[test]
    fn key_hints() {
        assert_eq!(format_keys("ctrl-shift-a"), "Ctrl+Shift+A");
        assert_eq!(format_keys("alt-f12"), "Alt+F12");
        assert_eq!(format_keys("ctrl-k ctrl-s"), "Ctrl+K Ctrl+S");
        assert_eq!(format_keys("ctrl--"), "Ctrl+-");
        assert_eq!(format_keys("cmd-+"), "Cmd++");
        assert_eq!(format_keys("ctrl-0"), "Ctrl+0");
    }

    #[test]
    fn every_default_names_an_action() {
        for (keys, name) in DEFAULTS {
            assert!(find(name).is_some(), "{keys} → {name}");
            assert!(gpui_kit::Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }

    #[test]
    fn zoom_is_bound_by_default() {
        let bound = resolve(&BTreeMap::new()).0;
        for name in ["ZoomIn", "ZoomOut", "ZoomReset"] {
            assert!(bound.iter().any(|(_, a)| a.name == name), "{name}");
        }
    }

    #[test]
    fn double_shift() {
        let mut d = DoubleShift::default();
        let t0 = Instant::now();
        let none = Modifiers::none();
        assert!(!d.modifiers(shift(), t0));
        assert!(!d.modifiers(none, t0));
        assert!(!d.modifiers(shift(), t0 + Duration::from_millis(100)));
        assert!(d.modifiers(none, t0 + Duration::from_millis(150)));
        // Too slow.
        assert!(!d.modifiers(shift(), t0));
        assert!(!d.modifiers(none, t0));
        assert!(!d.modifiers(shift(), t0 + Duration::from_secs(1)));
        assert!(!d.modifiers(none, t0 + Duration::from_secs(1)));
        d.reset();
        // Typing a capital letter in between.
        assert!(!d.modifiers(shift(), t0));
        assert!(!d.modifiers(none, t0));
        d.modifiers(shift(), t0);
        d.reset();
        assert!(!d.modifiers(none, t0));
        // Shift+Ctrl is not a tap.
        assert!(!d.modifiers(shift(), t0));
        assert!(!d.modifiers(none, t0));
        assert!(!d.modifiers(Modifiers::control_shift(), t0));
        assert!(!d.modifiers(none, t0));
    }
}
