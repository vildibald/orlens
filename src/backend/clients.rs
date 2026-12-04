//! One `kube::Client` per kubeconfig context, built lazily and cached.
//!
//! Building a client for an exec-plugin user first runs the plugin through
//! [`login::prelogin`], so an interactive login (kubelogin's browser flow)
//! shows up in the UI and never blocks a tokio worker.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use futures::{Stream, StreamExt as _, future, stream};
use kube::Client;
use kube::config::{Config, ExecConfig, KubeConfigOptions, Kubeconfig};
use tokio::sync::{Mutex, RwLock, oneshot, watch};

use super::context_tabs::{self, TabState};
use super::kubeconfig::{self, AuthKind, ContextInfo, Source, TabOrigin, TabSource};
use super::kubeconfig_edit;
use super::kubeconfig_store::Store;
use super::login::{self, LOGIN_TIMEOUT, LoginError};
use super::trust::{self, Gate, Gates, Origin, SourceRef, TrustRequest, TrustRequired, TrustScope};
use crate::settings::{ContextTab, TabCommand};

/// How many kubeconfigs a whole tab fetches at once.
const REFETCH_CONCURRENCY: usize = 4;

/// A tab's kubeconfig fetched this recently is not fetched again on
/// connect.
const REFETCH_AFTER: Duration = Duration::from_secs(30);

/// Cache key for the kubeconfig's `current-context`.
const CURRENT: &str = "";

/// A stream that lived this long counts as healthy: its next client
/// rebuild starts without backoff.
const STABLE: Duration = Duration::from_secs(60);
const MIN_REBUILD: Duration = Duration::from_secs(1);
const MAX_REBUILD: Duration = Duration::from_secs(60);

/// Contexts whose exec plugin waits for an interactive login, with the URL
/// it printed, if any.
pub type Logins = HashMap<String, Option<String>>;

/// Contexts found in the kubeconfig, for the UI.
#[derive(Clone, Debug)]
pub struct KubeconfigSummary {
    pub contexts: Vec<ContextInfo>,
    /// Context to open on its own: the default kubeconfig's `current-context`
    /// (or first context). `None` when there is no default kubeconfig.
    pub current: Option<String>,
    /// Remembered sources that failed to load and were skipped.
    pub warnings: Vec<String>,
}

/// The contexts window's tabs as last set, with each command tab's state.
#[derive(Default)]
struct Tabs {
    settings: Vec<ContextTab>,
    states: BTreeMap<String, TabState>,
    /// When each (tab, item) was last fetched, so a fetch and the switch
    /// to its context that follows do not fetch twice.
    fetched_at: HashMap<(String, String), Instant>,
    /// Passwords typed for a tab's command but not saved in settings; kept
    /// until orlens quits.
    secrets: HashMap<(String, TabCommand), String>,
}

impl Tabs {
    fn sources(&self) -> Vec<TabSource> {
        context_tabs::sources(&self.settings, &self.states)
    }

    fn get(&self, name: &str) -> Result<ContextTab> {
        self.settings
            .iter()
            .find(|t| t.name == name)
            .cloned()
            .with_context(|| format!("no context tab {name}"))
    }

    /// Tab `tab`'s settings and the password for its `command`: typed this
    /// session, else saved.
    fn with_secret(&self, tab: &str, command: TabCommand) -> Result<(ContextTab, Option<String>)> {
        let t = self.get(tab)?;
        let secret = self
            .secrets
            .get(&(tab.to_owned(), command))
            .cloned()
            .or_else(|| t.password(command).map(str::to_owned));
        Ok((t, secret))
    }
}

/// A kubeconfig loaded in the app, as the manage dialog lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadedSource {
    /// A remembered file or folder (or, without a store, pasted YAML).
    Source(Source),
    /// Pasted YAML saved in the store folder.
    Pasted(PathBuf),
}

/// One row of the manage dialog.
#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub source: LoadedSource,
    /// Context names it provides, or why it cannot be read.
    pub contexts: Result<Vec<String>, String>,
    /// Whether the user chose to always trust its auth programs.
    pub trusted: bool,
}

/// What deleting a context changes, for the confirm dialog.
#[derive(Clone, Debug)]
pub struct ContextDeletion {
    /// The file (or "the pasted kubeconfig") that defines the context.
    pub location: String,
    /// Whether it holds no other context, so it is deleted too.
    pub deletes_file: bool,
}

/// The kubeconfig that defines a context.
#[derive(Clone, Debug)]
pub struct ContextFile {
    /// Its file; `None` for pasted YAML kept in memory.
    pub path: Option<PathBuf>,
    /// The file (or "the pasted kubeconfig"), for messages.
    pub location: String,
    pub text: String,
}

/// Cheap to clone; all clones share the cache.
#[derive(Clone, Default)]
pub struct ClientPool {
    /// Cached clients with their generation, so a stale client's user can
    /// drop it without dropping a newer one.
    clients: Arc<Mutex<HashMap<String, (u64, Client)>>>,
    next_gen: Arc<AtomicU64>,
    /// One lock per context, held while its client is built, so concurrent
    /// callers never start two logins (two browser prompts).
    builds: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    logins: Arc<watch::Sender<Logins>>,
    /// Cancels the running login of a context.
    cancels: Arc<std::sync::Mutex<HashMap<String, oneshot::Sender<()>>>>,
    /// Contexts whose last login was cancelled or timed out: no new login
    /// (browser prompt) until [`Self::invalidate`] asks for one.
    blocked: Arc<std::sync::Mutex<HashSet<String>>>,
    kubeconfig: Arc<RwLock<Option<Arc<Kubeconfig>>>>,
    /// The loaded kubeconfig's users whose auth runs a program.
    gates: Arc<std::sync::Mutex<Arc<Gates>>>,
    /// Trust keys of the auth programs the user agreed to run.
    trusted: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Kubeconfigs the user loaded, merged after the default one.
    sources: Arc<Mutex<Vec<Source>>>,
    /// Where loaded sources persist; `None` keeps them in memory only.
    store: Option<Arc<Store>>,
    /// The contexts window's tabs, their state and the sources they add.
    tabs: Arc<Mutex<Tabs>>,
    /// Contexts loaded from a tab, with where each is defined.
    tab_origins: Arc<std::sync::Mutex<HashMap<String, TabOrigin>>>,
    /// Tests: never read the default kubeconfig.
    #[cfg(test)]
    isolated: bool,
}

impl ClientPool {
    /// A pool that ignores the default kubeconfig and persists nothing.
    #[cfg(test)]
    pub fn isolated() -> Self {
        Self {
            isolated: true,
            ..Self::default()
        }
    }

    /// Pool whose loaded kubeconfigs persist in `store`; reads the
    /// remembered sources now.
    pub fn with_store(store: Store) -> Self {
        Self {
            sources: Arc::new(Mutex::new(store.read_sources())),
            trusted: Arc::new(std::sync::Mutex::new(store.read_trusted())),
            store: Some(Arc::new(store)),
            ..Self::default()
        }
    }

    /// (Re)read the default kubeconfig and every loaded source, replacing the
    /// previous one and dropping all cached clients. Sources that fail are
    /// skipped and reported in `warnings`.
    ///
    /// # Errors
    /// Only if the loader task dies.
    pub async fn load_kubeconfig(&self) -> Result<KubeconfigSummary> {
        let sources = self.sources.lock().await;
        self.load_with(sources.clone()).await
    }

    /// Validate `extra`, remember it (pasted YAML is saved to the store's
    /// folder) and reload. On error nothing is remembered.
    ///
    /// # Errors
    /// If a source cannot be read, parsed, holds no contexts, or cannot be saved.
    pub async fn add_sources(&self, extra: Vec<Source>) -> Result<KubeconfigSummary> {
        // Held across the load so concurrent adds cannot drop each other.
        let mut sources = self.sources.lock().await;
        let current = sources.clone();
        let store = self.store.clone();
        let (next, _) =
            tokio::task::spawn_blocking(move || remember(current, extra, store.as_deref(), false))
                .await
                .context("kubeconfig loader panicked")??;
        sources.clone_from(&next);
        drop(sources);
        self.load_with(next).await
    }

