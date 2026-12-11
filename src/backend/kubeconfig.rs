//! Kubeconfig loading (`KUBECONFIG` merge or `~/.kube/config`, plus files,
//! folders or YAML the user loads) and exec-plugin
//! preparation for GUI launches, where `PATH` is often minimal.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context as _, Result};
use kube::config::{ExecConfig, Kubeconfig, KubeconfigError};

use super::path_pattern;
use super::trust::{self, Gates, Origin, SourceRef};

/// What the UI needs to know about one kubeconfig context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextInfo {
    pub name: String,
    pub cluster: String,
    pub user: Option<String>,
    pub namespace: Option<String>,
    pub server: Option<String>,
    /// Exec auth plugin command as written in the kubeconfig.
    pub exec_command: Option<String>,
    /// The cluster sets `insecure-skip-tls-verify: true`: kube does not
    /// check the API server's certificate.
    pub insecure_tls: bool,
    /// The context tab it came from, if any (else a loaded source or the
    /// default kubeconfig).
    pub tab: Option<TabOrigin>,
}

/// Contexts a tab of the contexts window adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabSource {
    /// The tab's name.
    pub tab: String,
    pub kind: TabSourceKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabSourceKind {
    /// Every kubeconfig file directly inside a folder; or, for a path with
    /// wildcards or regexes (see [`path_pattern`]), every file it matches
    /// and every kubeconfig file directly inside each folder it matches.
    Folder(PathBuf),
    /// A kubeconfig fetched for one item of the tab's list. Its names are
    /// scoped to the item (see [`scope_kubeconfig`]) so that items' users
    /// and clusters never shadow each other.
    Fetched { item: String, path: PathBuf },
}

impl TabSource {
    fn describe(&self) -> String {
        match &self.kind {
            TabSourceKind::Folder(p) if is_tab_pattern(p) => {
                format!("tab {}: paths {}", self.tab, p.display())
            }
            TabSourceKind::Folder(p) => format!("tab {}: folder {}", self.tab, p.display()),
            TabSourceKind::Fetched { item, path } => {
                format!("tab {}: {item} ({})", self.tab, path.display())
            }
        }
    }
}

/// Where a context of a tab is defined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabOrigin {
    pub tab: String,
    /// The kubeconfig file that defines it.
    pub file: PathBuf,
    /// The list item it was fetched for; `None` in a folder tab.
    pub item: Option<String>,
}

pub struct LoadedKubeconfig {
    /// Merged kubeconfig with exec commands resolved; feed to `Config::from_custom_kubeconfig`.
    pub raw: Kubeconfig,
    /// In kubeconfig order.
    pub contexts: Vec<ContextInfo>,
    pub current: Option<String>,
    /// Sources that could not be loaded and were skipped.
    pub warnings: Vec<String>,
    /// Users whose auth runs a program, with where each was defined.
    pub gates: Gates,
}

/// A kubeconfig the user loaded on top of the default one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// One kubeconfig file.
    File(PathBuf),
    /// Every kubeconfig file directly inside a folder (not recursive).
    Folder(PathBuf),
    /// Pasted YAML; may hold several documents. Kept in memory only when
    /// there is no store to save it to.
    Raw(String),
}

/// Read and merge the default kubeconfig (`KUBECONFIG` or `~/.kube/config`),
/// `extra`, the kubeconfigs in `pasted_dir`, then `tabs`, and prepare exec
/// plugins. Earlier entries win on name clashes. Blocking (file IO); run off
/// the async workers.
///
/// Nothing here is fatal: a missing default kubeconfig is fine, and a source
/// that fails to load is skipped with a warning, so one moved file cannot
/// hide every other context.
///
/// `current` comes from the default kubeconfig only (its `current-context`,
/// else its first context): loaded sources never pick a context by themselves.
pub fn load(extra: &[Source], tabs: &[TabSource], pasted_dir: Option<&Path>) -> LoadedKubeconfig {
    assemble(Kubeconfig::read(), extra, tabs, pasted_dir)
}

/// [`load`] without the default kubeconfig, so tests never see the
/// developer's own clusters.
#[cfg(test)]
pub fn load_isolated(
    extra: &[Source],
    tabs: &[TabSource],
    pasted_dir: Option<&Path>,
) -> LoadedKubeconfig {
    assemble(Err(KubeconfigError::FindPath), extra, tabs, pasted_dir)
}

fn assemble(
    default: Result<Kubeconfig, KubeconfigError>,
    extra: &[Source],
    tabs: &[TabSource],
    pasted_dir: Option<&Path>,
) -> LoadedKubeconfig {
    let mut warnings = Vec::new();
    let default = match default {
        Ok(kc) => Some(kc),
        Err(KubeconfigError::FindPath) => None,
        // No ~/.kube/config (e.g. no Docker Desktop) is not worth a warning.
        Err(e) if is_not_found(&e) => None,
        Err(e) => {
            warnings.push(format!(
                "{:#}",
                anyhow::Error::new(e).context("default kubeconfig")
            ));
            None
        }
    };
    let current = default.as_ref().and_then(|kc| {
        kc.current_context
            .clone()
            .filter(|c| kc.contexts.iter().any(|n| &n.name == c))
            .or_else(|| kc.contexts.first().map(|n| n.name.clone()))
    });
    let mut raw = default.unwrap_or_default();
    let (mut gates, mut seen) = (Gates::new(), HashSet::new());
    trust::note(&mut gates, &mut seen, &raw, &Origin::Default);
    for src in extra {
        match read_parts(src).and_then(|(kc, parts)| Ok((merge(&raw, kc, &src.describe())?, parts)))
        {
            Ok((merged, parts)) => {
                raw = merged;
                for (kc, origin) in &parts {
                    trust::note(&mut gates, &mut seen, kc, origin);
                }
            }
            // A folder that is gone or empty (e.g. a synced ~/.kube without
            // a config yet) just adds nothing.
            Err(e) if is_empty_folder(&e) => {}
            Err(e) => warnings.push(format!("{e:#}")),
        }
    }
    // The store folder may be missing or empty; its files are not reported.
    if let Some((kc, files)) = pasted_dir.and_then(|d| read_folder_parts(d).ok())
        && let Ok(merged) = merge(&raw, kc, "pasted kubeconfigs")
    {
        raw = merged;
        for (file, kc) in &files {
            let origin = Origin::File {
                file: file.clone(),
                source: SourceRef::Pasted(file.clone()),
            };
            trust::note(&mut gates, &mut seen, kc, &origin);
        }
    }
    let mut origins: HashMap<String, TabOrigin> = HashMap::new();
    for t in tabs {
        match read_tab_parts(t) {
            Ok((mut kc, mut parts)) => {
                let before = rename_clashes(&raw, &mut kc, &mut parts, &t.tab);
                for c in kc.contexts.iter().filter(|c| before.contains(&c.name)) {
                    warnings.push(format!(
                        "{}: context {} is already loaded from elsewhere; skipped",
                        t.describe(),
                        c.name
                    ));
                }
                match merge(&raw, kc, &t.describe()) {
                    Ok(merged) => raw = merged,
                    Err(e) => {
                        warnings.push(format!("{e:#}"));
                        continue;
                    }
                }
                for (kc, origin) in &parts {
                    trust::note(&mut gates, &mut seen, kc, origin);
                    let Origin::File { file, .. } = origin else {
                        continue;
                    };
                    for c in kc.contexts.iter().filter(|c| !before.contains(&c.name)) {
                        origins.entry(c.name.clone()).or_insert_with(|| TabOrigin {
                            tab: t.tab.clone(),
                            file: file.clone(),
                            item: match &t.kind {
                                TabSourceKind::Fetched { item, .. } => Some(item.clone()),
                                TabSourceKind::Folder(_) => None,
                            },
                        });
                    }
                }
            }
            Err(e) if is_empty_folder(&e) => {}
            Err(e) => warnings.push(format!("{e:#}")),
        }
    }
    let mut contexts = context_infos(&raw);
    for c in &mut contexts {
        c.tab = origins.remove(&c.name);
    }
    warnings.extend(prepare_exec(&mut raw, search_path()));
    trust::resolve(&mut gates, &raw);
    LoadedKubeconfig {
        raw,
        contexts,
        current,
        warnings,
        gates,
    }
}

