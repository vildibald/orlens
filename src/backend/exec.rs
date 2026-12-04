//! Interactive shells for the dock's shell tabs: a TTY `exec` into a pod's
//! container, and a node shell (a temporary privileged pod on the node whose
//! shell enters the host's namespaces).

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures::{SinkExt as _, Stream, StreamExt as _, stream};
use k8s_openapi::api::core::v1::{Container, Pod, PodSpec, SecurityContext, Toleration};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Status;
use kube::Api;
use kube::api::{
    AttachParams, AttachedProcess, DeleteParams, ObjectMeta, PostParams, TerminalSize,
};
use kube::runtime::wait::{await_condition, conditions};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

use super::ClientPool;

/// Most output bytes sent in one event.
const CHUNK: usize = 64 * 1024;
/// Where node-shell pods run.
pub const NODE_SHELL_NAMESPACE: &str = "kube-system";
const NODE_SHELL_IMAGE: &str = "busybox:1.36";
/// Longest wait for a node-shell pod to start (image pull included).
const NODE_SHELL_START: Duration = Duration::from_secs(60);
/// Label marking node-shell pods, for finding leftovers.
pub const NODE_SHELL_LABEL: &str = "orlens/node-shell";

/// Starts the best shell available: bash, else sh.
const SHELL: &str =
    "export TERM=xterm-256color; command -v bash >/dev/null 2>&1 && exec bash || exec sh";

/// A container to run a shell in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecTarget {
    pub context: String,
    pub namespace: String,
    pub pod: String,
    /// `None` lets the API server pick (only valid for single-container pods).
    pub container: Option<String>,
}

#[derive(Debug)]
pub enum ExecEvent {
    /// The session is attached.
    Connected,
    Output(Vec<u8>),
    /// The shell ended; `None` for a clean exit, else why.
    Exited(Option<String>),
    Error(String),
}

/// Command of a shell in a pod's container.
pub fn pod_shell() -> Vec<String> {
    vec!["sh".into(), "-c".into(), SHELL.into()]
}

/// Command of a shell on the node, run in a node-shell pod: enters PID 1's
/// namespaces, which with `hostPID` are the host's.
pub fn node_shell() -> Vec<String> {
    [
        "nsenter", "-t", "1", "-m", "-u", "-i", "-n", "-p", "--", "sh", "-c", SHELL,
    ]
    .map(String::from)
    .to_vec()
}

/// Run `command` with a TTY in `target`, `size` (columns, rows) to start.
/// Bytes from `input` go to its stdin, sizes from `resize` resize its TTY.
/// The stream ends after [`ExecEvent::Exited`] or [`ExecEvent::Error`];
/// dropping it closes the session. Must be polled on the tokio runtime.
pub fn session(
    pool: ClientPool,
    target: ExecTarget,
    command: Vec<String>,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    resize: mpsc::UnboundedReceiver<(u16, u16)>,
    size: (u16, u16),
) -> impl Stream<Item = ExecEvent> + Send {
    stream::once(async move {
        match connect(&pool, &target, command, size).await {
            Ok(s) => {
                let s = Session {
                    proc: s,
                    input,
                    resize,
                };
                stream::once(async { ExecEvent::Connected })
                    .chain(s.run())
                    .left_stream()
            }
            Err(e) => stream::iter([ExecEvent::Error(format!("{e:#}"))]).right_stream(),
        }
    })
    .flatten()
}

/// A running exec and the channels feeding it.
struct Session {
    proc: Attached,
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    resize: mpsc::UnboundedReceiver<(u16, u16)>,
}

/// An exec's halves, taken out of the [`AttachedProcess`], which is kept so
/// its task lives as long as the session.
struct Attached {
    _proc: AttachedProcess,
    stdin: tokio::io::WriteHalf<tokio::io::SimplexStream>,
    stdout: tokio::io::ReadHalf<tokio::io::SimplexStream>,
    size: futures::channel::mpsc::Sender<TerminalSize>,
    status: futures::future::BoxFuture<'static, Option<Status>>,
}

