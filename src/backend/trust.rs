//! Which auth commands from loaded kubeconfigs the user agreed to run.
//!
//! A kubeconfig user with an exec plugin (or `auth-provider: gcp` with a
//! `cmd-path`) runs a program on this machine when its context connects.
//! For the default kubeconfig that is what kubectl does too; for a
//! kubeconfig pasted or loaded in orlens it would mean "open someone's
//! kubeconfig, run their binary". Such users need trust first, given either
//! for the exact auth block in one file (a pin: any edit asks again) or for
//! the whole source the file came from (every file in it, now and later).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kube::config::{AuthInfo, Kubeconfig};
use serde::Serialize;

/// Where a kubeconfig user entry was defined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The default kubeconfig (`KUBECONFIG` or `~/.kube/config`): trusted.
    Default,
    /// A kubeconfig file, loaded through `source`.
    File { file: PathBuf, source: SourceRef },
    /// Pasted YAML kept in memory (no store); `hash` identifies its text.
    Raw { hash: u64 },
}

/// The loaded source a kubeconfig file came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRef {
    File(PathBuf),
    Folder(PathBuf),
    /// A pasted kubeconfig saved in the store folder (this file).
    Pasted(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunKind {
    /// `user.exec`.
    Exec,
    /// `user.auth-provider: gcp` with `cmd-path`.
    GcpCmd,
}

/// The program a user's auth runs, as the kubeconfig writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthRun {
    pub kind: RunKind,
    pub command: String,
    /// `command` resolved on the search path, when it was bare.
    pub resolved: Option<String>,
    pub args: Vec<String>,
    /// Environment the kubeconfig sets for it, in order.
    pub env: Vec<(String, String)>,
}

impl AuthRun {
    /// The command line, for showing: resolved command, then args.
    pub fn command_line(&self) -> String {
        let mut s = self
            .resolved
            .clone()
            .unwrap_or_else(|| self.command.clone());
        for a in &self.args {
            s.push(' ');
            s.push_str(a);
        }
        s
    }

    /// OIDC issuer URL from kubelogin's `--oidc-issuer-url`.
    pub fn issuer(&self) -> Option<&str> {
        flag(&self.args, "--oidc-issuer-url")
    }

    /// OIDC client ID from kubelogin's `--oidc-client-id`.
    pub fn client_id(&self) -> Option<&str> {
        flag(&self.args, "--oidc-client-id")
    }
}

/// Value of `--name=value` or `--name value` in `args`.
fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == name {
            return it.next().map(String::as_str);
        }
        if let Some(v) = a.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Some(v);
        }
    }
    None
}

/// What `info` runs to authenticate, if anything.
pub fn auth_run(info: Option<&AuthInfo>) -> Option<AuthRun> {
    let info = info?;
    if let Some(exec) = &info.exec
        && let Some(command) = &exec.command
    {
        let env = exec
            .env
            .iter()
            .flatten()
            .map(|e| {
                (
                    e.get("name").cloned().unwrap_or_default(),
                    e.get("value").cloned().unwrap_or_default(),
                )
            })
            .collect();
        return Some(AuthRun {
            kind: RunKind::Exec,
            command: command.clone(),
            resolved: None,
            args: exec.args.clone().unwrap_or_default(),
            env,
        });
    }
    let provider = info.auth_provider.as_ref().filter(|p| p.name == "gcp")?;
    let command = provider.config.get("cmd-path")?;
    // kube splits `cmd-args` on single spaces.
    let args = provider
        .config
        .get("cmd-args")
        .map_or_default(|a| a.trim().split(' ').map(str::to_owned).collect());
    Some(AuthRun {
        kind: RunKind::GcpCmd,
        command: command.clone(),
        resolved: None,
        args,
        env: Vec::new(),
    })
}

/// A user whose auth runs a program, and how to trust it.
#[derive(Clone, Debug)]
pub struct Gate {
    pub origin: Origin,
    pub run: AuthRun,
    /// Trust key of this exact auth block in this file.
    pub pin: String,
    /// Trust key of the whole source; `None` for in-memory pasted YAML.
    pub source: Option<String>,
    /// Trust key of the folder holding the file, for a kubeconfig loaded
    /// as a single file; `None` otherwise.
    pub folder: Option<String>,
}