fn merge(base: &Kubeconfig, next: Kubeconfig, what: &str) -> Result<Kubeconfig> {
    base.clone()
        .merge(next)
        .with_context(|| format!("merging {what}"))
}

impl Source {
    /// Short human description for errors.
    pub fn describe(&self) -> String {
        match self {
            Self::File(p) => format!("kubeconfig {}", p.display()),
            Self::Folder(p) => format!("folder {}", p.display()),
            Self::Raw(_) => "pasted kubeconfig".to_owned(),
        }
    }
}

/// Read one source; fails if it holds no contexts.
///
/// # Errors
/// If the source cannot be read or parsed, or has no contexts.
pub fn read_source(src: &Source) -> Result<Kubeconfig> {
    read_parts(src).map(|(kc, _)| kc)
}

/// Kubeconfigs read from one source and where each came from.
type Parts = Vec<(Kubeconfig, Origin)>;

/// [`read_source`], with the kubeconfig each of its files contributed.
fn read_parts(src: &Source) -> Result<(Kubeconfig, Parts)> {
    let file = |p: &PathBuf| Origin::File {
        file: p.clone(),
        source: SourceRef::File(p.clone()),
    };
    let res: Result<(Kubeconfig, Parts)> = match src {
        Source::File(p) => Kubeconfig::read_from(p)
            .map(|kc| (kc.clone(), vec![(kc, file(p))]))
            .map_err(Into::into),
        Source::Raw(text) => Kubeconfig::from_yaml(text)
            .map(|kc| (kc.clone(), vec![(kc, Origin::Raw { hash: hash(text) })]))
            .map_err(Into::into),
        Source::Folder(dir) => read_folder_parts(dir).map(|(kc, files)| {
            let parts = files
                .into_iter()
                .map(|(f, kc)| {
                    let origin = Origin::File {
                        file: f,
                        source: SourceRef::Folder(dir.clone()),
                    };
                    (kc, origin)
                })
                .collect();
            (kc, parts)
        }),
    };
    let (kc, parts) = res.with_context(|| src.describe())?;
    anyhow::ensure!(!kc.contexts.is_empty(), "no contexts in {}", src.describe());
    Ok((kc, parts))
}

/// Whether a folder tab's `path` is a pattern to resolve: it has
/// wildcards or regexes, and does not name an existing folder or file (so
/// that a folder named `kube[old]` still loads as one).
fn is_tab_pattern(path: &Path) -> bool {
    path_pattern::is_pattern(path) && !path.exists()
}

/// Read one tab source: a folder as [`Source::Folder`] does (or each path a
/// pattern matches, see [`read_pattern_parts`]), or a fetched kubeconfig
/// with its names scoped to its item.
fn read_tab_parts(t: &TabSource) -> Result<(Kubeconfig, Parts)> {
    match &t.kind {
        TabSourceKind::Folder(pattern) if is_tab_pattern(pattern) => {
            read_pattern_parts(pattern).with_context(|| t.describe())
        }
        TabSourceKind::Folder(dir) => read_parts(&Source::Folder(dir.clone())),
        TabSourceKind::Fetched { item, path } => {
            let kc = Kubeconfig::read_from(path)
                .map(|kc| scope_kubeconfig(kc, item))
                .with_context(|| t.describe())?;
            anyhow::ensure!(!kc.contexts.is_empty(), "no contexts in {}", t.describe());
            let origin = Origin::File {
                file: path.clone(),
                source: SourceRef::File(path.clone()),
            };
            Ok((kc.clone(), vec![(kc, origin)]))
        }
    }
}

/// Merge the kubeconfigs `pattern` matches, in path order: each matched
/// file, and every kubeconfig file directly inside each matched folder
/// (as [`Source::Folder`] reads it). Files that are not kubeconfigs, hold
/// no contexts, or do not merge are skipped.
///
/// # Errors
/// [`EmptyFolder`] if nothing with contexts matches; else if a `re:`
/// component of `pattern` is not a valid regex.
fn read_pattern_parts(pattern: &Path) -> Result<(Kubeconfig, Parts)> {
    let mut merged: Option<Kubeconfig> = None;
    let mut parts = Parts::new();
    for path in path_pattern::resolve(pattern)? {
        let found: Parts = if path.is_dir() {
            let Ok((_, files)) = read_folder_parts(&path) else {
                continue;
            };
            files
                .into_iter()
                .map(|(file, kc)| {
                    let source = SourceRef::Folder(path.clone());
                    (kc, Origin::File { file, source })
                })
                .collect()
        } else {
            match Kubeconfig::read_from(&path) {
                Ok(kc) if !kc.contexts.is_empty() => {
                    let source = SourceRef::File(path.clone());
                    vec![(kc, Origin::File { file: path, source })]
                }
                _ => continue,
            }
        };
        for (kc, origin) in found {
            let next = match &merged {
                None => kc.clone(),
                Some(m) => match m.clone().merge(kc.clone()) {
                    Ok(n) => n,
                    Err(_) => continue,
                },
            };
            merged = Some(next);
            parts.push((kc, origin));
        }
    }
    merged
        .map(|kc| (kc, parts))
        .ok_or_else(|| EmptyFolder.into())
}