async fn connect(
    pool: &ClientPool,
    target: &ExecTarget,
    command: Vec<String>,
    (width, height): (u16, u16),
) -> Result<Attached> {
    let client = pool.client(Some(&target.context)).await?;
    let api: Api<Pod> = Api::namespaced(client, &target.namespace);
    let mut ap = AttachParams::interactive_tty();
    if let Some(c) = &target.container {
        ap = ap.container(c.clone());
    }
    let mut proc = api
        .exec(&target.pod, command, &ap)
        .await
        .with_context(|| format!("opening a shell in {}", target.pod))?;
    let (Some(stdin), Some(stdout), Some(mut size), Some(status)) = (
        proc.stdin(),
        proc.stdout(),
        proc.terminal_size(),
        proc.take_status(),
    ) else {
        bail!("the API server did not attach a terminal");
    };
    // Best effort: the shell starts at the server's default size otherwise.
    let _ = size.send(TerminalSize { width, height }).await;
    Ok(Attached {
        _proc: proc,
        stdin,
        stdout,
        size,
        status: Box::pin(status),
    })
}

impl Session {
    fn run(self) -> impl Stream<Item = ExecEvent> + Send {
        stream::unfold(Some(self), |s| async move {
            let mut s = s?;
            let ev = s.next().await;
            let done = matches!(ev, ExecEvent::Exited(_) | ExecEvent::Error(_));
            Some((ev, (!done).then_some(s)))
        })
    }

    /// Forward input and sizes until there is output or the shell ends.
    async fn next(&mut self) -> ExecEvent {
        let mut buf = vec![0; CHUNK];
        loop {
            tokio::select! {
                read = self.proc.stdout.read(&mut buf) => {
                    return match read {
                        Ok(0) => ExecEvent::Exited(exit_message((&mut self.proc.status).await)),
                        Ok(n) => {
                            buf.truncate(n);
                            ExecEvent::Output(buf)
                        }
                        Err(e) => ExecEvent::Error(format!("reading the shell: {e}")),
                    };
                }
                Some(bytes) = self.input.recv() => {
                    if let Err(e) = self.proc.stdin.write_all(&bytes).await {
                        return ExecEvent::Error(format!("writing to the shell: {e}"));
                    }
                }
                Some((width, height)) = self.resize.recv() => {
                    let _ = self.proc.size.send(TerminalSize { width, height }).await;
                }
            }
        }
    }
}

/// Why the shell ended, from the API server's status; `None` if cleanly.
fn exit_message(status: Option<Status>) -> Option<String> {
    let status = status?;
    if status.status.as_deref() == Some("Success") {
        return None;
    }
    status
        .message
        .filter(|m| !m.is_empty())
        .or(status.reason)
        .or_else(|| Some("the shell failed".into()))
}

/// Which pod a node shell starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NodeShellSpec {
    /// The built-in privileged busybox pod.
    #[default]
    Builtin,
    /// A pod of the user's, see [`custom_node_shell_pod`].
    Custom {
        manifest: String,
        /// Run instead of [`node_shell`].
        command: Option<Vec<String>>,
        /// Exec'd into instead of the first container.
        container: Option<String>,
    },
}

/// A running node-shell pod: where to exec, and what.
#[derive(Clone, Debug)]
pub struct NodeShell {
    pub target: ExecTarget,
    pub command: Vec<String>,
}

/// Start a node-shell pod as `spec` says on `node` and wait until it runs.
///
/// # Errors
/// If the manifest is invalid, or the pod cannot be created or does not
/// start in time; it is deleted then.
pub async fn create_node_shell(
    pool: ClientPool,
    context: String,
    node: String,
    spec: NodeShellSpec,
) -> Result<NodeShell> {
    let (pod, command, container) = match spec {
        NodeShellSpec::Builtin => (node_shell_pod(&node), None, None),
        NodeShellSpec::Custom {
            manifest,
            command,
            container,
        } => (custom_node_shell_pod(&manifest, &node)?, command, container),
    };
    let namespace = pod
        .metadata
        .namespace
        .clone()
        .unwrap_or_else(|| NODE_SHELL_NAMESPACE.into());
    let container = container.or_else(|| {
        pod.spec
            .as_ref()
            .and_then(|s| s.containers.first())
            .map(|c| c.name.clone())
    });
    let client = pool.client(Some(&context)).await?;
    let api: Api<Pod> = Api::namespaced(client, &namespace);
    let pod = api
        .create(&PostParams::default(), &pod)
        .await
        .with_context(|| format!("creating a node-shell pod in {namespace}"))?;
    let name = pod.metadata.name.context("created pod has no name")?;
    let running = tokio::time::timeout(
        NODE_SHELL_START,
        await_condition(api.clone(), &name, conditions::is_pod_running()),
    )
    .await;
    let failure = match running {
        Ok(Ok(_)) => None,
        Ok(Err(e)) => Some(anyhow!(e).context("waiting for the node-shell pod")),
        Err(_) => {
            let why = api.get(&name).await.ok().and_then(|p| waiting_reason(&p));
            Some(anyhow!(
                "node-shell pod {name} did not start within {}s{}",
                NODE_SHELL_START.as_secs(),
                why.map_or_default(|w| format!(": {w}"))
            ))
        }
    };
    if let Some(e) = failure {
        let _ = api
            .delete(&name, &DeleteParams::default().grace_period(0))
            .await;
        return Err(e);
    }
    Ok(NodeShell {
        target: ExecTarget {
            context,
            namespace,
            pod: name,
            container,
        },
        command: command.unwrap_or_else(node_shell),
    })
}

