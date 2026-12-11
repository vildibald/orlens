//! Tabs of the contexts window filled by commands of the user's: a list
//! command prints the tab's items, a fetch command hands out a kubeconfig
//! for one. What was listed and fetched is kept per tab under
//! `~/.orlens/tabs/<tab>/`, so contexts (and pins) survive a restart
//! without fetching again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use kube::config::Kubeconfig;

use super::kubeconfig::{self, TabSource, TabSourceKind};
use super::kubeconfig_store::write_atomic;
use super::node_command;
use super::tty_command::{self, Prompted};
use crate::settings::{ContextTab, TabCommand};

/// Longest a list or fetch command may run.
const TIMEOUT: Duration = Duration::from_secs(120);

/// What tab commands can use: `{name}` in the fetch command (the item),
/// `{tab}` in both. The help text must mention each.
#[cfg(test)]
pub const PLACEHOLDERS: &[(&str, &str)] = &[
    ("name", "The item to fetch (fetch command only)"),
    ("tab", "The tab's name"),
];

/// An example list command, shown in the help dialog and the docs.
pub const EXAMPLE_LIST: &str = "my-tool clusters --team {tab}";
/// An example fetch command, shown in the help dialog and the docs.
pub const EXAMPLE_FETCH: &str = "my-tool kubeconfig {name}";

/// The help dialog's sections (heading, text), also the outline of
/// `docs/context-tabs.md`.
pub const HELP: &[(&str, &str)] = &[
    (
        "List command",
        "Prints the tab's items, one per line. Blank lines, lines starting with # and \
         repeats are skipped. It may use {tab}, the tab's name.",
    ),
    (
        "Fetch command",
        "Runs for one item, which fills {name}; {tab} is the tab's name. Both are \
         shell-quoted. It prints the path of a kubeconfig file (its last line), or the \
         kubeconfig YAML itself, which orlens keeps in ~/.orlens/tabs/. Printing neither \
         is an error. Both commands run on this machine with /bin/sh -c and may take up \
         to two minutes.",
    ),
    (
        "Names",
        "Fetched kubeconfigs are scoped to their item: users and clusters become \
         item/name, and a context keeps its name if it contains the item, else becomes the \
         item (or item/name when there are several). A context whose name is already \
         loaded elsewhere becomes tab/name.",
    ),
    (
        "Fetch on connect",
        "When on (the default), the kubeconfig is fetched again each time one of its \
         contexts is opened, unless it was fetched in the last 30 seconds. Use it to renew \
         short-lived credentials. When off, an item is fetched when first clicked, or by \
         Fetch all again / Fetch kubeconfig again.",
    ),
    (
        "Passwords",
        "Each command has a terminal of its own. If a tool asks for a password there \
         (ssh, sudo, git), orlens asks you, types it in and runs the command again. It is \
         kept until orlens quits, or saved in settings.toml as list_password / \
         fetch_password if you tick Save in settings or fill in the password field. Saved \
         passwords are only base64-encoded, not encrypted.",
    ),
];

/// A command tab's items and the kubeconfig fetched for each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabState {
    /// As the list command last printed them.
    pub items: Vec<String>,
    pub fetched: BTreeMap<String, PathBuf>,
}

impl TabState {
    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let mut cols = line.splitn(3, '\t');
            match (cols.next(), cols.next(), cols.next()) {
                (Some("item"), Some(item), None) if !item.is_empty() => {
                    s.items.push(item.to_owned());
                }
                (Some("fetched"), Some(item), Some(path)) if !item.is_empty() => {
                    s.fetched.insert(item.to_owned(), PathBuf::from(path));
                }
                _ => {}
            }
        }
        s
    }

    fn format(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::from("# orlens context tab: listed items and fetched kubeconfigs\n");
        for i in &self.items {
            let _ = writeln!(out, "item\t{i}");
        }
        for (i, p) in &self.fetched {
            let _ = writeln!(out, "fetched\t{i}\t{}", p.display());
        }
        out
    }
}