/// Rename the contexts of tab `tab`'s `kc` (and its `parts`) that `raw`
/// already has to `tab/name`, so that a context also loaded from elsewhere
/// (a pasted copy of the same kubeconfig, say) is still listed in its tab.
/// Returns the contexts `raw` has.
fn rename_clashes(
    raw: &Kubeconfig,
    kc: &mut Kubeconfig,
    parts: &mut Parts,
    tab: &str,
) -> HashSet<String> {
    let taken: HashSet<String> = raw.contexts.iter().map(|c| c.name.clone()).collect();
    for kc in std::iter::once(kc).chain(parts.iter_mut().map(|(kc, _)| kc)) {
        rename_clashes_in(kc, tab, &taken);
    }
    taken
}

fn rename_clashes_in(kc: &mut Kubeconfig, tab: &str, taken: &HashSet<String>) {
    for c in &mut kc.contexts {
        if taken.contains(&c.name) {
            let renamed = tab_qualified(tab, &c.name);
            if kc.current_context.as_ref() == Some(&c.name) {
                kc.current_context = Some(renamed.clone());
            }
            c.name = renamed;
        }
    }
}

/// The name of tab `tab`'s context `name` when another source has `name`.
pub fn tab_qualified(tab: &str, name: &str) -> String {
    format!("{tab}/{name}")
}

/// `kc` with its names scoped to `item`, so kubeconfigs fetched for
/// different items can be merged: users and clusters become `item/name`;
/// a context keeps its name if it contains `item`, else becomes `item`
/// (when it is the only one) or `item/name`.
pub fn scope_kubeconfig(mut kc: Kubeconfig, item: &str) -> Kubeconfig {
    let scoped = |n: &str| format!("{item}/{n}");
    let single = kc.contexts.len() == 1;
    let context_name = |n: &str| {
        if n.contains(item) {
            n.to_owned()
        } else if single {
            item.to_owned()
        } else {
            scoped(n)
        }
    };
    for c in &mut kc.clusters {
        c.name = scoped(&c.name);
    }
    for a in &mut kc.auth_infos {
        a.name = scoped(&a.name);
    }
    kc.current_context = kc.current_context.as_deref().map(context_name);
    for c in &mut kc.contexts {
        c.name = context_name(&c.name);
        if let Some(ctx) = c.context.as_mut() {
            ctx.cluster = scoped(&ctx.cluster);
            ctx.user = ctx.user.as_deref().map(scoped);
        }
    }
    kc
}

/// Identifies pasted text within this run.
fn hash(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Regular, non-hidden files directly in `dir`, sorted by name.
///
/// # Errors
/// If `dir` cannot be listed.
pub fn folder_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'))
        })
        .collect();
    files.sort();
    Ok(files)
}

/// A folder source with nothing to load: it is missing or holds no
/// kubeconfig with contexts.
#[derive(Debug)]
pub struct EmptyFolder;

impl std::fmt::Display for EmptyFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no kubeconfig files with contexts found")
    }
}

impl std::error::Error for EmptyFolder {}

/// Whether `e` comes from a folder source with nothing to load.
pub fn is_empty_folder(e: &anyhow::Error) -> bool {
    e.chain().any(<dyn std::error::Error>::is::<EmptyFolder>)
}