/// Why a pod's container is not running yet (e.g. `ImagePullBackOff`).
fn waiting_reason(pod: &Pod) -> Option<String> {
    let status = pod.status.as_ref()?;
    status
        .container_statuses
        .iter()
        .flatten()
        .find_map(|c| c.state.as_ref()?.waiting.as_ref()?.reason.clone())
        .or_else(|| status.reason.clone())
}

/// Delete node-shell pod `name` in `namespace` right away; one already
/// gone is fine.
///
/// # Errors
/// If the delete fails for another reason.
pub async fn delete_node_shell(
    pool: ClientPool,
    context: String,
    namespace: String,
    name: String,
) -> Result<()> {
    let client = pool.client(Some(&context)).await?;
    let api: Api<Pod> = Api::namespaced(client, &namespace);
    match api
        .delete(&name, &DeleteParams::default().grace_period(0))
        .await
    {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(s)) if s.code == 404 => Ok(()),
        Err(e) => Err(anyhow!(e).context(format!("deleting node-shell pod {name}"))),
    }
}

/// Prefix of the names of node-shell pods whose manifest names none.
const NODE_SHELL_PREFIX: &str = "orlens-node-shell-";

/// The labels every node-shell pod gets.
fn node_shell_labels() -> [(String, String); 2] {
    [
        ("app.kubernetes.io/managed-by".into(), "orlens".into()),
        (NODE_SHELL_LABEL.into(), "true".into()),
    ]
}

/// The built-in node-shell pod as YAML, without a node: what a custom
/// pod's manifest starts from.
pub fn builtin_node_shell_manifest() -> String {
    let mut pod = node_shell_pod("");
    if let Some(spec) = &mut pod.spec {
        spec.node_name = None;
    }
    // generateName becomes the name: custom manifests give a name prefix.
    pod.metadata.generate_name = None;
    pod.metadata.name = Some(NODE_SHELL_PREFIX.trim_end_matches('-').into());
    pod.metadata.labels = None;
    let yaml = serde_yaml_ng::to_string(&pod).unwrap_or_default();
    format!(
        "# orlens sets spec.nodeName and its labels, and makes metadata.name a\n\
         # generateName prefix; the namespace defaults to {NODE_SHELL_NAMESPACE}.\n{yaml}"
    )
}

/// The pod of `manifest` (a Pod in YAML) pinned to `node`: with its
/// `spec.nodeName`, the node-shell labels, a `generateName` from its name
/// (so shells don't collide) and [`NODE_SHELL_NAMESPACE`] if it names none.
///
/// # Errors
/// If `manifest` is not a Pod, or has no container.
pub fn custom_node_shell_pod(manifest: &str, node: &str) -> Result<Pod> {
    let mut pod: Pod = serde_yaml_ng::from_str(manifest).context("reading the pod manifest")?;
    let spec = pod.spec.get_or_insert_default();
    if spec.containers.is_empty() {
        bail!("the pod manifest has no containers");
    }
    spec.node_name = Some(node.into());
    let meta = &mut pod.metadata;
    meta.generate_name = Some(match meta.name.take() {
        Some(n) if !n.is_empty() => format!("{}-", n.trim_end_matches('-')),
        _ => meta
            .generate_name
            .take()
            .filter(|g| !g.is_empty())
            .unwrap_or_else(|| NODE_SHELL_PREFIX.into()),
    });
    if meta.namespace.as_deref().is_none_or(str::is_empty) {
        meta.namespace = Some(NODE_SHELL_NAMESPACE.into());
    }
    meta.labels
        .get_or_insert_default()
        .extend(node_shell_labels());
    Ok(pod)
}