/// Where tab `name`'s state lives under `tabs_dir`: its name with
/// anything but letters, digits, `.`, `-` and `_` made `_`.
pub fn tab_dir(tabs_dir: &Path, name: &str) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    tabs_dir.join(if safe.starts_with('.') || safe.is_empty() {
        format!("_{safe}")
    } else {
        safe
    })
}

/// Tab `name`'s saved state; empty if there is none.
pub fn read_state(tabs_dir: &Path, name: &str) -> TabState {
    std::fs::read_to_string(tab_dir(tabs_dir, name).join("state"))
        .map_or_default(|t| TabState::parse(&t))
}

/// Save tab `name`'s state.
///
/// # Errors
/// If it cannot be written.
pub fn write_state(tabs_dir: &Path, name: &str, state: &TabState) -> Result<()> {
    write_atomic(&tab_dir(tabs_dir, name), "state", state.format().as_bytes())
}

/// The sources `tabs` add: each folder tab's folder, and each command
/// tab's fetched kubeconfigs (`states` by tab name).
pub fn sources(tabs: &[ContextTab], states: &BTreeMap<String, TabState>) -> Vec<TabSource> {
    let mut out = Vec::new();
    for t in tabs {
        if let Some(dir) = t.folder_path() {
            out.push(TabSource {
                tab: t.name.clone(),
                kind: TabSourceKind::Folder(dir),
            });
        } else if let Some(state) = states.get(&t.name) {
            out.extend(state.fetched.iter().map(|(item, path)| TabSource {
                tab: t.name.clone(),
                kind: TabSourceKind::Fetched {
                    item: item.clone(),
                    path: path.clone(),
                },
            }));
        }
    }
    out
}

/// Check a tab's commands: the list command may use `{tab}`, the fetch
/// command `{name}` and `{tab}`.
///
/// # Errors
/// Saying what is wrong.
pub fn validate(list: &str, fetch: &str) -> Result<()> {
    node_command::validate_with(list, &["tab"]).context("list command")?;
    node_command::validate_with(fetch, &["name", "tab"]).context("fetch command")?;
    Ok(())
}

/// A tab's command asked for a password: none was given, or the one given
/// was not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretRequired {
    pub tab: String,
    pub command: TabCommand,
    /// What it asked, e.g. `user@host's password:`.
    pub prompt: String,
    pub rejected: bool,
}

impl std::fmt::Display for SecretRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = if self.rejected {
            "did not accept the password"
        } else {
            "asks for a password"
        };
        write!(
            f,
            "the {} command of tab {} {what} ({})",
            self.command.label(),
            self.tab,
            self.prompt
        )
    }
}

impl std::error::Error for SecretRequired {}

/// The password `err` (or what caused it) asks for, if that is why it
/// failed.
pub fn secret_request(err: &anyhow::Error) -> Option<SecretRequired> {
    err.chain()
        .find_map(|e| e.downcast_ref::<SecretRequired>())
        .cloned()
}

/// Run tab `tab`'s list command, answering a password prompt with `secret`:
/// its items, in order, without duplicates.
///
/// # Errors
/// If the tab has no list command, or it fails or times out;
/// [`SecretRequired`] if it wants a password.
pub async fn list(tab: &ContextTab, secret: Option<&str>) -> Result<Vec<String>> {
    let cmd = tab
        .list_command
        .as_deref()
        .with_context(|| format!("tab {} has no list command", tab.name))?;
    let line = node_command::expand_with(cmd, &["tab"], |_| Some(tab.name.as_str()))?;
    let out = run(&line, &tab.name, TabCommand::List, secret)
        .await
        .context("list command")?;
    let mut items: Vec<String> = Vec::new();
    for item in out.lines().map(str::trim) {
        if !item.is_empty() && !item.starts_with('#') && !items.iter().any(|i| i == item) {
            items.push(item.to_owned());
        }
    }
    Ok(items)
}