    /// [`Self::add_sources`], but sources that cannot be read are skipped
    /// and reported in the summary's `warnings` instead of failing the rest.
    ///
    /// # Errors
    /// If the list or a pasted copy cannot be saved.
    pub async fn import_sources(&self, extra: Vec<Source>) -> Result<KubeconfigSummary> {
        let mut sources = self.sources.lock().await;
        let current = sources.clone();
        let store = self.store.clone();
        let (next, skipped) =
            tokio::task::spawn_blocking(move || remember(current, extra, store.as_deref(), true))
                .await
                .context("kubeconfig loader panicked")??;
        sources.clone_from(&next);
        drop(sources);
        let mut summary = self.load_with(next).await?;
        summary.warnings.extend(skipped);
        Ok(summary)
    }

    /// Every kubeconfig loaded in the app (not the default one), with the
    /// contexts each provides.
    ///
    /// # Errors
    /// Only if the reader task dies.
    pub async fn list_sources(&self) -> Result<Vec<SourceInfo>> {
        let sources = self.sources.lock().await.clone();
        let store = self.store.clone();
        let trusted = self.trusted.clone();
        tokio::task::spawn_blocking(move || {
            let pasted = store.as_ref().map_or_default(|s| s.pasted_files());
            sources
                .into_iter()
                .map(LoadedSource::Source)
                .chain(pasted.into_iter().map(LoadedSource::Pasted))
                .map(|source| {
                    let src = match &source {
                        LoadedSource::Source(s) => s.clone(),
                        LoadedSource::Pasted(p) => Source::File(p.clone()),
                    };
                    let contexts = kubeconfig::read_source(&src)
                        .map(|kc| kc.contexts.into_iter().map(|c| c.name).collect())
                        .map_err(|e| format!("{e:#}"));
                    let trusted = source_ref(&source).is_some_and(|r| {
                        let t = lock(&trusted);
                        trust::covering_keys(&r).iter().any(|k| t.contains(k))
                    });
                    SourceInfo {
                        source,
                        contexts,
                        trusted,
                    }
                })
                .collect()
        })
        .await
        .context("kubeconfig reader panicked")
    }

    /// Forget a loaded kubeconfig and reload. Remembered files and folders
    /// are only dropped from the list; pasted YAML is deleted from the store.
    ///
    /// # Errors
    /// If the list cannot be saved or the pasted file cannot be deleted.
    pub async fn remove_source(&self, source: LoadedSource) -> Result<KubeconfigSummary> {
        let mut sources = self.sources.lock().await;
        let store = self.store.clone();
        let mut next = sources.clone();
        let trusted = self.trusted.clone();
        let next = tokio::task::spawn_blocking(move || -> Result<Vec<Source>> {
            if let Some(r) = source_ref(&source) {
                forget_trust(&trusted, store.as_deref(), &r)?;
            }
            match (source, store.as_deref()) {
                (LoadedSource::Pasted(path), Some(store)) => store.remove_pasted(&path)?,
                (LoadedSource::Pasted(path), None) => {
                    anyhow::bail!("{} is not a pasted kubeconfig", path.display())
                }
                (LoadedSource::Source(src), store) => {
                    next.retain(|s| *s != src);
                    if let Some(store) = store {
                        store.write_sources(&next)?;
                    }
                }
            }
            Ok(next)
        })
        .await
        .context("kubeconfig writer panicked")??;
        sources.clone_from(&next);
        drop(sources);
        self.load_with(next).await
    }

    /// Default kubeconfig files to search for a context's origin; none in
    /// isolated tests.
    #[cfg_attr(not(test), allow(clippy::unused_self))]
    fn default_paths(&self) -> Vec<PathBuf> {
        #[cfg(test)]
        if self.isolated {
            return Vec::new();
        }
        kubeconfig_edit::default_paths()
    }

    /// What deleting context `name` would change, for the confirm dialog.
    ///
    /// # Errors
    /// If no kubeconfig defines `name`.
    pub async fn context_origin(&self, name: String) -> Result<ContextDeletion> {
        let file = self.context_file(name.clone()).await?;
        let others = kubeconfig_edit::context_names(&file.text)
            .into_iter()
            .filter(|n| *n != name)
            .count();
        Ok(ContextDeletion {
            location: file.location,
            deletes_file: others == 0,
        })
    }