/// Users whose auth runs a program, by user name.
pub type Gates = HashMap<String, Gate>;

impl Gate {
    /// `None` if `info` runs nothing.
    pub fn new(origin: Origin, user: &str, info: Option<&AuthInfo>) -> Option<Self> {
        let run = auth_run(info)?;
        let pin = pin_key(&origin, user, &run);
        let source = source_key(&origin);
        let folder = folder_key(&origin);
        Some(Self {
            origin,
            run,
            pin,
            source,
            folder,
        })
    }

    /// The prompt for connecting `context` as `user`.
    pub fn request(&self, context: &str, user: &str) -> TrustRequest {
        TrustRequest {
            context: context.to_owned(),
            user: user.to_owned(),
            location: describe(&self.origin),
            source_label: source_label(&self.origin),
            run: self.run.clone(),
            pin: self.pin.clone(),
            source: self.source.clone(),
            folder_label: folder_label(&self.origin),
            folder: self.folder.clone(),
        }
    }

    /// Whether any of this gate's keys is in `trusted`.
    pub fn trusted_by(&self, trusted: &HashSet<String>) -> bool {
        [Some(&self.pin), self.source.as_ref(), self.folder.as_ref()]
            .into_iter()
            .flatten()
            .any(|k| trusted.contains(k))
    }
}

/// Record, for every user in `kc` not defined earlier, where it came
/// from. Users are matched by name, first definition winning, as
/// `Kubeconfig::merge` does.
pub fn note(gates: &mut Gates, seen: &mut HashSet<String>, kc: &Kubeconfig, origin: &Origin) {
    for a in &kc.auth_infos {
        if seen.insert(a.name.clone())
            && let Some(g) = Gate::new(origin.clone(), &a.name, a.auth_info.as_ref())
        {
            gates.insert(a.name.clone(), g);
        }
    }
}

/// Fill in each gate's resolved command from the prepared kubeconfig.
pub fn resolve(gates: &mut Gates, prepared: &Kubeconfig) {
    for a in &prepared.auth_infos {
        if let Some(g) = gates.get_mut(&a.name)
            && let Some(run) = auth_run(a.auth_info.as_ref())
            && run.command != g.run.command
        {
            g.run.resolved = Some(run.command);
        }
    }
}

/// The user that `context` authenticates as.
pub fn context_user<'a>(kc: &'a Kubeconfig, context: &str) -> Option<&'a str> {
    kc.contexts
        .iter()
        .find(|c| c.name == context)
        .and_then(|c| c.context.as_ref())
        .and_then(|c| c.user.as_deref())
}

/// `user`'s auth info in `kc` (the first entry, as kube looks it up).
pub fn user_info<'a>(kc: &'a Kubeconfig, user: &str) -> Option<&'a AuthInfo> {
    kc.auth_infos
        .iter()
        .find(|a| a.name == user)
        .and_then(|a| a.auth_info.as_ref())
}

/// How much a trust decision covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustScope {
    /// This auth block in this file; asks again if it changes.
    Pin,
    /// Everything in the source the file came from.
    Source,
    /// Every kubeconfig in the folder holding the file, for a kubeconfig
    /// loaded as a single file.
    Folder,
}

/// Asking the user whether `context` may run its auth program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustRequest {
    pub context: String,
    pub user: String,
    /// Where the user entry is defined, for showing.
    pub location: String,
    /// The source "always trust" covers, for its button; `None` when it
    /// cannot be always trusted.
    pub source_label: Option<String>,
    pub run: AuthRun,
    pub pin: String,
    pub source: Option<String>,
    /// The folder "always trust the folder" covers, for its button; `None`
    /// when not offered.
    pub folder_label: Option<String>,
    pub folder: Option<String>,
}

/// A context's auth would run a program the user has not trusted yet.
#[derive(Clone, Debug)]
pub struct TrustRequired(pub Arc<TrustRequest>);

impl std::fmt::Display for TrustRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "context {} wants to run `{}` from {}, which is not trusted yet",
            self.0.context,
            self.0.run.command_line(),
            self.0.location
        )
    }
}

impl std::error::Error for TrustRequired {}

/// The trust request in `err`'s chain, if any.
pub fn trust_request(err: &anyhow::Error) -> Option<Arc<TrustRequest>> {
    err.chain()
        .find_map(|e| e.downcast_ref::<TrustRequired>())
        .map(|t| t.0.clone())
}