/// Run tab `tab`'s fetch command for `item`, answering a password prompt
/// with `secret`: the kubeconfig it printed the path of, or the YAML it
/// printed, saved owner-only under `tab_dir`.
///
/// # Errors
/// If the tab has no fetch command, it fails or times out, or it printed
/// neither an existing file nor a kubeconfig with contexts;
/// [`SecretRequired`] if it wants a password.
pub async fn fetch(
    tab: &ContextTab,
    item: &str,
    tab_dir: &Path,
    secret: Option<&str>,
) -> Result<PathBuf> {
    let cmd = tab
        .fetch_command
        .as_deref()
        .with_context(|| format!("tab {} has no fetch command", tab.name))?;
    let line = node_command::expand_with(cmd, &["name", "tab"], |n| match n {
        "name" => Some(item),
        _ => Some(tab.name.as_str()),
    })?;
    let out = run(&line, &tab.name, TabCommand::Fetch, secret)
        .await
        .with_context(|| format!("fetching {item}"))?;
    if let Some(last) = out.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        let path = expand_home(last);
        if path.is_file() {
            return Ok(path);
        }
    }
    let kc = Kubeconfig::from_yaml(&out)
        .ok()
        .filter(|k| !k.contexts.is_empty());
    if kc.is_none() {
        bail!("fetching {item}: printed neither a kubeconfig file nor kubeconfig YAML");
    }
    let dir = tab_dir.to_owned();
    let name = format!("{}.yaml", tab_dir_name(item));
    tokio::task::spawn_blocking(move || {
        write_atomic(&dir, &name, out.as_bytes())?;
        Ok(dir.join(name))
    })
    .await
    .context("kubeconfig writer panicked")?
}

/// `item` as a file name.
fn tab_dir_name(item: &str) -> String {
    tab_dir(Path::new(""), item).display().to_string()
}

/// The context to open after fetching `path` for `item`: its current
/// context (else its first), as orlens names it.
pub fn context_to_open(path: &Path, item: &str) -> Option<String> {
    let kc = kubeconfig::scope_kubeconfig(Kubeconfig::read_from(path).ok()?, item);
    kc.current_context
        .filter(|c| kc.contexts.iter().any(|n| &n.name == c))
        .or_else(|| kc.contexts.first().map(|c| c.name.clone()))
}

/// `p` with a leading `~/` made the home folder.
fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) if !home.is_empty() => PathBuf::from(home).join(rest),
        _ => PathBuf::from(p),
    }
}