/// Whether `e` is, or is caused by, a file that does not exist.
fn is_not_found(e: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(e), |e| e.source()).any(|e| {
        e.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Merge every parseable kubeconfig directly in `dir`, in file-name order.
/// Hidden files and files that are not kubeconfigs are skipped. Returns the
/// merged kubeconfig and each file that went into it.
fn read_folder_parts(dir: &Path) -> Result<(Kubeconfig, Vec<(PathBuf, Kubeconfig)>)> {
    let files = match folder_files(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(EmptyFolder.into()),
        res => res?,
    };
    let mut merged: Option<Kubeconfig> = None;
    let mut parts = Vec::new();
    for (f, kc) in files
        .iter()
        .filter_map(|f| Kubeconfig::read_from(f).ok().map(|kc| (f, kc)))
        .filter(|(_, kc)| !kc.contexts.is_empty())
    {
        let next = match &merged {
            None => kc.clone(),
            // A file that does not merge (kind/apiVersion mismatch) is skipped too.
            Some(m) => match m.clone().merge(kc.clone()) {
                Ok(n) => n,
                Err(_) => continue,
            },
        };
        merged = Some(next);
        parts.push((f.clone(), kc));
    }
    merged
        .map(|kc| (kc, parts))
        .ok_or_else(|| EmptyFolder.into())
}

fn context_infos(kc: &Kubeconfig) -> Vec<ContextInfo> {
    kc.contexts
        .iter()
        .map(|nc| {
            let ctx = nc.context.as_ref();
            let cluster = ctx.map_or_default(|c| c.cluster.clone());
            let user = ctx.and_then(|c| c.user.clone());
            let entry = kc
                .clusters
                .iter()
                .find(|c| c.name == cluster)
                .and_then(|c| c.cluster.as_ref());
            let server = entry.and_then(|c| c.server.clone());
            // kube's own default when the key is absent.
            let insecure_tls = entry.is_some_and(|c| c.insecure_skip_tls_verify.unwrap_or(false));
            let exec_command = user.as_ref().and_then(|u| {
                kc.auth_infos
                    .iter()
                    .find(|a| &a.name == u)
                    .and_then(|a| a.auth_info.as_ref())
                    .and_then(|a| a.exec.as_ref())
                    .and_then(|e| e.command.clone())
            });
            ContextInfo {
                name: nc.name.clone(),
                namespace: ctx.and_then(|c| c.namespace.clone()),
                cluster,
                user,
                server,
                exec_command,
                insecure_tls,
                tab: None,
            }
        })
        .collect()
}

/// Resolve bare exec commands against `path` and pass `path` on as the
/// plugin's `PATH`, so plugins work when the app was started from a launcher.
///
/// Returns a warning for each auth program (exec command or gcp
/// `cmd-path`) that other users could replace. Nothing is blocked: the
/// warning tells the user to pin an absolute path somewhere safe.
fn prepare_exec(kc: &mut Kubeconfig, path: &[PathBuf]) -> Vec<String> {
    let joined = std::env::join_paths(path).ok();
    let (mut warnings, mut warned) = (Vec::new(), HashSet::new());
    for a in &mut kc.auth_infos {
        let Some(info) = a.auth_info.as_mut() else {
            continue;
        };
        if let Some(exec) = info.exec.as_mut() {
            prepare_one(exec, path, joined.as_ref());
        }
        let Some(run) = trust::auth_run(Some(info)) else {
            continue;
        };
        let program = if is_bare(&run.command) {
            which(&run.command, path)
        } else {
            Some(PathBuf::from(&run.command))
        };
        if let Some(program) = program
            && let Some(why) = risk(&program)
            && warned.insert(program.clone())
        {
            warnings.push(format!(
                "auth program of kubeconfig user `{}` is {}, but {why}, so other users can \
                 replace it — set an absolute `command:` in a folder only you can write",
                a.name,
                program.display()
            ));
        }
    }
    warnings
}

/// Why other users could replace the program at `p`, if they could: it, or
/// the folder holding it (or holding its symlink target), is writable by
/// others or owned by someone other than the current user or root.
#[cfg(unix)]
fn risk(p: &Path) -> Option<String> {
    let file = std::fs::metadata(p).ok()?;
    if let Some(why) = foreign(&file, false) {
        return Some(format!("it {why}"));
    }
    let mut dirs: Vec<PathBuf> = p.parent().map(Path::to_path_buf).into_iter().collect();
    if let Some(dir) = std::fs::canonicalize(p)
        .ok()
        .and_then(|c| c.parent().map(Path::to_path_buf))
        && !dirs.contains(&dir)
    {
        dirs.push(dir);
    }
    dirs.iter().find_map(|d| {
        let m = std::fs::metadata(d).ok()?;
        foreign(&m, true).map(|why| format!("its folder {} {why}", d.display()))
    })
}

#[cfg(not(unix))]
fn risk(_: &Path) -> Option<String> {
    None
}

/// Whether someone other than the current user (or root) could change the
/// file or folder `m` describes. A world- or group-writable folder with the
/// sticky bit (like `/tmp`) is fine: others cannot replace files they do not
/// own there. Group write by the user's own group is fine too.
#[cfg(unix)]
fn foreign(m: &std::fs::Metadata, dir: bool) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt as _;
    let uid = rustix::process::geteuid().as_raw();
    let gid = rustix::process::getegid().as_raw();
    let sticky = dir && m.mode() & 0o1000 != 0;
    if m.uid() != uid && m.uid() != 0 {
        Some("is owned by another user")
    } else if m.mode() & 0o002 != 0 && !sticky {
        Some("is world-writable")
    } else if m.mode() & 0o020 != 0 && m.gid() != gid && !sticky {
        Some("is writable by its group")
    } else {
        None
    }
}

fn prepare_one(exec: &mut ExecConfig, path: &[PathBuf], joined: Option<&OsString>) {
    if let Some(cmd) = &exec.command
        && is_bare(cmd)
        && let Some(found) = which(cmd, path)
    {
        exec.command = Some(found.to_string_lossy().into_owned());
    }
    let Some(joined) = joined.and_then(|j| j.to_str()) else {
        return;
    };
    let env = exec.env.get_or_insert_with(Vec::new);
    if !env
        .iter()
        .any(|e| e.get("name").is_some_and(|n| n == "PATH"))
    {
        env.push(HashMap::from([
            ("name".to_owned(), "PATH".to_owned()),
            ("value".to_owned(), joined.to_owned()),
        ]));
    }
}

fn is_bare(cmd: &str) -> bool {
    !cmd.is_empty() && !cmd.contains(std::path::MAIN_SEPARATOR) && !cmd.contains('/')
}

fn which(cmd: &str, path: &[PathBuf]) -> Option<PathBuf> {
    path.iter().map(|d| d.join(cmd)).find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file() || p.with_extension("exe").is_file()
}

/// Folders next to the running executable where `make install` puts the
/// `kubectl`/`kubelogin` it downloaded: the macOS bundle's `Resources/bin`,
/// a Linux prefix's `libexec/orlens/bin`, or a sibling `bin`. Only existing
/// folders are returned.
pub fn bundled_tool_dirs() -> Vec<PathBuf> {
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    bundled_tool_dirs_in(&exe_dir)
}

fn bundled_tool_dirs_in(exe_dir: &Path) -> Vec<PathBuf> {
    [
        exe_dir.join("../Resources/bin"),
        exe_dir.join("../libexec/orlens/bin"),
        exe_dir.join("bin"),
    ]
    .into_iter()
    .filter(|d| d.is_dir())
    .collect()
}

/// Inherited `PATH`, then well-known plugin dirs, then the bundled tools.
///
/// The user's login shell is deliberately not asked for its `PATH`: that
/// would run their shell profile just to load a kubeconfig. Version-manager
/// shims and the usual install folders cover launcher-started apps instead.
pub fn search_path() -> &'static [PathBuf] {
    static PATH: OnceLock<Vec<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let fallback = [
            ".local/bin",
            ".krew/bin",
            "google-cloud-sdk/bin",
            "bin",
            ".cargo/bin",
            ".asdf/shims",
            ".local/share/mise/shims",
            ".nix-profile/bin",
        ]
        .iter()
        .filter_map(|rel| home.as_ref().map(|h| h.join(rel)))
        .chain(
            [
                "/usr/local/bin",
                "/opt/homebrew/bin",
                "/snap/bin",
                "/usr/local/google-cloud-sdk/bin",
            ]
            .iter()
            .map(PathBuf::from),
        )
        .chain(bundled_tool_dirs());
        search_dirs(std::env::split_paths(&inherited).chain(fallback))
    })
}

/// `dirs` deduplicated, without empty or relative entries: those resolve
/// against whatever the current folder is, as Go's `exec.LookPath` (and so
/// kubectl) refuses too.
fn search_dirs(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if dir.is_absolute() && !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

/// How a context's user authenticates, for error messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthKind {
    /// Exec auth plugin, with its command as written in the kubeconfig.
    Exec(String),
    /// Legacy `auth-provider: oidc`.
    ///
    /// Security constraint: the upstream client reads the id-token's `exp`
    /// claim without verifying its signature, `iss` or `aud`, and accepts
    /// refreshed tokens as returned. That is safe only because orlens never
    /// makes a decision from token claims; the API server is the sole
    /// authority and rejects bad tokens (see the 401 path in `explain`). Do
    /// not gate any feature on claims. If one is ever needed, validate
    /// `iss`/`aud` against the kubeconfig issuer or ask the API server who
    /// the user is instead.
    Oidc,
    Other,
}