    /// The kubeconfig that defines context `name`, and its text.
    ///
    /// # Errors
    /// If no kubeconfig defines `name` or its file cannot be read.
    pub async fn context_file(&self, name: String) -> Result<ContextFile> {
        if let Some(origin) = self.tab_origin(&name) {
            let p = origin.file;
            return tokio::task::spawn_blocking(move || {
                Ok(ContextFile {
                    location: p.display().to_string(),
                    text: std::fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))?,
                    path: Some(p),
                })
            })
            .await
            .context("kubeconfig reader panicked")?;
        }
        let sources = self.sources.lock().await.clone();
        let pasted = self.store.as_ref().map(|s| s.pasted_dir());
        let defaults = self.default_paths();
        tokio::task::spawn_blocking(move || {
            let origin =
                kubeconfig_edit::locate_context(&defaults, &sources, pasted.as_deref(), &name)
                    .with_context(|| format!("no kubeconfig defines context {name}"))?;
            Ok(match origin {
                kubeconfig_edit::ContextOrigin::File(p) => ContextFile {
                    location: p.display().to_string(),
                    text: std::fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))?,
                    path: Some(p),
                },
                kubeconfig_edit::ContextOrigin::Raw(i) => match &sources[i] {
                    Source::Raw(t) => ContextFile {
                        path: None,
                        location: "the pasted kubeconfig".to_owned(),
                        text: t.clone(),
                    },
                    _ => unreachable!("Raw origin points at a Raw source"),
                },
            })
        })
        .await
        .context("kubeconfig reader panicked")?
    }

    /// Delete context `name` from the kubeconfig that defines it (the file
    /// goes when no context remains) and reload.
    ///
    /// # Errors
    /// If no kubeconfig defines `name` or the change cannot be saved.
    pub async fn delete_context(&self, name: String) -> Result<KubeconfigSummary> {
        if let Some(origin) = self.tab_origin(&name) {
            anyhow::bail!(
                "{name} comes from the {} tab: change the tab's source instead",
                origin.tab
            );
        }
        let mut sources = self.sources.lock().await;
        let current = sources.clone();
        let store = self.store.clone();
        let defaults = self.default_paths();
        let next = tokio::task::spawn_blocking(move || -> Result<Vec<Source>> {
            let pasted = store.as_ref().map(|s| s.pasted_dir());
            let origin =
                kubeconfig_edit::locate_context(&defaults, &current, pasted.as_deref(), &name)
                    .with_context(|| format!("no kubeconfig defines context {name}"))?;
            let mut next = current;
            match origin {
                kubeconfig_edit::ContextOrigin::File(path) => {
                    let deleted = kubeconfig_edit::delete_from_file(&path, &name)?;
                    let remembered = Source::File(path);
                    if deleted && next.contains(&remembered) {
                        next.retain(|s| *s != remembered);
                        if let Some(store) = store.as_deref() {
                            store.write_sources(&next)?;
                        }
                    }
                }
                kubeconfig_edit::ContextOrigin::Raw(i) => {
                    let Source::Raw(text) = &next[i] else {
                        unreachable!("Raw origin points at a Raw source");
                    };
                    let (yaml, remaining) = kubeconfig_edit::remove_context(text, &name)?;
                    if remaining == 0 {
                        next.remove(i);
                    } else {
                        next[i] = Source::Raw(yaml);
                    }
                }
            }
            Ok(next)
        })
        .await
        .context("kubeconfig writer panicked")??;
        sources.clone_from(&next);
        drop(sources);
        self.load_with(next).await
    }

    /// The tab context `name` was loaded from, if any.
    pub fn tab_origin(&self, name: &str) -> Option<TabOrigin> {
        lock(&self.tab_origins).get(name).cloned()
    }

    /// Where tab state is kept: the store's, else (tests, no home) a
    /// private temporary folder.
    fn tabs_dir(&self) -> std::path::PathBuf {
        self.store.as_ref().map_or_else(
            || std::env::temp_dir().join(format!("orlens-tabs-{}", std::process::id())),
            |s| s.tabs_dir(),
        )
    }

    /// Replace the contexts window's tabs (reading each command tab's saved
    /// state) and reload.
    ///
    /// # Errors
    /// Only if the loader task dies.
    pub async fn set_tabs(&self, tabs: Vec<ContextTab>) -> Result<KubeconfigSummary> {
        let dir = self.tabs_dir();
        let names: Vec<String> = tabs
            .iter()
            .filter(|t| t.is_command())
            .map(|t| t.name.clone())
            .collect();
        let states = tokio::task::spawn_blocking(move || {
            names
                .into_iter()
                .map(|n| {
                    let s = context_tabs::read_state(&dir, &n);
                    (n, s)
                })
                .collect::<BTreeMap<_, _>>()
        })
        .await
        .context("tab state reader panicked")?;
        let mut current = self.tabs.lock().await;
        // A password changed in settings wins over one typed this session.
        let old = std::mem::take(&mut current.settings);
        current.secrets.retain(|(tab, command), _| {
            let password = |list: &[ContextTab]| {
                list.iter()
                    .find(|t| &t.name == tab)
                    .and_then(|t| t.password(*command).map(str::to_owned))
            };
            password(&old) == password(&tabs)
        });
        current.settings = tabs;
        current.states = states;
        drop(current);
        self.load_kubeconfig().await
    }

    /// Command tab `tab`'s items: as last listed, or (with `refresh`) from
    /// running its list command now, which is then remembered.
    ///
    /// # Errors
    /// If there is no such tab, or the list command fails.
    pub async fn tab_items(&self, tab: String, refresh: bool) -> Result<Vec<String>> {
        let (settings, secret) = self.tabs.lock().await.with_secret(&tab, TabCommand::List)?;
        if !refresh {
            let tabs = self.tabs.lock().await;
            return Ok(tabs.states.get(&tab).map_or_default(|s| s.items.clone()));
        }
        let items = context_tabs::list(&settings, secret.as_deref()).await?;
        let mut tabs = self.tabs.lock().await;
        let state = tabs.states.entry(tab.clone()).or_default();
        state.items.clone_from(&items);
        let state = state.clone();
        drop(tabs);
        let dir = self.tabs_dir();
        tokio::task::spawn_blocking(move || context_tabs::write_state(&dir, &tab, &state))
            .await
            .context("tab state writer panicked")??;
        Ok(items)
    }

    /// Run command tab `tab`'s fetch command for `item`, remember the
    /// kubeconfig and reload. Also returns the context to open for it.
    ///
    /// # Errors
    /// If there is no such tab, the fetch fails, or the state cannot be
    /// saved.
    pub async fn fetch_tab_item(
        &self,
        tab: String,
        item: String,
    ) -> Result<(KubeconfigSummary, Option<String>)> {
        let path = self.fetch_one(&tab, &item).await?;
        self.save_tab_state(tab.clone()).await?;
        let i = item.clone();
        let open = tokio::task::spawn_blocking(move || context_tabs::context_to_open(&path, &i))
            .await
            .context("kubeconfig reader panicked")?;
        let summary = self.load_kubeconfig().await?;
        // Renamed to `tab/name` if another source has the name.
        let open = open.and_then(|name| {
            let ours = |n: &str| {
                self.tab_origin(n)
                    .is_some_and(|o| o.tab == tab && o.item.as_deref() == Some(item.as_str()))
            };
            let renamed = kubeconfig::tab_qualified(&tab, &name);
            if ours(&name) {
                Some(name)
            } else if ours(&renamed) {
                Some(renamed)
            } else {
                None
            }
        });
        Ok((summary, open))
    }

    /// Set (or with `None` forget) the password for tab `tab`'s `command`
    /// for this session; it wins over one saved in settings.
    pub async fn set_session_secret(
        &self,
        tab: String,
        command: TabCommand,
        secret: Option<String>,
    ) {
        let mut tabs = self.tabs.lock().await;
        match secret {
            Some(s) => tabs.secrets.insert((tab, command), s),
            None => tabs.secrets.remove(&(tab, command)),
        };
    }

    /// Run command tab `tab`'s fetch command again for every item fetched
    /// before (a few at a time), then reload once. Also returns each item
    /// whose fetch failed, with why.
    ///
    /// # Errors
    /// If there is no such tab, or the state cannot be saved;
    /// [`context_tabs::SecretRequired`] if the fetch command wants a
    /// password, which is then asked for once, not per item.
    pub async fn refetch_tab(
        &self,
        tab: String,
    ) -> Result<(KubeconfigSummary, Vec<(String, String)>)> {
        let items: Vec<String> = {
            let tabs = self.tabs.lock().await;
            tabs.get(&tab)?;
            tabs.states
                .get(&tab)
                .map_or_default(|s| s.fetched.keys().cloned().collect())
        };
        let failed: Vec<(String, anyhow::Error)> = stream::iter(items)
            .map(|item| async {
                let res = self.fetch_one(&tab, &item).await;
                res.err().map(|e| (item, e))
            })
            .buffer_unordered(REFETCH_CONCURRENCY)
            .filter_map(future::ready)
            .collect()
            .await;
        self.save_tab_state(tab).await?;
        if let Some(req) = failed
            .iter()
            .find_map(|(_, e)| context_tabs::secret_request(e))
        {
            return Err(req.into());
        }
        let failed = failed
            .into_iter()
            .map(|(item, e)| (item, format!("{e:#}")))
            .collect();
        Ok((self.load_kubeconfig().await?, failed))
    }

    /// Run command tab `tab`'s fetch command for `item` and remember the
    /// kubeconfig's path, without saving the tab's state or reloading.
    async fn fetch_one(&self, tab: &str, item: &str) -> Result<PathBuf> {
        let (settings, secret) = self.tabs.lock().await.with_secret(tab, TabCommand::Fetch)?;
        let dir = context_tabs::tab_dir(&self.tabs_dir(), tab);
        let path = context_tabs::fetch(&settings, item, &dir, secret.as_deref()).await?;
        let mut tabs = self.tabs.lock().await;
        tabs.fetched_at
            .insert((tab.to_owned(), item.to_owned()), Instant::now());
        tabs.states
            .entry(tab.to_owned())
            .or_default()
            .fetched
            .insert(item.to_owned(), path.clone());
        drop(tabs);
        Ok(path)
    }

    /// Save command tab `tab`'s state as it is now.
    async fn save_tab_state(&self, tab: String) -> Result<()> {
        let state = self
            .tabs
            .lock()
            .await
            .states
            .get(&tab)
            .cloned()
            .unwrap_or_default();
        let dir = self.tabs_dir();
        tokio::task::spawn_blocking(move || context_tabs::write_state(&dir, &tab, &state))
            .await
            .context("tab state writer panicked")?
    }

    /// Before connecting to `context`: fetch its kubeconfig again if its
    /// tab asks for that. `None` if nothing was fetched.
    ///
    /// # Errors
    /// If the fetch fails.
    pub async fn refetch_for(&self, context: String) -> Result<Option<KubeconfigSummary>> {
        let Some(TabOrigin {
            tab,
            item: Some(item),
            ..
        }) = self.tab_origin(&context)
        else {
            return Ok(None);
        };
        let wanted = {
            let tabs = self.tabs.lock().await;
            let recent = tabs
                .fetched_at
                .get(&(tab.clone(), item.clone()))
                .is_some_and(|t| t.elapsed() < REFETCH_AFTER);
            tabs.get(&tab).is_ok_and(|t| t.fetch_on_connect) && !recent
        };
        if !wanted {
            return Ok(None);
        }
        Ok(Some(self.fetch_tab_item(tab, item).await?.0))
    }

    async fn load_with(&self, sources: Vec<Source>) -> Result<KubeconfigSummary> {
        let pasted = self.store.as_ref().map(|s| s.pasted_dir());
        let tabs = self.tabs.lock().await.sources();
        #[cfg(test)]
        let isolated = self.isolated;
        let loaded = tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            if isolated {
                return kubeconfig::load_isolated(&sources, &tabs, pasted.as_deref());
            }
            kubeconfig::load(&sources, &tabs, pasted.as_deref())
        })
        .await
        .context("kubeconfig loader panicked")?;
        *lock(&self.tab_origins) = loaded
            .contexts
            .iter()
            .filter_map(|c| Some((c.name.clone(), c.tab.clone()?)))
            .collect();
        *lock(&self.gates) = Arc::new(loaded.gates);
        *self.kubeconfig.write().await = Some(Arc::new(loaded.raw));
        self.invalidate_all().await;
        Ok(KubeconfigSummary {
            contexts: loaded.contexts,
            current: loaded.current,
            warnings: loaded.warnings,
        })
    }

    /// The loaded kubeconfig (every source merged, exec commands resolved)
    /// with `context` as its current context and, if given, `namespace` as
    /// that context's namespace: what `kubectl` in a local terminal reads.
    ///
    /// # Errors
    /// If no kubeconfig is loaded or `context` is not in it.
    pub async fn kubeconfig_for(
        &self,
        context: &str,
        namespace: Option<String>,
    ) -> Result<Kubeconfig> {
        let mut kc = Kubeconfig::clone(&*self.kubeconfig().await?);
        self.check_trust(&kc, Some(context))?;
        // `kubectl --context other` must not run untrusted programs either.
        let gates = lock(&self.gates).clone();
        for a in &mut kc.auth_infos {
            if let Some(info) = a.auth_info.as_mut()
                && trust::auth_run(Some(info)).is_some()
                && !gates.get(&a.name).is_some_and(|g| self.is_trusted(g))
            {
                info.exec = None;
                info.auth_provider = None;
            }
        }
        let ctx = kc
            .contexts
            .iter_mut()
            .find(|c| c.name == context)
            .with_context(|| format!("context {context} is not in the kubeconfig"))?;
        if let (Some(ns), Some(c)) = (namespace, ctx.context.as_mut()) {
            c.namespace = Some(ns);
        }
        kc.current_context = Some(context.to_owned());
        Ok(kc)
    }

    async fn kubeconfig(&self) -> Result<Arc<Kubeconfig>> {
        let cached = self.kubeconfig.read().await.clone();
        if let Some(kc) = cached {
            return Ok(kc);
        }
        self.load_kubeconfig().await?;
        self.kubeconfig
            .read()
            .await
            .clone()
            .context("kubeconfig not loaded")
    }

    /// Client for `context` (`None` = kubeconfig's current context).
    ///
    /// Must be called from within the tokio runtime: building a `Client`
    /// spawns its tower buffer task.
    ///
    /// # Errors
    /// If the kubeconfig cannot be loaded, the context does not exist, or
    /// its exec plugin login fails.
    pub async fn client(&self, context: Option<&str>) -> Result<Client> {
        Ok(self.client_entry(context).await?.1)
    }

    /// Like [`Self::client`], with the client's generation for
    /// [`Self::invalidate_gen`].
    async fn client_entry(&self, context: Option<&str>) -> Result<(u64, Client)> {
        let key = context.unwrap_or(CURRENT);
        if let Some(e) = self.clients.lock().await.get(key) {
            return Ok(e.clone());
        }
        // Builds of one context wait for each other; other contexts go on.
        let build = self
            .builds
            .lock()
            .await
            .entry(key.to_owned())
            .or_default()
            .clone();
        let _build = build.lock().await;
        if let Some(e) = self.clients.lock().await.get(key) {
            return Ok(e.clone());
        }
        let kc = self.kubeconfig().await?;
        self.check_trust(&kc, context)?;
        let options = KubeConfigOptions {
            context: context.map(str::to_owned),
            ..Default::default()
        };
        let config = Config::from_custom_kubeconfig((*kc).clone(), &options)
            .await
            .with_context(|| {
                format!(
                    "loading kubeconfig context {}",
                    context.unwrap_or("(current)")
                )
            })?;
        if let Some(exec) = &config.auth_info.exec {
            self.login(key, exec).await?;
        }
        // kube runs exec plugins synchronously while building the client.
        let client = tokio::task::spawn_blocking(move || Client::try_from(config))
            .await
            .context("kube client builder panicked")?
            .context("creating kube client")?;
        let entry = (self.next_gen.fetch_add(1, Ordering::Relaxed), client);
        self.clients
            .lock()
            .await
            .insert(key.to_owned(), entry.clone());
        Ok(entry)
    }

    /// Fail with [`TrustRequired`] if `context`'s auth would run a program
    /// from a loaded kubeconfig that the user has not trusted. Users whose
    /// origin is unknown are never run.
    fn check_trust(&self, kc: &Kubeconfig, context: Option<&str>) -> Result<()> {
        let Some(name) = context
            .map(str::to_owned)
            .or_else(|| kc.current_context.clone())
        else {
            return Ok(());
        };
        let Some(user) = trust::context_user(kc, &name) else {
            return Ok(());
        };
        if trust::auth_run(trust::user_info(kc, user)).is_none() {
            return Ok(());
        }
        let gates = lock(&self.gates).clone();
        let gate = gates.get(user).with_context(|| {
            format!("context {name}: cannot tell which kubeconfig defines user {user}, so its auth program is not run")
        })?;
        if self.is_trusted(gate) {
            return Ok(());
        }
        Err(TrustRequired(Arc::new(gate.request(&name, user))).into())
    }

    fn is_trusted(&self, gate: &Gate) -> bool {
        if gate.origin == Origin::Default {
            return true;
        }
        gate.trusted_by(&lock(&self.trusted))
    }

    /// Let `req`'s auth program run: this exact one ([`TrustScope::Pin`]),
    /// anything from its source ([`TrustScope::Source`]) or, for a single
    /// kubeconfig file, anything in its folder ([`TrustScope::Folder`]).
    /// Remembered in the store.
    ///
    /// # Errors
    /// If `scope` is `Source` for pasted YAML kept in memory, `Folder` for a
    /// kubeconfig not loaded as a single file, or the choice cannot be saved.
    pub async fn trust(&self, req: &TrustRequest, scope: TrustScope) -> Result<()> {
        let key = match scope {
            TrustScope::Pin => req.pin.clone(),
            TrustScope::Source => req.source.clone().context(
                "this pasted kubeconfig is not saved, so only this plugin can be trusted",
            )?,
            TrustScope::Folder => req
                .folder
                .clone()
                .context("only a kubeconfig loaded as a file can have its folder trusted")?,
        };
        let keys = {
            let mut trusted = lock(&self.trusted);
            trusted.insert(key);
            trusted.clone()
        };
        let Some(store) = self.store.clone() else {
            return Ok(());
        };
        tokio::task::spawn_blocking(move || store.write_trusted(&keys))
            .await
            .context("trust writer panicked")?
    }

    /// Stop trusting anything from `source`; its contexts ask again.
    ///
    /// # Errors
    /// If the change cannot be saved.
    pub async fn untrust_source(&self, source: LoadedSource) -> Result<()> {
        let Some(r) = source_ref(&source) else {
            return Ok(());
        };
        let (trusted, store) = (self.trusted.clone(), self.store.clone());
        tokio::task::spawn_blocking(move || forget_trust(&trusted, store.as_deref(), &r))
            .await
            .context("trust writer panicked")??;
        self.invalidate_all().await;
        Ok(())
    }

    /// Run `exec` through [`login::prelogin`], publishing its waiting state.
    async fn login(&self, key: &str, exec: &ExecConfig) -> Result<()> {
        if lock(&self.blocked).contains(key) {
            return Err(LoginError::Cancelled.into());
        }
        let (cancel_tx, cancel_rx) = oneshot::channel();
        lock(&self.cancels).insert(key.to_owned(), cancel_tx);
        let _guard = LoginGuard { pool: self, key };
        let (logins, k) = (self.logins.clone(), key.to_owned());
        let run = login::prelogin(exec, LOGIN_TIMEOUT, move |url| {
            logins.send_modify(|m| {
                m.insert(k.clone(), url.map(str::to_owned));
            });
        });
        let res = tokio::select! {
            r = run => r,
            _ = cancel_rx => Err(LoginError::Cancelled.into()),
        };
        if let Err(e) = &res
            && matches!(
                e.downcast_ref::<LoginError>(),
                Some(LoginError::Cancelled | LoginError::TimedOut(_))
            )
        {
            lock(&self.blocked).insert(key.to_owned());
        }
        res
    }

    /// Contexts waiting for an interactive login; the current set first,
    /// then every change.
    pub fn login_states(&self) -> impl Stream<Item = Logins> + Send + use<> {
        let mut rx = self.logins.subscribe();
        rx.mark_changed();
        stream::unfold(rx, |mut rx| async move {
            rx.changed().await.ok()?;
            let v = rx.borrow_and_update().clone();
            Some((v, rx))
        })
    }

    /// Allow a new login for `context` after a cancelled or timed-out one.
    pub fn allow_login(&self, context: &str) {
        lock(&self.blocked).remove(context);
    }

    /// Stop `context`'s running login (killing its plugin). No new login
    /// starts for it until [`Self::invalidate`].
    pub fn cancel_login(&self, context: &str) {
        lock(&self.blocked).insert(context.to_owned());
        let tx = lock(&self.cancels).remove(context);
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
    }

    /// Check that `context`'s API server is reachable and authenticates us;
    /// returns its git version. A rejected token gets one retry with a
    /// rebuilt client (re-running the exec plugin). Auth failures are
    /// explained.
    ///
    /// # Errors
    /// If the client cannot be built or the server request fails.
    pub async fn probe(&self, context: &str) -> Result<String> {
        let res = match self.version(context).await {
            Err(e) if is_auth_failure(&e) => self.version(context).await,
            res => res,
        };
        match res {
            Ok(v) => Ok(v),
            Err(e) => {
                let kind = self.auth_kind(context).await;
                Err(kubeconfig::explain(e, &kind))
            }
        }
    }

    async fn version(&self, context: &str) -> Result<String> {
        let started = std::time::Instant::now();
        let (generation, client) = self.client_entry(Some(context)).await?;
        crate::backend::timing::log(format_args!("{context}: client built"), started);
        let started = std::time::Instant::now();
        match client.apiserver_version().await {
            Ok(v) => {
                crate::backend::timing::log(format_args!("{context}: GET /version"), started);
                Ok(v.git_version)
            }
            Err(e) => {
                let e = anyhow::Error::new(e);
                if is_auth_failure(&e) {
                    self.invalidate_gen(Some(context), generation).await;
                }
                Err(e)
            }
        }
    }

    async fn auth_kind(&self, context: &str) -> AuthKind {
        let Some(kc) = self.kubeconfig.read().await.clone() else {
            return AuthKind::Other;
        };
        kubeconfig::auth_kind(&kc, context)
    }

    /// Drop a cached client so the next call rebuilds it (re-auth, retry),
    /// and allow a new login after a cancelled one.
    pub async fn invalidate(&self, context: Option<&str>) {
        let key = context.unwrap_or(CURRENT);
        lock(&self.blocked).remove(key);
        self.clients.lock().await.remove(key);
    }

    /// Drop `context`'s client if it is still generation `generation`; a
    /// newer one (another user already rebuilt it) stays.
    async fn invalidate_gen(&self, context: Option<&str>, generation: u64) {
        let key = context.unwrap_or(CURRENT);
        let mut clients = self.clients.lock().await;
        if clients.get(key).is_some_and(|(g, _)| *g == generation) {
            clients.remove(key);
        }
    }

    /// Stop using `context`: kill its running login and drop its cached
    /// client. It stays blocked from new logins until the user picks it
    /// again ([`Self::allow_login`]).
    pub async fn disconnect(&self, context: &str) {
        self.cancel_login(context);
        self.clients.lock().await.remove(context);
    }

    /// Drop every cached client.
    pub async fn invalidate_all(&self) {
        lock(&self.blocked).clear();
        self.clients.lock().await.clear();
    }

    /// The stream `make` builds from `context`'s client, rebuilt with a fresh
    /// client whenever it ends. Streams built here should run forever and
    /// end only when their client is no longer accepted (see
    /// [`until_auth_failure`]), e.g. after the token expired: the fresh
    /// client re-runs the exec plugin or OIDC refresh. Rebuilds back off
    /// while streams keep ending quickly. If no client can be built, emits
    /// `on_err` and ends. Must be polled on the tokio runtime.
    pub fn resilient<T, S, M, E>(
        self,
        context: String,
        make: M,
        on_err: E,
    ) -> impl Stream<Item = T> + Send + use<T, S, M, E>
    where
        T: Send + 'static,
        S: Stream<Item = T> + Send + 'static,
        M: FnMut(Client) -> S + Send + 'static,
        E: FnOnce(String) -> T + Send + 'static,
    {
        let started: Option<Instant> = None;
        let state = Some((self, context, make, on_err, started, Duration::ZERO));
        stream::unfold(state, |state| async move {
            let (pool, context, mut make, on_err, started, mut delay) = state?;
            if let Some(started) = started {
                delay = next_delay(started.elapsed(), delay);
                tokio::time::sleep(delay).await;
            }
            match pool.client_entry(Some(&context)).await {
                Ok((generation, client)) => {
                    let (p, c) = (pool.clone(), context.clone());
                    let done = stream::once(async move {
                        p.invalidate_gen(Some(&c), generation).await;
                    })
                    .filter_map(|()| future::ready(None));
                    let s = make(client).chain(done).left_stream();
                    let next = (pool, context, make, on_err, Some(Instant::now()), delay);
                    Some((s, Some(next)))
                }
                Err(e) => {
                    let s = stream::once(future::ready(on_err(format!("{e:#}")))).right_stream();
                    Some((s, None))
                }
            }
        })
        .flatten()
    }
}