/// Run `line` for tab `tab`'s `command`, answering a password prompt with
/// `secret`: its standard output.
///
/// # Errors
/// [`SecretRequired`] if it asks for a password there is none of (or
/// that was not accepted); else if it fails or times out.
async fn run(line: &str, tab: &str, command: TabCommand, secret: Option<&str>) -> Result<String> {
    let path = std::env::join_paths(kubeconfig::search_path())
        .unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default());
    tty_command::run(line, path, secret, TIMEOUT)
        .await
        .map_err(|e| match e.downcast::<Prompted>() {
            Ok(p) => SecretRequired {
                tab: tab.to_owned(),
                command,
                prompt: p.prompt,
                rejected: p.rejected,
            }
            .into(),
            Err(e) => e,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(list: &str, fetch: &str) -> ContextTab {
        ContextTab {
            name: "team a".into(),
            list_command: Some(list.into()),
            fetch_command: Some(fetch.into()),
            ..ContextTab::default()
        }
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("orlens-context-tabs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const KC: &str = "apiVersion: v1\nkind: Config\ncurrent-context: c\nclusters:\n- name: k\n  cluster: { server: https://k.example }\nusers:\n- name: u\n  user: { token: t }\ncontexts:\n- name: c\n  context: { cluster: k, user: u }\n";

    #[tokio::test]
    async fn list_skips_blanks_comments_and_repeats() {
        let t = tab(
            "printf '# items of %s\\n\\none\\n two \\none\\n' {tab}",
            "true",
        );
        assert_eq!(list(&t, None).await.unwrap(), ["one", "two"]);
    }

    #[tokio::test]
    async fn failures_say_why() {
        let t = tab("echo partial; echo 'no such region' >&2; exit 3", "true");
        let e = format!("{:#}", list(&t, None).await.unwrap_err());
        assert!(e.contains("no such region"), "{e}");
    }

    #[tokio::test]
    async fn fetch_takes_a_path_or_yaml() {
        let dir = tmp_dir("fetch");
        let file = dir.join("given.kubeconfig");
        std::fs::write(&file, KC).unwrap();
        let by_path = tab("true", &format!("echo noise; echo {}", file.display()));
        assert_eq!(fetch(&by_path, "x", &dir, None).await.unwrap(), file);

        let by_yaml = tab("true", &format!("printf '%s' '{KC}'"));
        let saved = fetch(&by_yaml, "prod/api", &dir, None).await.unwrap();
        assert_eq!(saved, dir.join("prod_api.yaml"));
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), KC);
        assert_eq!(
            context_to_open(&saved, "prod-api").as_deref(),
            Some("prod-api")
        );

        let neither = tab("true", "echo {name}");
        assert!(fetch(&neither, "x", &dir, None).await.is_err());
    }

    #[test]
    fn state_round_trips_and_names_are_safe() {
        let dir = tmp_dir("state");
        let mut s = TabState {
            items: vec!["a".into(), "b c".into()],
            ..TabState::default()
        };
        s.fetched.insert("a".into(), "/x/a.kubeconfig".into());
        write_state(&dir, "../team", &s).unwrap();
        assert_eq!(read_state(&dir, "../team"), s);
        assert_eq!(tab_dir(&dir, "../team"), dir.join("_.._team"));
        assert_eq!(read_state(&dir, "other"), TabState::default());
    }

    #[test]
    fn sources_follow_the_tabs() {
        let folder = ContextTab {
            name: "f".into(),
            folder: Some("/kube".into()),
            ..ContextTab::default()
        };
        let cmd = tab("l", "f {name}");
        let mut states = BTreeMap::new();
        let mut s = TabState::default();
        s.fetched.insert("one".into(), "/x/one".into());
        states.insert(cmd.name.clone(), s);
        let got = sources(&[folder, cmd], &states);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].kind, TabSourceKind::Folder("/kube".into()));
        assert_eq!(
            got[1].kind,
            TabSourceKind::Fetched {
                item: "one".into(),
                path: "/x/one".into()
            }
        );
    }

    #[test]
    fn commands_are_checked() {
        assert!(validate("tool list {tab}", "tool fetch {name}").is_ok());
        assert!(validate("tool list {name}", "tool fetch {name}").is_err());
        assert!(validate("tool list", "").is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pool_lists_fetches_and_scopes_tab_contexts() {
        use crate::backend::ClientPool;
        let dir = tmp_dir("pool");
        // A tool that keeps one kubeconfig per item in its own folder.
        let tool = dir.join("tool");
        std::fs::create_dir_all(&tool).unwrap();
        for item in ["east-api", "east-reg"] {
            std::fs::write(tool.join(format!("{item}.kubeconfig")), KC).unwrap();
        }
        let tab = ContextTab {
            name: format!("team-{}", std::process::id()),
            list_command: Some("printf 'east-api\\neast-reg\\n'".into()),
            fetch_command: Some(format!("echo {}/{{name}}.kubeconfig", tool.display())),
            node_shell: Some("ssh".into()),
            ..ContextTab::default()
        };
        let pool = ClientPool::isolated();
        let summary = pool.set_tabs(vec![tab.clone()]).await.unwrap();
        assert_eq!(summary.contexts.len(), 0);
        let items = pool.tab_items(tab.name.clone(), true).await.unwrap();
        assert_eq!(items, ["east-api", "east-reg"]);
        assert_eq!(
            pool.tab_items(tab.name.clone(), false).await.unwrap(),
            items
        );

        let (_, open) = pool
            .fetch_tab_item(tab.name.clone(), "east-api".into())
            .await
            .unwrap();
        assert_eq!(open.as_deref(), Some("east-api"));
        let (summary, _) = pool
            .fetch_tab_item(tab.name.clone(), "east-reg".into())
            .await
            .unwrap();
        let names: Vec<_> = summary.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["east-api", "east-reg"]);
        let origin = summary.contexts[0].tab.clone().unwrap();
        assert_eq!(origin.tab, tab.name);
        assert_eq!(origin.item.as_deref(), Some("east-api"));
        // The context's file is the tool's, so commands can find files
        // kept next to it.
        let file = pool.context_file("east-api".into()).await.unwrap();
        assert_eq!(file.path, Some(tool.join("east-api.kubeconfig")));
        // Just fetched: connecting does not fetch again.
        assert!(pool.refetch_for("east-api".into()).await.unwrap().is_none());
        // Tab contexts are not deleted one by one.
        assert!(pool.delete_context("east-api".into()).await.is_err());

        // The whole tab fetches again; an item that fails is reported and
        // keeps its last kubeconfig.
        let (summary, failed) = pool.refetch_tab(tab.name.clone()).await.unwrap();
        assert_eq!(failed.len(), 0);
        assert_eq!(summary.contexts.len(), 2);
        std::fs::remove_file(tool.join("east-reg.kubeconfig")).unwrap();
        let mut broken = tab.clone();
        broken.fetch_command = Some(format!(
            "test -e {0}/{{name}}.kubeconfig && echo {0}/{{name}}.kubeconfig",
            tool.display()
        ));
        pool.set_tabs(vec![broken]).await.unwrap();
        let (_, failed) = pool.refetch_tab(tab.name.clone()).await.unwrap();
        let failed: Vec<_> = failed.iter().map(|(item, _)| item.as_str()).collect();
        assert_eq!(failed, ["east-reg"]);

        // Gone from settings, its contexts go too.
        assert_eq!(pool.set_tabs(Vec::new()).await.unwrap().contexts.len(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_password_is_asked_for_then_used() {
        use crate::backend::ClientPool;
        use crate::settings::Secret;
        let dir = tmp_dir("secret");
        let kc = dir.join("locked.kubeconfig");
        std::fs::write(&kc, KC).unwrap();
        // Hands out the kubeconfig only to who types `s3cret` on its terminal.
        let fetch = format!(
            "printf 'Password: ' >/dev/tty; stty -echo </dev/tty; read p </dev/tty; \
             stty echo </dev/tty; echo >/dev/tty; [ \"$p\" = s3cret ] || \
             {{ echo 'Permission denied' >&2; exit 1; }}; echo {}",
            kc.display()
        );
        let mut t = tab("echo locked", &fetch);
        t.name = format!("secret-{}", std::process::id());
        let pool = ClientPool::isolated();
        pool.set_tabs(vec![t.clone()]).await.unwrap();
        let e = pool
            .fetch_tab_item(t.name.clone(), "locked".into())
            .await
            .unwrap_err();
        let req = secret_request(&e).expect("asks for a password");
        assert_eq!(
            (req.command, req.prompt.as_str()),
            (TabCommand::Fetch, "Password:")
        );
        assert!(!req.rejected);

        // Typed for this session.
        pool.set_session_secret(t.name.clone(), TabCommand::Fetch, Some("s3cret".into()))
            .await;
        let (summary, _) = pool
            .fetch_tab_item(t.name.clone(), "locked".into())
            .await
            .unwrap();
        assert_eq!(summary.contexts.len(), 1);

        // A different password saved in settings replaces the typed one.
        t.fetch_password = Some(Secret("wrong".into()));
        pool.set_tabs(vec![t.clone()]).await.unwrap();
        let e = pool.refetch_tab(t.name.clone()).await.unwrap_err();
        assert!(secret_request(&e).is_some_and(|r| r.rejected), "{e:#}");
    }

    #[test]
    fn help_matches_the_docs() {
        let docs = include_str!("../../docs/context-tabs.md");
        for (heading, text) in HELP {
            assert!(!heading.is_empty() && !text.is_empty());
        }
        for (name, _) in PLACEHOLDERS {
            let p = format!("{{{name}}}");
            assert!(HELP.iter().any(|(_, t)| t.contains(&p)), "{p}");
        }
        assert!(docs.contains(EXAMPLE_LIST) && docs.contains(EXAMPLE_FETCH));
        validate(EXAMPLE_LIST, EXAMPLE_FETCH).unwrap();
    }
}