/// How `context`'s user authenticates.
pub fn auth_kind(kc: &Kubeconfig, context: &str) -> AuthKind {
    let auth = kc
        .contexts
        .iter()
        .find(|c| c.name == context)
        .and_then(|c| c.context.as_ref())
        .and_then(|c| c.user.as_ref())
        .and_then(|u| kc.auth_infos.iter().find(|a| &a.name == u))
        .and_then(|a| a.auth_info.as_ref());
    let Some(auth) = auth else {
        return AuthKind::Other;
    };
    let oidc = auth
        .auth_provider
        .as_ref()
        .is_some_and(|p| p.name == "oidc");
    auth.exec.as_ref().and_then(|e| e.command.clone()).map_or(
        if oidc {
            AuthKind::Oidc
        } else {
            AuthKind::Other
        },
        AuthKind::Exec,
    )
}

/// Rewrite auth failures into something actionable: a missing or failing
/// exec plugin, an OIDC token that cannot be refreshed, a token the API
/// server rejects. Other errors pass through unchanged.
pub fn explain(err: anyhow::Error, auth: &AuthKind) -> anyhow::Error {
    use kube::client::{AuthError, oidc_errors};
    if let AuthKind::Exec(cmd) = auth
        && err.chain().any(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
        })
    {
        let name = super::login::plugin_name(cmd);
        let hint = match name.as_str() {
            "gke-gcloud-auth-plugin" => " (gcloud components install gke-gcloud-auth-plugin)",
            "aws" => " (install AWS CLI v2)",
            "kubelogin" | "kubectl-oidc_login" => " (kubectl krew install oidc-login)",
            _ => "",
        };
        return err.context(format!(
            "auth plugin `{name}` not found on PATH{hint} — install it or set an absolute \
             `command:` path in the kubeconfig"
        ));
    }
    for e in err.chain() {
        match e.downcast_ref::<AuthError>() {
            // Its message holds the plugin's stdout, which may hold a token:
            // replace the error instead of adding context.
            Some(AuthError::AuthExecRun { cmd, out }) => {
                let plugin = match auth {
                    AuthKind::Exec(c) => super::login::plugin_name(c),
                    _ => cmd.clone(),
                };
                let stderr = String::from_utf8_lossy(&out.stderr);
                let detail = stderr
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map_or_else(|| out.status.to_string(), |l| l.trim().to_owned());
                return anyhow::anyhow!("auth plugin `{plugin}` failed: {detail}");
            }
            Some(AuthError::Oidc(oidc_errors::Error::IdTokenMissing)) => {
                return err.context("kubeconfig user has `auth-provider: oidc` but no id-token");
            }
            Some(AuthError::Oidc(
                oidc_errors::Error::RefreshInit(_) | oidc_errors::Error::Refresh(_),
            )) => {
                return err.context(
                    "OIDC id-token expired and could not be refreshed (refresh token expired, \
                     revoked or missing) — log in again (e.g. kubectl oidc-login) and reload the kubeconfig",
                );
            }
            _ => {}
        }
    }
    let unauthorized = err.chain().any(|e| {
        e.downcast_ref::<kube::Error>()
            .is_some_and(|k| matches!(k, kube::Error::Api(s) if s.code == 401))
    });
    if unauthorized {
        let msg = match auth {
            AuthKind::Exec(_) | AuthKind::Oidc => {
                "API server rejected the token (401) — check that its issuer and client ID \
                 match the API server's --oidc-issuer-url and --oidc-client-id"
            }
            AuthKind::Other => {
                "API server rejected the credentials (401) — they may be expired or revoked"
            }
        };
        return err.context(msg);
    }
    err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_tool_dirs_only_lists_existing_folders() {
        let root = std::env::temp_dir().join(format!("orlens-bundled-{}", std::process::id()));
        let exe_dir = root.join("MacOS");
        std::fs::create_dir_all(&exe_dir).unwrap();
        assert_eq!(bundled_tool_dirs_in(&exe_dir).len(), 0);
        std::fs::create_dir_all(root.join("Resources/bin")).unwrap();
        assert_eq!(
            bundled_tool_dirs_in(&exe_dir),
            [exe_dir.join("../Resources/bin")]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    const A: &str = r"
apiVersion: v1
kind: Config
current-context: a
clusters:
- name: ca
  cluster: { server: https://a.example:6443 }
users:
- name: ua
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: fake-plugin
contexts:
- name: a
  context: { cluster: ca, user: ua, namespace: team }
";

    const B: &str = r"
apiVersion: v1
kind: Config
current-context: b
clusters:
- name: cb
  cluster: { server: https://b.example }
users:
- name: ub
  user: { token: t }
contexts:
- name: b
  context: { cluster: cb, user: ub }
";

    const OIDC: &str = r"
apiVersion: v1
kind: Config
clusters:
- name: co
  cluster: { server: https://o.example }
users:
- name: uo
  user:
    auth-provider:
      name: oidc
      config:
        client-id: k8s
        idp-issuer-url: https://idp.example
contexts:
- name: o
  context: { cluster: co, user: uo }
";

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("orlens-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    fn make_exe(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn exec_of(kc: &Kubeconfig, user: &str) -> ExecConfig {
        kc.auth_infos
            .iter()
            .find(|a| a.name == user)
            .and_then(|a| a.auth_info.clone())
            .and_then(|a| a.exec)
            .unwrap()
    }

    #[test]
    fn merge_keeps_first_current_context_and_all_contexts() {
        let kc = Kubeconfig::from_yaml(A)
            .unwrap()
            .merge(Kubeconfig::from_yaml(B).unwrap())
            .unwrap();
        assert_eq!(kc.current_context.as_deref(), Some("a"));
        let infos = context_infos(&kc);
        let names: Vec<_> = infos.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn context_info_fields() {
        let kc = Kubeconfig::from_yaml(A).unwrap();
        let [a] = context_infos(&kc).try_into().unwrap();
        assert_eq!(
            a,
            ContextInfo {
                name: "a".into(),
                cluster: "ca".into(),
                user: Some("ua".into()),
                namespace: Some("team".into()),
                server: Some("https://a.example:6443".into()),
                exec_command: Some("fake-plugin".into()),
                insecure_tls: false,
                tab: None,
            }
        );
    }

    #[test]
    fn context_info_flags_insecure_tls() {
        let kc = Kubeconfig::from_yaml(
            r"
apiVersion: v1
kind: Config
clusters:
- name: insecure
  cluster: { server: https://i.example, insecure-skip-tls-verify: true }
- name: secure
  cluster: { server: https://s.example, insecure-skip-tls-verify: false }
contexts:
- name: i
  context: { cluster: insecure }
- name: s
  context: { cluster: secure }
- name: missing
  context: { cluster: gone }
",
        )
        .unwrap();
        let flags: Vec<_> = context_infos(&kc)
            .iter()
            .map(|c| (c.name.clone(), c.insecure_tls))
            .collect();
        assert_eq!(
            flags,
            [
                ("i".to_owned(), true),
                ("s".to_owned(), false),
                ("missing".to_owned(), false)
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolves_bare_command_and_sets_path() {
        let dir = tmp_dir("resolve");
        let exe = make_exe(&dir, "fake-plugin");
        let mut kc = Kubeconfig::from_yaml(A).unwrap();
        prepare_exec(&mut kc, &[PathBuf::from("/nonexistent"), dir.clone()]);
        let exec = exec_of(&kc, "ua");
        assert_eq!(exec.command.as_deref(), exe.to_str());
        let env = exec.env.unwrap();
        let path = env
            .iter()
            .find(|e| e.get("name").map(String::as_str) == Some("PATH"))
            .and_then(|e| e.get("value"))
            .unwrap();
        assert!(path.ends_with(dir.to_str().unwrap()), "{path}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    fn chmod(p: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn own_program_in_private_folder_is_not_flagged() {
        let dir = tmp_dir("risk-own");
        chmod(&dir, 0o755);
        let exe = make_exe(&dir, "fake-plugin");
        let mut kc = Kubeconfig::from_yaml(A).unwrap();
        assert_eq!(
            prepare_exec(&mut kc, std::slice::from_ref(&dir)),
            Vec::<String>::new()
        );
        assert_eq!(exec_of(&kc, "ua").command.as_deref(), exe.to_str());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn program_in_world_writable_folder_is_flagged_but_resolved() {
        let dir = tmp_dir("risk-world");
        chmod(&dir, 0o777);
        let exe = make_exe(&dir, "fake-plugin");
        let mut kc = Kubeconfig::from_yaml(A).unwrap();
        let warnings = prepare_exec(&mut kc, std::slice::from_ref(&dir));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(exe.to_str().unwrap()), "{warnings:?}");
        assert!(warnings[0].contains("world-writable"), "{warnings:?}");
        assert!(warnings[0].contains("`ua`"), "{warnings:?}");
        // Only a warning: the plugin still resolves.
        assert_eq!(exec_of(&kc, "ua").command.as_deref(), exe.to_str());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn own_program_in_sticky_shared_folder_is_not_flagged() {
        let dir = tmp_dir("risk-sticky");
        chmod(&dir, 0o1777);
        make_exe(&dir, "fake-plugin");
        let mut kc = Kubeconfig::from_yaml(A).unwrap();
        assert_eq!(
            prepare_exec(&mut kc, std::slice::from_ref(&dir)),
            Vec::<String>::new()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn world_writable_program_is_flagged() {
        let dir = tmp_dir("risk-file");
        chmod(&dir, 0o755);
        let exe = make_exe(&dir, "fake-plugin");
        chmod(&exe, 0o777);
        let mut kc = Kubeconfig::from_yaml(A).unwrap();
        let warnings = prepare_exec(&mut kc, std::slice::from_ref(&dir));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("it is world-writable"), "{warnings:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn absolute_command_is_checked_too() {
        let dir = tmp_dir("risk-abs");
        chmod(&dir, 0o777);
        let exe = make_exe(&dir, "plugin");
        let yaml = A.replace("fake-plugin", exe.to_str().unwrap());
        let mut kc = Kubeconfig::from_yaml(&yaml).unwrap();
        assert_eq!(prepare_exec(&mut kc, &[]).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn search_dirs_drop_relative_and_duplicate_entries() {
        let dirs = ["/a", "", ".", "bin", "/b", "/a"].map(PathBuf::from);
        assert_eq!(search_dirs(dirs), ["/a", "/b"].map(PathBuf::from));
    }

    #[test]
    fn missing_command_left_unchanged() {
        let mut kc = Kubeconfig::from_yaml(A).unwrap();
        prepare_exec(&mut kc, &[PathBuf::from("/nonexistent")]);
        assert_eq!(exec_of(&kc, "ua").command.as_deref(), Some("fake-plugin"));
    }

    #[test]
    fn existing_path_env_is_kept() {
        let mut exec = ExecConfig {
            command: Some("/abs/plugin".into()),
            env: Some(vec![HashMap::from([
                ("name".to_owned(), "PATH".to_owned()),
                ("value".to_owned(), "/custom".to_owned()),
            ])]),
            ..Default::default()
        };
        let joined = OsString::from("/x:/y");
        prepare_one(&mut exec, &[], Some(&joined));
        assert_eq!(exec.command.as_deref(), Some("/abs/plugin"));
        let env = exec.env.unwrap();
        assert_eq!(env.len(), 1);
        assert_eq!(env[0]["value"], "/custom");
    }

    #[test]
    fn explain_rewrites_not_found() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "No such file");
        let err = anyhow::Error::new(io).context("creating client");
        let exec = AuthKind::Exec("gke-gcloud-auth-plugin".into());
        let msg = format!("{:#}", explain(err, &exec));
        assert!(
            msg.starts_with("auth plugin `gke-gcloud-auth-plugin` not found"),
            "{msg}"
        );

        let other = anyhow::anyhow!("connection refused");
        let msg = format!("{:#}", explain(other, &AuthKind::Exec("aws".into())));
        assert_eq!(msg, "connection refused");
    }

    fn api_error(code: u16) -> anyhow::Error {
        let status = kube::core::Status::failure("Unauthorized", "Unauthorized").with_code(code);
        anyhow::Error::new(kube::Error::Api(Box::new(status)))
    }

    #[test]
    fn explain_unauthorized_hints_at_issuer() {
        let msg = format!("{:#}", explain(api_error(401), &AuthKind::Oidc));
        assert!(
            msg.starts_with("API server rejected the token (401)"),
            "{msg}"
        );
        assert!(msg.contains("--oidc-issuer-url"), "{msg}");
        let msg = format!("{:#}", explain(api_error(401), &AuthKind::Other));
        assert!(
            msg.starts_with("API server rejected the credentials (401)"),
            "{msg}"
        );
        let msg = format!("{:#}", explain(api_error(403), &AuthKind::Oidc));
        assert!(!msg.contains("401"), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    fn explain_exec_failure_drops_stdout() {
        use std::os::unix::process::ExitStatusExt as _;
        let out = std::process::Output {
            status: std::process::ExitStatus::from_raw(256),
            stdout: b"secret-token".to_vec(),
            stderr: b"error: oidc: refresh token expired\n".to_vec(),
        };
        let err = anyhow::Error::new(kube::Error::Auth(kube::client::AuthError::AuthExecRun {
            cmd: "kubelogin".into(),
            out: Box::new(out),
        }));
        let msg = format!(
            "{:#}",
            explain(err, &AuthKind::Exec("/usr/bin/kubelogin".into()))
        );
        assert_eq!(
            msg,
            "auth plugin `kubelogin` failed: error: oidc: refresh token expired"
        );
    }

    #[test]
    fn auth_kinds() {
        let kc = Kubeconfig::from_yaml(&format!("{A}\n---\n{B}\n---\n{OIDC}")).unwrap();
        assert_eq!(auth_kind(&kc, "a"), AuthKind::Exec("fake-plugin".into()));
        assert_eq!(auth_kind(&kc, "b"), AuthKind::Other);
        assert_eq!(auth_kind(&kc, "o"), AuthKind::Oidc);
        assert_eq!(auth_kind(&kc, "missing"), AuthKind::Other);
    }

    #[test]
    fn raw_source_merges_documents() {
        let kc = read_source(&Source::Raw(format!("{A}\n---\n{B}"))).unwrap();
        let names: Vec<_> = kc.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn source_without_contexts_is_rejected() {
        let err = read_source(&Source::Raw("apiVersion: v1\nkind: Config\n".into())).unwrap_err();
        assert_eq!(format!("{err:#}"), "no contexts in pasted kubeconfig");
    }

    #[test]
    fn folder_source_skips_hidden_and_invalid_files() {
        let dir = tmp_dir("folder");
        std::fs::write(dir.join("b.yaml"), B).unwrap();
        std::fs::write(dir.join("a.yaml"), A).unwrap();
        std::fs::write(dir.join("notes.txt"), "not: [a kubeconfig").unwrap();
        std::fs::write(
            dir.join(".hidden"),
            A.replace("name: a\n", "name: hidden\n"),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let kc = read_source(&Source::Folder(dir)).unwrap();
        let names: Vec<_> = kc.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);

        let empty = tmp_dir("folder-empty");
        let err = read_source(&Source::Folder(empty)).unwrap_err();
        assert!(
            format!("{err:#}").contains("no kubeconfig files"),
            "{err:#}"
        );
    }

    #[test]
    fn failing_sources_are_skipped_with_a_warning() {
        let dir = tmp_dir("assemble");
        std::fs::write(dir.join("b.yaml"), B).unwrap();
        let pasted = dir.join("pasted");
        std::fs::create_dir_all(&pasted).unwrap();
        std::fs::write(pasted.join("p.yaml"), A.replace("name: a\n", "name: p\n")).unwrap();
        let missing = dir.join("gone.yaml");
        let loaded = assemble(
            Err(KubeconfigError::FindPath),
            &[
                Source::File(missing.clone()),
                Source::File(dir.join("b.yaml")),
            ],
            &[],
            Some(&pasted),
        );
        let names: Vec<_> = loaded.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["b", "p"]);
        assert_eq!(loaded.current, None);
        assert_eq!(loaded.warnings.len(), 1);
        assert!(
            loaded.warnings[0].contains(&missing.display().to_string()),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn missing_default_kubeconfig_and_empty_folders_are_silent() {
        let dir = tmp_dir("silent");
        let empty = dir.join("kube");
        std::fs::create_dir_all(empty.join("cache")).unwrap();
        let loaded = assemble(
            Kubeconfig::read_from(dir.join("no-such-config")),
            &[
                Source::Folder(empty.clone()),
                Source::Folder(dir.join("gone")),
            ],
            &[],
            None,
        );
        assert_eq!(loaded.contexts.len(), 0);
        assert_eq!(loaded.warnings, Vec::<String>::new());
        // Picked by hand, an empty folder still says why nothing loaded.
        let err = read_source(&Source::Folder(empty)).unwrap_err();
        assert!(is_empty_folder(&err));
        assert!(
            format!("{err:#}").contains("no kubeconfig files"),
            "{err:#}"
        );
    }

    #[test]
    fn gates_record_the_file_each_user_came_from() {
        let dir = tmp_dir("origins");
        let kube = dir.join("kube");
        std::fs::create_dir_all(&kube).unwrap();
        let rename = |s: &str, n: &str| {
            s.replace("name: a\n", &format!("name: {n}\n"))
                .replace("name: ua\n", &format!("name: u{n}\n"))
                .replace("user: ua,", &format!("user: u{n},"))
        };
        std::fs::write(kube.join("f.yaml"), rename(A, "f")).unwrap();
        // Does not merge (kind mismatch): its user is not loaded at all.
        std::fs::write(
            kube.join("g.yaml"),
            rename(A, "g").replace("kind: Config", "kind: Other"),
        )
        .unwrap();
        let pasted = dir.join("pasted");
        std::fs::create_dir_all(&pasted).unwrap();
        // Reuses the default kubeconfig's user name: the default one wins.
        std::fs::write(
            pasted.join("p.yaml"),
            rename(A, "p")
                .replace("name: up\n", "name: ua\n")
                .replace("user: up,", "user: ua,"),
        )
        .unwrap();
        let loaded = assemble(
            Kubeconfig::from_yaml(A),
            &[Source::Folder(kube.clone())],
            &[],
            Some(&pasted),
        );
        assert_eq!(loaded.gates["ua"].origin, Origin::Default);
        assert_eq!(
            loaded.gates["uf"].origin,
            Origin::File {
                file: kube.join("f.yaml"),
                source: SourceRef::Folder(kube.clone())
            }
        );
        assert!(!loaded.gates.contains_key("ug"));
        assert_eq!(loaded.gates.len(), 2);
    }

    #[test]
    fn missing_pasted_dir_is_silent() {
        let loaded = assemble(
            Kubeconfig::from_yaml(A),
            &[],
            &[],
            Some(Path::new("/nonexistent/orlens-pasted")),
        );
        assert_eq!(loaded.current.as_deref(), Some("a"));
        assert_eq!(loaded.warnings, Vec::<String>::new());
    }

    /// One kubeconfig with two contexts on one cluster, as a tool might
    /// hand out for item `prod-api`.
    const TWO: &str = r"
apiVersion: v1
kind: Config
current-context: readonly@prod-api
clusters:
- name: prod-api
  cluster: { server: https://prod.example }
users:
- name: me
  user: { token: r }
- name: me-rw
  user: { token: w }
contexts:
- name: elevated@prod-api
  context: { cluster: prod-api, user: me-rw }
- name: readonly@prod-api
  context: { cluster: prod-api, user: me }
";

    #[test]
    fn fetched_kubeconfigs_are_scoped_to_their_item() {
        let kc = scope_kubeconfig(Kubeconfig::from_yaml(TWO).unwrap(), "prod-api");
        let names: Vec<_> = kc.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["elevated@prod-api", "readonly@prod-api"]);
        assert_eq!(kc.current_context.as_deref(), Some("readonly@prod-api"));
        let ctx = kc.contexts[1].context.as_ref().unwrap();
        assert_eq!(ctx.cluster, "prod-api/prod-api");
        assert_eq!(ctx.user.as_deref(), Some("prod-api/me"));
        assert_eq!(kc.auth_infos[1].name, "prod-api/me-rw");

        // One context that does not name the item: it becomes the item.
        let kc = scope_kubeconfig(Kubeconfig::from_yaml(B).unwrap(), "team-reg");
        assert_eq!(kc.contexts[0].name, "team-reg");
        assert_eq!(kc.current_context.as_deref(), Some("team-reg"));

        // Several that do not: each is prefixed.
        let both = Kubeconfig::from_yaml(A)
            .unwrap()
            .merge(Kubeconfig::from_yaml(B).unwrap())
            .unwrap();
        let kc = scope_kubeconfig(both, "x");
        let names: Vec<_> = kc.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["x/a", "x/b"]);
    }

    #[test]
    fn tab_contexts_know_their_tab_and_rename_clashes() {
        let dir = tmp_dir("tabs");
        let folder = dir.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("b.yaml"), B).unwrap();
        std::fs::write(dir.join("one.yaml"), B).unwrap();
        std::fs::write(dir.join("two.yaml"), B).unwrap();
        let fetched = |item: &str, file: &str| TabSource {
            tab: "team".into(),
            kind: TabSourceKind::Fetched {
                item: item.into(),
                path: dir.join(file),
            },
        };
        let loaded = assemble(
            Kubeconfig::from_yaml(A),
            &[],
            &[
                TabSource {
                    tab: "local".into(),
                    kind: TabSourceKind::Folder(folder.clone()),
                },
                fetched("one", "one.yaml"),
                fetched("two", "two.yaml"),
                // A folder that is gone adds nothing.
                TabSource {
                    tab: "dup".into(),
                    kind: TabSourceKind::Folder(dir.join("missing")),
                },
            ],
            None,
        );
        let tabs: Vec<_> = loaded
            .contexts
            .iter()
            .map(|c| (c.name.as_str(), c.tab.as_ref().map(|t| t.tab.as_str())))
            .collect();
        assert_eq!(
            tabs,
            [
                ("a", None),
                ("b", Some("local")),
                ("one", Some("team")),
                ("two", Some("team"))
            ]
        );
        let two = loaded.contexts[3].tab.as_ref().unwrap();
        assert_eq!(two.file, dir.join("two.yaml"));
        assert_eq!(two.item.as_deref(), Some("two"));
        // Each item keeps its own user, though both files call it "ub".
        assert!(loaded.raw.auth_infos.iter().any(|a| a.name == "one/ub"));
        assert!(loaded.raw.auth_infos.iter().any(|a| a.name == "two/ub"));
        assert_eq!(loaded.warnings, Vec::<String>::new());

        let clash = assemble(
            Kubeconfig::from_yaml(B),
            &[],
            &[TabSource {
                tab: "local".into(),
                kind: TabSourceKind::Folder(folder),
            }],
            None,
        );
        // The clashing context is still listed in its tab, renamed.
        let names: Vec<_> = clash
            .contexts
            .iter()
            .map(|c| (c.name.as_str(), c.tab.as_ref().map(|t| t.tab.as_str())))
            .collect();
        assert_eq!(names, [("b", None), ("local/b", Some("local"))]);
        assert_eq!(clash.warnings, Vec::<String>::new());
    }

    #[test]
    fn pattern_tabs_load_every_match() {
        let dir = tmp_dir("pattern-tab");
        let write = |rel: &str, yaml: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, yaml).unwrap();
        };
        write("reg-eu/oidc-a.yaml", A);
        write("reg-eu/static.yaml", &B.replace("name: b", "name: static"));
        write("reg-us/oidc-b.yaml", B);
        write("reg-us/oidc-notes.txt", "not a kubeconfig");
        write("other/oidc-o.yaml", OIDC);
        let tab = |pattern: &str| TabSource {
            tab: "regs".into(),
            kind: TabSourceKind::Folder(dir.join(pattern)),
        };
        let names = |loaded: &LoadedKubeconfig| {
            loaded
                .contexts
                .iter()
                .map(|c| (c.name.clone(), c.tab.as_ref().map(|t| t.file.clone())))
                .collect::<Vec<_>>()
        };

        let loaded = assemble(
            Err(KubeconfigError::FindPath),
            &[],
            &[tab("reg-*/oidc-*")],
            None,
        );
        assert_eq!(
            names(&loaded),
            [
                ("a".to_owned(), Some(dir.join("reg-eu/oidc-a.yaml"))),
                ("b".to_owned(), Some(dir.join("reg-us/oidc-b.yaml"))),
            ]
        );
        assert_eq!(loaded.warnings, Vec::<String>::new());

        // A matched folder loads every kubeconfig directly in it.
        let loaded = assemble(
            Err(KubeconfigError::FindPath),
            &[],
            &[tab("re:reg-(eu|xx)")],
            None,
        );
        let got: Vec<_> = loaded.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(got, ["a", "static"]);

        // Nothing matching adds nothing, quietly; a bad regex is a warning.
        let loaded = assemble(
            Err(KubeconfigError::FindPath),
            &[],
            &[tab("nope-*/*")],
            None,
        );
        assert_eq!(loaded.contexts, []);
        assert_eq!(loaded.warnings, Vec::<String>::new());
        let loaded = assemble(
            Err(KubeconfigError::FindPath),
            &[],
            &[tab("re:reg-(")],
            None,
        );
        assert_eq!(loaded.warnings.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