fn canon(p: &Path) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[derive(Serialize)]
struct PinKey<'a> {
    pin: PinBody<'a>,
}

#[derive(Serialize)]
struct PinBody<'a> {
    origin: String,
    user: &'a str,
    kind: RunKind,
    command: &'a str,
    args: &'a [String],
    env: &'a [(String, String)],
}

#[derive(Serialize)]
struct SourceKey {
    source: String,
}

fn pin_key(origin: &Origin, user: &str, run: &AuthRun) -> String {
    let origin = match origin {
        Origin::Default => "default".to_owned(),
        Origin::File { file, .. } => canon(file),
        Origin::Raw { hash } => format!("raw:{hash:016x}"),
    };
    let key = PinKey {
        pin: PinBody {
            origin,
            user,
            kind: run.kind,
            command: &run.command,
            args: &run.args,
            env: &run.env,
        },
    };
    serde_json::to_string(&key).unwrap_or_default()
}

fn source_key(origin: &Origin) -> Option<String> {
    let Origin::File { source, .. } = origin else {
        return None;
    };
    Some(source_ref_key(source))
}

/// For a kubeconfig loaded as a single file, the trust key of the folder
/// holding it. It is the key a folder source of that folder has, so
/// trusting either covers both. Not offered for pasted kubeconfigs: that
/// would trust every later paste.
fn folder_key(origin: &Origin) -> Option<String> {
    let Origin::File {
        source: SourceRef::File(p),
        ..
    } = origin
    else {
        return None;
    };
    file_folder_key(p)
}

/// The trust key of the folder holding kubeconfig file `file`.
fn file_folder_key(file: &Path) -> Option<String> {
    // The folder the user sees the file in, even if it is a symlink.
    let dir = std::path::absolute(file).ok()?.parent()?.to_path_buf();
    Some(source_ref_key(&SourceRef::Folder(dir)))
}

/// Every trust key that covers all of `source`: its own and, for a single
/// file, its folder's.
pub fn covering_keys(source: &SourceRef) -> Vec<String> {
    let folder = match source {
        SourceRef::File(p) => file_folder_key(p),
        SourceRef::Folder(_) | SourceRef::Pasted(_) => None,
    };
    std::iter::once(source_ref_key(source))
        .chain(folder)
        .collect()
}

/// The trust key that covers all of `source`.
pub fn source_ref_key(source: &SourceRef) -> String {
    let source = match source {
        SourceRef::File(p) => format!("file:{}", canon(p)),
        SourceRef::Folder(p) => format!("folder:{}", canon(p)),
        SourceRef::Pasted(p) => format!("pasted:{}", canon(p)),
    };
    serde_json::to_string(&SourceKey { source }).unwrap_or_default()
}