/// A privileged pod pinned to `node`, sharing the host's PID, network and
/// IPC namespaces, that idles until a shell is exec'd into it.
fn node_shell_pod(node: &str) -> Pod {
    Pod {
        metadata: ObjectMeta {
            generate_name: Some(NODE_SHELL_PREFIX.into()),
            namespace: Some(NODE_SHELL_NAMESPACE.into()),
            labels: Some(BTreeMap::from(node_shell_labels())),
            ..ObjectMeta::default()
        },
        spec: Some(PodSpec {
            node_name: Some(node.into()),
            host_pid: Some(true),
            host_network: Some(true),
            host_ipc: Some(true),
            restart_policy: Some("Never".into()),
            termination_grace_period_seconds: Some(0),
            priority_class_name: Some("system-node-critical".into()),
            tolerations: Some(vec![Toleration {
                operator: Some("Exists".into()),
                ..Toleration::default()
            }]),
            containers: vec![Container {
                name: "shell".into(),
                image: Some(NODE_SHELL_IMAGE.into()),
                // Idles; a leftover pod (the app was killed) ends within a day.
                command: Some(vec!["sleep".into(), "86400".into()]),
                security_context: Some(SecurityContext {
                    privileged: Some(true),
                    ..SecurityContext::default()
                }),
                ..Container::default()
            }],
            ..PodSpec::default()
        }),
        ..Pod::default()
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
    use super::*;

    #[test]
    fn node_shell_pod_is_pinned_and_privileged() {
        let pod = node_shell_pod("worker-1");
        let spec = pod.spec.unwrap();
        assert_eq!(spec.node_name.as_deref(), Some("worker-1"));
        assert_eq!(spec.host_pid, Some(true));
        assert_eq!(spec.restart_policy.as_deref(), Some("Never"));
        assert_eq!(spec.termination_grace_period_seconds, Some(0));
        let tol = &spec.tolerations.unwrap()[0];
        assert_eq!(tol.operator.as_deref(), Some("Exists"));
        assert!(tol.key.is_none());
        let c = &spec.containers[0];
        assert_eq!(c.name, "shell");
        assert_eq!(c.security_context.as_ref().unwrap().privileged, Some(true));
        let labels = pod.metadata.labels.unwrap();
        assert_eq!(
            labels.get(NODE_SHELL_LABEL).map(String::as_str),
            Some("true")
        );
        assert_eq!(
            pod.metadata.namespace.as_deref(),
            Some(NODE_SHELL_NAMESPACE)
        );
    }

    #[test]
    fn custom_pod_is_pinned_and_labelled() {
        let manifest = "metadata:\n  name: debug\n  labels:\n    team: ops\n\
                        spec:\n  containers:\n  - name: tools\n    image: alpine\n";
        let pod = custom_node_shell_pod(manifest, "worker-2").unwrap();
        assert_eq!(pod.metadata.name, None);
        assert_eq!(pod.metadata.generate_name.as_deref(), Some("debug-"));
        assert_eq!(
            pod.metadata.namespace.as_deref(),
            Some(NODE_SHELL_NAMESPACE)
        );
        let labels = pod.metadata.labels.unwrap();
        assert_eq!(labels.get("team").map(String::as_str), Some("ops"));
        assert_eq!(
            labels.get(NODE_SHELL_LABEL).map(String::as_str),
            Some("true")
        );
        let spec = pod.spec.unwrap();
        assert_eq!(spec.node_name.as_deref(), Some("worker-2"));
        assert_eq!(spec.containers[0].name, "tools");

        let ns = "metadata:\n  namespace: tools\nspec:\n  containers:\n  - name: c\n";
        let pod = custom_node_shell_pod(ns, "n").unwrap();
        assert_eq!(pod.metadata.namespace.as_deref(), Some("tools"));
        assert_eq!(
            pod.metadata.generate_name.as_deref(),
            Some(NODE_SHELL_PREFIX)
        );

        assert!(custom_node_shell_pod("spec: {}\n", "n").is_err());
        assert!(custom_node_shell_pod("metadata: [oops", "n").is_err());
    }

    #[test]
    fn builtin_manifest_is_the_builtin_pod() {
        let manifest = builtin_node_shell_manifest();
        assert!(manifest.starts_with("# orlens sets"));
        let pod = custom_node_shell_pod(&manifest, "worker-1").unwrap();
        assert_eq!(pod, node_shell_pod("worker-1"));
    }

    #[test]
    fn shells_prefer_bash() {
        assert_eq!(pod_shell()[..2], ["sh", "-c"]);
        assert!(pod_shell()[2].contains("exec bash || exec sh"));
        let node = node_shell();
        assert_eq!(node[..3], ["nsenter", "-t", "1"]);
        assert_eq!(node.last(), pod_shell().last());
    }

    #[test]
    fn exit_message_only_on_failure() {
        let status = |s: &str, msg: &str| Status {
            status: Some(s.into()),
            message: Some(msg.into()),
            reason: Some("NonZeroExitCode".into()),
            ..Status::default()
        };
        assert_eq!(exit_message(None), None);
        assert_eq!(exit_message(Some(status("Success", ""))), None);
        let failed = status("Failure", "command terminated with non-zero exit code: 2");
        assert_eq!(
            exit_message(Some(failed)).as_deref(),
            Some("command terminated with non-zero exit code: 2")
        );
    }

    use crate::backend::testutil;

    #[tokio::test]
    async fn runs_a_shell_in_a_real_pod() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        testutil::run_pod(&client, "exec-pod", 9, "sleep 3600").await;
        let target = ExecTarget {
            context: testutil::CONTEXT.into(),
            namespace: "default".into(),
            pod: "exec-pod".into(),
            container: None,
        };
        let (itx, irx) = mpsc::unbounded_channel();
        let (rtx, rrx) = mpsc::unbounded_channel();
        let mut events = Box::pin(session(
            pool.clone(),
            target,
            pod_shell(),
            irx,
            rrx,
            (80, 24),
        ));
        assert!(matches!(events.next().await, Some(ExecEvent::Connected)));
        rtx.send((100, 30)).unwrap();
        itx.send(b"echo orlens-$((20+22))\n".to_vec()).unwrap();
        let mut out = String::new();
        while !out.contains("orlens-42\r") {
            match tokio::time::timeout(std::time::Duration::from_secs(30), events.next())
                .await
                .unwrap()
                .unwrap()
            {
                ExecEvent::Output(b) => out.push_str(&String::from_utf8_lossy(&b)),
                other => panic!("unexpected {other:?}"),
            }
        }
        itx.send(b"exit 3\n".to_vec()).unwrap();
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(30), events.next())
                .await
                .unwrap()
            {
                Some(ExecEvent::Exited(why)) => {
                    assert!(why.is_some(), "non-zero exit is reported");
                    break;
                }
                Some(_) => {}
                None => panic!("ended without Exited"),
            }
        }
    }

    #[tokio::test]
    async fn exec_into_a_missing_pod_errors() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let target = ExecTarget {
            context: testutil::CONTEXT.into(),
            namespace: "default".into(),
            pod: "nope".into(),
            container: None,
        };
        let (_i, irx) = mpsc::unbounded_channel();
        let (_r, rrx) = mpsc::unbounded_channel();
        let mut events = Box::pin(session(pool, target, pod_shell(), irx, rrx, (80, 24)));
        assert!(matches!(events.next().await, Some(ExecEvent::Error(_))));
    }

    #[tokio::test]
    async fn node_shell_pod_lifecycle() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        let node = testutil::server_node(&client).await;
        let custom = NodeShellSpec::Custom {
            manifest: "metadata:\n  name: custom-shell\n  namespace: default\n\
                       spec:\n  containers:\n  - name: tools\n    image: busybox:1.36\n    \
                       command: [sleep, \"3600\"]\n"
                .into(),
            command: Some(pod_shell()),
            container: None,
        };
        for (spec, namespace) in [
            (NodeShellSpec::Builtin, NODE_SHELL_NAMESPACE),
            (custom, "default"),
        ] {
            let builtin = spec == NodeShellSpec::Builtin;
            let shell =
                create_node_shell(pool.clone(), testutil::CONTEXT.into(), node.clone(), spec)
                    .await
                    .unwrap();
            let t = shell.target;
            assert_eq!(t.namespace, namespace);
            assert_eq!(
                t.container.as_deref(),
                Some(if builtin { "shell" } else { "tools" })
            );
            assert_eq!(shell.command == node_shell(), builtin);
            for _ in 0..2 {
                delete_node_shell(
                    pool.clone(),
                    testutil::CONTEXT.into(),
                    t.namespace.clone(),
                    t.pod.clone(),
                )
                .await
                .unwrap();
            }
        }
    }
}