/// Wait before the next rebuild of a stream that lived `lived` after
/// waiting `last`.
fn next_delay(lived: Duration, last: Duration) -> Duration {
    if lived >= STABLE {
        Duration::ZERO
    } else {
        (last * 2).clamp(MIN_REBUILD, MAX_REBUILD)
    }
}

/// Clears a login's waiting state and cancel handle, also when the login
/// future is dropped.
struct LoginGuard<'a> {
    pool: &'a ClientPool,
    key: &'a str,
}

impl Drop for LoginGuard<'_> {
    fn drop(&mut self) {
        lock(&self.pool.cancels).remove(self.key);
        self.pool
            .logins
            .send_if_modified(|m| m.remove(self.key).is_some());
    }
}

fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `err` means the API server no longer accepts our credentials (401)
/// or the credentials could not be obtained or refreshed.
pub fn is_auth_failure(err: &anyhow::Error) -> bool {
    err.chain().any(is_auth_error)
}

/// Like [`is_auth_failure`], for one error of a chain.
pub fn is_auth_error(e: &(dyn std::error::Error + 'static)) -> bool {
    use kube::runtime::watcher;
    if let Some(e) = e.downcast_ref::<kube::Error>() {
        return match e {
            kube::Error::Api(s) => s.code == 401,
            kube::Error::Auth(_) => true,
            _ => false,
        };
    }
    if let Some(watcher::Error::WatchError(s)) = e.downcast_ref::<watcher::Error>() {
        return s.code == 401;
    }
    e.downcast_ref::<kube::client::AuthError>().is_some()
}

/// `s` up to and including its first error that [`is_auth_failure`]; ends
/// there so [`ClientPool::resilient`] rebuilds the client.
pub fn until_auth_failure<T, E>(
    s: impl Stream<Item = Result<T, E>> + Send,
) -> impl Stream<Item = Result<T, E>> + Send
where
    T: Send,
    E: std::error::Error + Send + Sync + 'static,
{
    s.scan(false, |failed, item| {
        if *failed {
            return future::ready(None);
        }
        if let Err(e) = &item {
            let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
            while let Some(err) = cur {
                if is_auth_error(err) {
                    *failed = true;
                    break;
                }
                cur = err.source();
            }
        }
        future::ready(Some(item))
    })
}

/// The source a manage-dialog row stands for, as trust keys name it;
/// `None` for pasted YAML kept in memory.
fn source_ref(source: &LoadedSource) -> Option<SourceRef> {
    match source {
        LoadedSource::Source(Source::File(p)) => Some(SourceRef::File(p.clone())),
        LoadedSource::Source(Source::Folder(d)) => Some(SourceRef::Folder(d.clone())),
        LoadedSource::Source(Source::Raw(_)) => None,
        LoadedSource::Pasted(p) => Some(SourceRef::Pasted(p.clone())),
    }
}

/// Drop every trust key of `source` and save the rest. Blocking.
fn forget_trust(
    trusted: &std::sync::Mutex<HashSet<String>>,
    store: Option<&Store>,
    source: &SourceRef,
) -> Result<()> {
    let keys = {
        let mut t = lock(trusted);
        let before = t.len();
        t.retain(|k| !trust::key_belongs_to(k, source));
        if t.len() == before {
            return Ok(());
        }
        t.clone()
    };
    store.map_or(Ok(()), |s| s.write_trusted(&keys))
}

/// Add `src` unless it is already loaded, directly or by a folder holding it;
/// a new folder replaces the files it covers.
fn add_source(next: &mut Vec<Source>, src: Source) {
    let canon = |p: &PathBuf| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
    let inside = |f: &PathBuf, d: &PathBuf| canon(f).parent().is_some_and(|p| p == canon(d));
    let covered = next.iter().any(|s| match (s, &src) {
        (Source::File(a), Source::File(b)) | (Source::Folder(a), Source::Folder(b)) => {
            a == b || canon(a) == canon(b)
        }
        (Source::Folder(d), Source::File(f)) => inside(f, d),
        (a, b) => a == b,
    });
    if covered {
        return;
    }
    if let Source::Folder(d) = &src {
        next.retain(|s| !matches!(s, Source::File(f) if inside(f, d)));
    }
    next.push(src);
}

/// `current` plus the valid `extra` sources, persisted to `store`. Pasted
/// YAML goes to the store's folder (loaded on its own) instead of the list.
/// With `lenient`, sources that cannot be read are skipped and returned as
/// warnings; otherwise the first one fails the whole call.
fn remember(
    current: Vec<Source>,
    extra: Vec<Source>,
    store: Option<&Store>,
    lenient: bool,
) -> Result<(Vec<Source>, Vec<String>)> {
    let mut next = current;
    let mut skipped = Vec::new();
    for src in extra {
        let kc = match kubeconfig::read_source(&src) {
            Ok(kc) => kc,
            // Imported folders may fill later (a synced ~/.kube before
            // Docker Desktop writes its config): remember them quietly.
            Err(e) if lenient && kubeconfig::is_empty_folder(&e) => {
                add_source(&mut next, src);
                continue;
            }
            Err(e) if lenient => {
                skipped.push(format!("{e:#}"));
                continue;
            }
            Err(e) => return Err(e),
        };
        match (src, store) {
            (Source::Raw(yaml), Some(store)) => {
                let name = kc.contexts.first().map_or("pasted", |c| c.name.as_str());
                store.save_pasted(&yaml, name)?;
            }
            (src, _) => add_source(&mut next, src),
        }
    }
    if let Some(store) = store {
        store.write_sources(&next)?;
    }
    Ok((next, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MISSING_PLUGIN: &str = r"
apiVersion: v1
kind: Config
clusters:
- name: c
  cluster: { server: http://127.0.0.1:1 }
users:
- name: u
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: orlens-test-no-such-plugin
      interactiveMode: Never
contexts:
- name: ctx
  context: { cluster: c, user: u }
";

    #[test]
    fn import_skips_broken_sources_and_copies_pasted() {
        let dir = std::env::temp_dir().join(format!("orlens-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(dir.clone());
        let pasted = store.pasted_dir();
        let pool = ClientPool {
            isolated: true,
            ..ClientPool::with_store(store)
        };
        let summary = rt()
            .block_on(pool.import_sources(vec![
                Source::Raw(MISSING_PLUGIN.into()),
                Source::File(dir.join("missing.yaml")),
                Source::Folder(dir.join("empty-kube")),
            ]))
            .unwrap();
        let names: Vec<_> = summary.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["ctx"]);
        // The empty folder is no warning, but is remembered for later.
        assert_eq!(summary.warnings.len(), 1, "{:?}", summary.warnings);
        assert!(summary.warnings[0].contains("missing.yaml"));
        let remembered = rt().block_on(pool.sources.lock()).clone();
        assert!(remembered.contains(&Source::Folder(dir.join("empty-kube"))));
        assert_eq!(kubeconfig::folder_files(&pasted).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_context_edits_files_and_forgets_emptied_ones() {
        let dir = std::env::temp_dir().join(format!("orlens-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(dir.join("store"));
        let pasted = store.save_pasted(MISSING_PLUGIN, "ctx").unwrap();
        let two = dir.join("two.yaml");
        std::fs::write(
            &two,
            format!(
                "{}- name: other\n  context: {{ cluster: c, user: u }}\n",
                MISSING_PLUGIN.replace("name: ctx", "name: one")
            ),
        )
        .unwrap();
        let pool = ClientPool {
            isolated: true,
            ..ClientPool::with_store(store)
        };
        let names = |s: &KubeconfigSummary| -> Vec<String> {
            s.contexts.iter().map(|c| c.name.clone()).collect()
        };
        rt().block_on(pool.add_sources(vec![Source::File(two.clone())]))
            .unwrap();

        let file = rt().block_on(pool.context_file("one".into())).unwrap();
        assert_eq!(file.path.as_deref(), Some(two.as_path()));
        assert_eq!(file.text, std::fs::read_to_string(&two).unwrap());
        let file = rt().block_on(pool.context_file("ctx".into())).unwrap();
        assert_eq!(file.path.as_deref(), Some(pasted.as_path()));
        assert!(rt().block_on(pool.context_file("nope".into())).is_err());

        let origin = rt().block_on(pool.context_origin("one".into())).unwrap();
        assert!(!origin.deletes_file);
        let s = rt().block_on(pool.delete_context("one".into())).unwrap();
        assert_eq!(names(&s), ["other", "ctx"]);
        assert!(two.exists());

        assert!(
            rt().block_on(pool.context_origin("other".into()))
                .unwrap()
                .deletes_file
        );
        let s = rt().block_on(pool.delete_context("other".into())).unwrap();
        assert_eq!(names(&s), ["ctx"]);
        assert!(!two.exists());
        assert!(rt().block_on(pool.sources.lock()).is_empty());

        let s = rt().block_on(pool.delete_context("ctx".into())).unwrap();
        assert_eq!(names(&s), Vec::<String>::new());
        assert!(!pasted.exists());
        assert!(rt().block_on(pool.delete_context("ctx".into())).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// A pool whose context `ctx` authenticates with the script `plugin`.
    async fn pool_with_plugin(plugin: &std::path::Path) -> ClientPool {
        let pool = ClientPool::default();
        let yaml = MISSING_PLUGIN
            .replace("orlens-test-no-such-plugin", &plugin.to_string_lossy())
            .replace("      interactiveMode: Never\n", "");
        install_default(&pool, Kubeconfig::from_yaml(&yaml).unwrap()).await;
        pool
    }

    /// Load `kc` into `pool` as if it were the default kubeconfig.
    async fn install_default(pool: &ClientPool, kc: Kubeconfig) {
        let (mut gates, mut seen) = (Gates::new(), HashSet::new());
        trust::note(&mut gates, &mut seen, &kc, &Origin::Default);
        *lock(&pool.gates) = Arc::new(gates);
        *pool.kubeconfig.write().await = Some(Arc::new(kc));
    }

    /// A plugin script that records each run in `marker`.
    #[cfg(unix)]
    fn marking_plugin(name: &str, marker: &std::path::Path) -> std::path::PathBuf {
        use crate::backend::login::tests::{CRED, script};
        script(name, &format!("echo run >> {}\n{CRED}", marker.display()))
    }

    fn plugin_yaml(plugin: &std::path::Path, arg: &str) -> String {
        MISSING_PLUGIN
            .replace("orlens-test-no-such-plugin", &plugin.to_string_lossy())
            .replace(
                "      interactiveMode: Never\n",
                &format!("      interactiveMode: Never\n      args: [{arg}]\n"),
            )
    }

    fn trust_request(err: &anyhow::Error) -> Arc<TrustRequest> {
        trust::trust_request(err).unwrap_or_else(|| panic!("not a trust request: {err:#}"))
    }

    #[cfg(unix)]
    #[test]
    fn pasted_plugin_runs_only_once_trusted() {
        let dir = std::env::temp_dir().join(format!("orlens-trust-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("ran");
        let plugin = marking_plugin("trust-pin", &marker);
        let pool = |dir: &std::path::Path| ClientPool {
            isolated: true,
            ..ClientPool::with_store(Store::new(dir.join("store")))
        };
        let rt = rt();
        let first = pool(&dir);
        rt.block_on(first.add_sources(vec![Source::Raw(plugin_yaml(&plugin, "a"))]))
            .unwrap();
        let err = rt
            .block_on(first.client(Some("ctx")))
            .err()
            .expect("connected");
        let req = trust_request(&err);
        assert!(!marker.exists(), "untrusted plugin ran");
        assert!(
            req.location.starts_with("pasted kubeconfig"),
            "{}",
            req.location
        );
        assert!(req.source_label.is_some());
        // kubeconfig_for refuses too, so a local kubectl cannot run it.
        assert!(
            trust::trust_request(&rt.block_on(first.kubeconfig_for("ctx", None)).unwrap_err())
                .is_some()
        );

        rt.block_on(first.trust(&req, TrustScope::Pin)).unwrap();
        rt.block_on(first.client(Some("ctx"))).unwrap();
        assert!(marker.exists());

        // Remembered across restarts.
        let second = pool(&dir);
        rt.block_on(second.load_kubeconfig()).unwrap();
        rt.block_on(second.client(Some("ctx"))).unwrap();

        // Changing the arguments asks again.
        let pasted = Store::new(dir.join("store")).pasted_files();
        std::fs::write(&pasted[0], plugin_yaml(&plugin, "b")).unwrap();
        rt.block_on(second.load_kubeconfig()).unwrap();
        let err = rt
            .block_on(second.client(Some("ctx")))
            .err()
            .expect("connected");
        let req = trust_request(&err);

        // Always trusting the pasted file covers later edits.
        rt.block_on(second.trust(&req, TrustScope::Source)).unwrap();
        std::fs::write(&pasted[0], plugin_yaml(&plugin, "c")).unwrap();
        rt.block_on(second.load_kubeconfig()).unwrap();
        rt.block_on(second.client(Some("ctx"))).unwrap();
        let rows = rt.block_on(second.list_sources()).unwrap();
        assert!(rows[0].trusted);

        // Until the user stops trusting it.
        rt.block_on(second.untrust_source(rows[0].source.clone()))
            .unwrap();
        let err = rt
            .block_on(second.client(Some("ctx")))
            .err()
            .expect("connected");
        trust_request(&err);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn always_trusted_folder_covers_new_files() {
        let dir = std::env::temp_dir().join(format!("orlens-trust-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kube = dir.join("kube");
        std::fs::create_dir_all(&kube).unwrap();
        let marker = dir.join("ran");
        let plugin = marking_plugin("trust-folder", &marker);
        std::fs::write(kube.join("a.yaml"), plugin_yaml(&plugin, "a")).unwrap();
        let pool = ClientPool {
            isolated: true,
            ..ClientPool::with_store(Store::new(dir.join("store")))
        };
        let rt = rt();
        rt.block_on(pool.add_sources(vec![Source::Folder(kube.clone())]))
            .unwrap();
        let err = rt
            .block_on(pool.client(Some("ctx")))
            .err()
            .expect("connected");
        let req = trust_request(&err);
        assert!(req.location.contains("a.yaml"), "{}", req.location);
        rt.block_on(pool.trust(&req, TrustScope::Source)).unwrap();
        rt.block_on(pool.client(Some("ctx"))).unwrap();

        // A file added later, with its own plugin, runs without asking.
        std::fs::write(
            kube.join("b.yaml"),
            plugin_yaml(&plugin, "b")
                .replace("name: ctx", "name: ctx2")
                .replace("name: u\n", "name: u2\n")
                .replace("user: u }", "user: u2 }"),
        )
        .unwrap();
        rt.block_on(pool.load_kubeconfig()).unwrap();
        rt.block_on(pool.client(Some("ctx2"))).unwrap();

        // Removing the folder forgets its trust.
        rt.block_on(pool.remove_source(LoadedSource::Source(Source::Folder(kube))))
            .unwrap();
        assert!(lock(&pool.trusted).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn always_trusted_folder_of_a_file_covers_its_neighbours() {
        let dir =
            std::env::temp_dir().join(format!("orlens-trust-file-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kube = dir.join("kube");
        std::fs::create_dir_all(&kube).unwrap();
        let marker = dir.join("ran");
        let plugin = marking_plugin("trust-file-dir", &marker);
        std::fs::write(kube.join("a.yaml"), plugin_yaml(&plugin, "a")).unwrap();
        std::fs::write(
            kube.join("b.yaml"),
            plugin_yaml(&plugin, "b")
                .replace("name: ctx", "name: ctx2")
                .replace("name: u\n", "name: u2\n")
                .replace("user: u }", "user: u2 }"),
        )
        .unwrap();
        let pool = ClientPool {
            isolated: true,
            ..ClientPool::with_store(Store::new(dir.join("store")))
        };
        let rt = rt();
        rt.block_on(pool.add_sources(vec![Source::File(kube.join("a.yaml"))]))
            .unwrap();
        let err = rt
            .block_on(pool.client(Some("ctx")))
            .err()
            .expect("connected");
        let req = trust_request(&err);
        let label = req.folder_label.clone().expect("folder offered");
        assert!(label.ends_with(&*kube.to_string_lossy()), "{label}");
        rt.block_on(pool.trust(&req, TrustScope::Folder)).unwrap();
        rt.block_on(pool.client(Some("ctx"))).unwrap();

        // Another file from the same folder, loaded later, runs without asking.
        rt.block_on(pool.add_sources(vec![Source::File(kube.join("b.yaml"))]))
            .unwrap();
        rt.block_on(pool.client(Some("ctx2"))).unwrap();
        let rows = rt.block_on(pool.list_sources()).unwrap();
        assert!(rows.iter().all(|r| r.trusted), "{rows:?}");

        // Stopping trust on one of them forgets the folder's.
        rt.block_on(pool.untrust_source(rows[0].source.clone()))
            .unwrap();
        assert!(lock(&pool.trusted).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_trust_is_not_offered_for_pasted_or_folder_sources() {
        let info: kube::config::AuthInfo =
            serde_yaml_ng::from_str("exec: { command: x, apiVersion: v1 }").unwrap();
        let file = PathBuf::from("/k/a.yaml");
        let pasted = Origin::File {
            file: file.clone(),
            source: SourceRef::Pasted(file.clone()),
        };
        let folder = Origin::File {
            file: file.clone(),
            source: SourceRef::Folder("/k".into()),
        };
        let single = Origin::File {
            file: file.clone(),
            source: SourceRef::File(file),
        };
        let gate = |o: Origin| Gate::new(o, "u", Some(&info)).unwrap();
        assert!(gate(pasted).folder.is_none());
        assert!(gate(folder.clone()).folder.is_none());
        // A single file's folder key is that folder's source key.
        assert_eq!(gate(single).folder, gate(folder).source);
    }

    #[test]
    fn default_kubeconfig_users_shadow_loaded_ones() {
        let default =
            Kubeconfig::from_yaml(&MISSING_PLUGIN.replace("name: ctx", "name: d")).unwrap();
        let pasted = Kubeconfig::from_yaml(MISSING_PLUGIN).unwrap();
        let (mut gates, mut seen) = (Gates::new(), HashSet::new());
        trust::note(&mut gates, &mut seen, &default, &Origin::Default);
        let origin = Origin::Raw { hash: 1 };
        trust::note(&mut gates, &mut seen, &pasted, &origin);
        assert_eq!(gates["u"].origin, Origin::Default);
    }

    fn runs(counter: &std::path::Path) -> usize {
        std::fs::read_to_string(counter).map_or(0, |s| s.lines().count())
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_clients_log_in_once() {
        use crate::backend::login::tests::{CRED, script};
        let dir = std::env::temp_dir().join(format!("orlens-login-once-{}", std::process::id()));
        let counter = dir.join("runs");
        let plugin = script(
            "once",
            &format!("echo run >> {}\nsleep 0.3\n{CRED}", counter.display()),
        );
        let rt = rt();
        // kube itself runs the plugin more than once per build; count a
        // single build first.
        rt.block_on(async {
            pool_with_plugin(&plugin)
                .await
                .client(Some("ctx"))
                .await
                .unwrap();
        });
        let single = runs(&counter);
        assert!(single >= 2, "pre-login did not run: {single}");
        std::fs::remove_file(&counter).unwrap();
        rt.block_on(async {
            let pool = pool_with_plugin(&plugin).await;
            let (a, b) = tokio::join!(pool.client(Some("ctx")), pool.client(Some("ctx")));
            a.unwrap();
            b.unwrap();
            assert_eq!(pool.logins.borrow().len(), 0);
        });
        assert_eq!(runs(&counter), single);
    }

    #[cfg(unix)]
    #[test]
    fn cancelled_login_blocks_until_allowed() {
        use crate::backend::login::tests::script;
        let dir =
            std::env::temp_dir().join(format!("orlens-login-slow-cancel-{}", std::process::id()));
        let counter = dir.join("runs");
        let plugin = script(
            "slow-cancel",
            &format!("echo run >> {}\nsleep 5", counter.display()),
        );
        let rt = rt();
        rt.block_on(async {
            let pool = pool_with_plugin(&plugin).await;
            let p = pool.clone();
            let connect = tokio::spawn(async move { p.client(Some("ctx")).await });
            // Cancel only once the plugin is running; starting it can be slow.
            for _ in 0..500 {
                if runs(&counter) > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            pool.cancel_login("ctx");
            let Err(err) = connect.await.unwrap() else {
                panic!("login was not cancelled")
            };
            assert!(
                matches!(err.downcast_ref(), Some(LoginError::Cancelled)),
                "{err:#}"
            );
            // Background reconnects do not reopen the login.
            let Err(err) = pool.client(Some("ctx")).await else {
                panic!("a blocked login ran")
            };
            assert!(
                matches!(err.downcast_ref(), Some(LoginError::Cancelled)),
                "{err:#}"
            );
            assert_eq!(runs(&counter), 1);
            assert!(pool.cancels.lock().unwrap().is_empty());
        });
    }

    #[test]
    fn auth_failure_ends_the_stream() {
        let status = kube::core::Status::failure("Unauthorized", "Unauthorized").with_code(401);
        let items: Vec<Result<u8, kube::Error>> =
            vec![Ok(1), Err(kube::Error::Api(Box::new(status))), Ok(2)];
        let out: Vec<_> =
            futures::executor::block_on(until_auth_failure(stream::iter(items)).collect());
        assert_eq!(out.len(), 2);
        assert!(out[1].is_err());

        let other = kube::core::Status::failure("Forbidden", "Forbidden").with_code(403);
        let items: Vec<Result<u8, kube::Error>> =
            vec![Err(kube::Error::Api(Box::new(other))), Ok(2)];
        let out: Vec<_> =
            futures::executor::block_on(until_auth_failure(stream::iter(items)).collect());
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn rebuilds_back_off_until_streams_last() {
        assert_eq!(
            next_delay(Duration::from_secs(1), Duration::ZERO),
            MIN_REBUILD
        );
        assert_eq!(
            next_delay(Duration::from_secs(1), Duration::from_secs(8)),
            Duration::from_secs(16)
        );
        assert_eq!(next_delay(Duration::from_secs(1), MAX_REBUILD), MAX_REBUILD);
        assert_eq!(next_delay(STABLE, MAX_REBUILD), Duration::ZERO);
    }

    #[test]
    fn expired_oidc_token_without_refresh_is_explained() {
        // id-token {"alg":"none"}.{"exp":1}: long expired.
        let yaml = r"
apiVersion: v1
kind: Config
clusters:
- name: c
  cluster: { server: http://127.0.0.1:1 }
users:
- name: u
  user:
    auth-provider:
      name: oidc
      config:
        client-id: k8s
        id-token: eyJhbGciOiJub25lIn0.eyJleHAiOjF9.x
        idp-issuer-url: http://127.0.0.1:1
        refresh-token: r
contexts:
- name: ctx
  context: { cluster: c, user: u }
";
        let pool = ClientPool::default();
        let err = rt().block_on(async {
            install_default(&pool, Kubeconfig::from_yaml(yaml).unwrap()).await;
            pool.probe("ctx").await.unwrap_err()
        });
        let msg = format!("{err:#}");
        assert!(
            msg.starts_with("OIDC id-token expired and could not be refreshed"),
            "{msg}"
        );
    }

    #[test]
    fn missing_exec_plugin_is_explained() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = ClientPool::default();
        let kc = Kubeconfig::from_yaml(MISSING_PLUGIN).unwrap();
        let err = rt.block_on(async {
            install_default(&pool, kc).await;
            pool.probe("ctx").await.unwrap_err()
        });
        let msg = format!("{err:#}");
        assert!(
            msg.starts_with("auth plugin `orlens-test-no-such-plugin` not found on PATH"),
            "{msg}"
        );
    }

    #[test]
    fn kubeconfig_for_picks_context_and_namespace() {
        rt().block_on(async {
            let pool = ClientPool::default();
            install_default(&pool, Kubeconfig::from_yaml(MISSING_PLUGIN).unwrap()).await;
            let kc = pool
                .kubeconfig_for("ctx", Some("team".into()))
                .await
                .unwrap();
            assert_eq!(kc.current_context.as_deref(), Some("ctx"));
            let ns = kc.contexts[0]
                .context
                .as_ref()
                .unwrap()
                .namespace
                .as_deref();
            assert_eq!(ns, Some("team"));
            // What a terminal's kubectl reads must load back.
            let yaml = serde_yaml_ng::to_string(&kc).unwrap();
            let back = Kubeconfig::from_yaml(&yaml).unwrap();
            assert_eq!(back.current_context.as_deref(), Some("ctx"));
            assert!(pool.kubeconfig_for("nope", None).await.is_err());
        });
    }
}