/// Whether trust key `key` belongs to `source`: a key covering it (for a
/// single file, its folder's too), or a pin on a file it holds.
pub fn key_belongs_to(key: &str, source: &SourceRef) -> bool {
    if covering_keys(source).iter().any(|k| k == key) {
        return true;
    }
    let Some(origin) = serde_json::from_str::<serde_json::Value>(key)
        .ok()
        .and_then(|v| v["pin"]["origin"].as_str().map(PathBuf::from))
    else {
        return false;
    };
    match source {
        SourceRef::File(p) | SourceRef::Pasted(p) => origin == Path::new(&canon(p)),
        SourceRef::Folder(d) => origin.parent() == Some(Path::new(&canon(d))),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn describe(origin: &Origin) -> String {
    match origin {
        Origin::Default => "the default kubeconfig".to_owned(),
        Origin::File { file, source } => match source {
            SourceRef::File(_) => format!("kubeconfig {}", file.display()),
            SourceRef::Folder(d) => format!("folder {}, file {}", d.display(), file_name(file)),
            SourceRef::Pasted(_) => format!("pasted kubeconfig {}", file_name(file)),
        },
        Origin::Raw { .. } => "a pasted kubeconfig".to_owned(),
    }
}

fn folder_label(origin: &Origin) -> Option<String> {
    let Origin::File {
        source: SourceRef::File(p),
        ..
    } = origin
    else {
        return None;
    };
    let file = std::path::absolute(p).ok()?;
    Some(format!("folder {}", file.parent()?.display()))
}

fn source_label(origin: &Origin) -> Option<String> {
    let Origin::File { source, .. } = origin else {
        return None;
    };
    Some(match source {
        SourceRef::File(p) => format!("kubeconfig {}", p.display()),
        SourceRef::Folder(d) => format!("folder {}", d.display()),
        SourceRef::Pasted(p) => format!("pasted kubeconfig {}", file_name(p)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(yaml: &str) -> AuthInfo {
        serde_yaml_ng::from_str(yaml).unwrap()
    }

    const EXEC: &str = r"
exec:
  apiVersion: client.authentication.k8s.io/v1beta1
  command: kubectl
  args: [oidc-login, get-token, --oidc-issuer-url=https://idp.example, --oidc-client-id, k8s]
  env: [{ name: A, value: '1' }]
";

    fn origin() -> Origin {
        Origin::File {
            file: "/k/a.yaml".into(),
            source: SourceRef::Folder("/k".into()),
        }
    }

    #[test]
    fn exec_run_and_oidc_flags() {
        let run = auth_run(Some(&info(EXEC))).unwrap();
        assert_eq!(run.kind, RunKind::Exec);
        assert_eq!(run.command, "kubectl");
        assert_eq!(run.env, [("A".to_owned(), "1".to_owned())]);
        assert_eq!(run.issuer(), Some("https://idp.example"));
        assert_eq!(run.client_id(), Some("k8s"));
        assert!(
            run.command_line()
                .starts_with("kubectl oidc-login get-token")
        );
    }

    #[test]
    fn gcp_cmd_path_runs_and_token_only_does_not() {
        let gcp = info(
            "auth-provider: { name: gcp, config: { cmd-path: /usr/bin/gcloud, cmd-args: config config-helper } }",
        );
        let run = auth_run(Some(&gcp)).unwrap();
        assert_eq!(run.kind, RunKind::GcpCmd);
        assert_eq!(run.args, ["config", "config-helper"]);
        assert_eq!(auth_run(Some(&info("auth-provider: { name: gcp }"))), None);
        assert_eq!(
            auth_run(Some(&info(
                "auth-provider: { name: oidc, config: { client-id: k } }"
            ))),
            None
        );
        assert_eq!(auth_run(Some(&info("token: t"))), None);
    }

    #[test]
    fn pin_changes_with_the_auth_block_only() {
        let pin = |yaml: &str| Gate::new(origin(), "u", Some(&info(yaml))).unwrap().pin;
        let base = pin(EXEC);
        assert_eq!(base, pin(EXEC));
        assert_ne!(base, pin(&EXEC.replace("get-token", "get-tokens")));
        assert_ne!(base, pin(&EXEC.replace("value: '1'", "value: '2'")));
        assert_ne!(base, pin(&EXEC.replace("command: kubectl", "command: sh")));
        let g = Gate::new(origin(), "u", Some(&info(EXEC))).unwrap();
        assert_ne!(
            base,
            Gate::new(origin(), "v", Some(&info(EXEC))).unwrap().pin
        );
        let mut resolved = g.run.clone();
        resolved.resolved = Some("/usr/bin/kubectl".into());
        assert_eq!(pin_key(&g.origin, "u", &resolved), base);
    }

    #[test]
    fn keys_belong_to_their_source() {
        let g = Gate::new(origin(), "u", Some(&info(EXEC))).unwrap();
        let folder = SourceRef::Folder("/k".into());
        assert_eq!(g.source.as_deref(), Some(source_ref_key(&folder).as_str()));
        assert!(key_belongs_to(&g.pin, &folder));
        assert!(key_belongs_to(&source_ref_key(&folder), &folder));
        assert!(key_belongs_to(&g.pin, &SourceRef::File("/k/a.yaml".into())));
        assert!(!key_belongs_to(&g.pin, &SourceRef::Folder("/other".into())));
        assert!(!key_belongs_to(
            &g.pin,
            &SourceRef::File("/k/b.yaml".into())
        ));
        let raw = Gate::new(Origin::Raw { hash: 7 }, "u", Some(&info(EXEC))).unwrap();
        assert_eq!(raw.source, None);
        assert_eq!(raw.request("c", "u").source_label, None);
    }
}
