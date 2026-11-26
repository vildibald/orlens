//! Port forwarding from a local TCP port to a pod, or to a pod behind a
//! service, like `kubectl port-forward`.

use std::fmt;

use anyhow::{Context as _, Result, anyhow, bail};
use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt as _};
use k8s_openapi::api::core::v1::{Pod, Service, ServicePort};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Api;
use kube::api::{ListParams, Portforwarder};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::ClientPool;

/// What a forward connects to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardTarget {
    Pod(String),
    /// Connections go to a ready pod the service selects, picked again for
    /// each connection.
    Service(String),
}

impl ForwardTarget {
    pub fn name(&self) -> &str {
        match self {
            Self::Pod(n) | Self::Service(n) => n,
        }
    }

    /// `pod` or `svc`, as kubectl spells it.
    pub const fn prefix(&self) -> &'static str {
        match self {
            Self::Pod(_) => "pod",
            Self::Service(_) => "svc",
        }
    }
}

impl fmt::Display for ForwardTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.prefix(), self.name())
    }
}

/// A port forward to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub context: String,
    pub namespace: String,
    pub target: ForwardTarget,
    /// The pod's port, or the service's port.
    pub remote_port: u16,
    /// `None` picks a free port.
    pub local_port: Option<u16>,
}

#[derive(Debug)]
pub enum ForwardEvent {
    /// Accepting connections on this local port.
    Listening(u16),
    /// The local port could not be opened; the forward is over.
    Failed(String),
    /// Connections open now.
    Connections(usize),
    /// A connection failed (e.g. no ready pod); the forward goes on.
    ConnError(String),
}

/// A port a pod or service exposes, for picking one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortInfo {
    pub port: u16,
    pub name: Option<String>,
    pub protocol: String,
}

/// Listen on 127.0.0.1 and forward each connection to `spec`'s target.
/// Dropping the stream closes the listener and every connection. Must be
/// polled on the tokio runtime.
pub fn forward(pool: ClientPool, spec: ForwardSpec) -> impl Stream<Item = ForwardEvent> + Send {
    let (tx, rx) = mpsc::unbounded_channel();
    let driver = futures::stream::once(run(pool, spec, tx)).filter_map(async |()| None);
    futures::stream::select(
        futures::stream::unfold(rx, async |mut rx| rx.recv().await.map(|e| (e, rx))),
        driver,
    )
}

async fn run(pool: ClientPool, spec: ForwardSpec, tx: mpsc::UnboundedSender<ForwardEvent>) {
    let listener = match TcpListener::bind(("127.0.0.1", spec.local_port.unwrap_or(0))).await {
        Ok(l) => l,
        Err(e) => {
            let _ = tx.send(ForwardEvent::Failed(format!(
                "Cannot listen on port {}: {e}",
                spec.local_port.unwrap_or(0)
            )));
            return;
        }
    };
    let port = listener.local_addr().map_or(0, |a| a.port());
    let _ = tx.send(ForwardEvent::Listening(port));
    // Connections run inside this future, so dropping it ends them all.
    let mut conns = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((sock, _)) => {
                    conns.push(serve(pool.clone(), spec.clone(), sock));
                    let _ = tx.send(ForwardEvent::Connections(conns.len()));
                }
                Err(e) => {
                    let _ = tx.send(ForwardEvent::ConnError(format!("accept: {e}")));
                }
            },
            Some(res) = conns.next(), if !conns.is_empty() => {
                let _ = tx.send(ForwardEvent::Connections(conns.len()));
                if let Err(e) = res {
                    let _ = tx.send(ForwardEvent::ConnError(format!("{e:#}")));
                }
            }
        }
    }
}

/// Aborts the forwarder's background task when dropped.
struct Forwarder(Option<Portforwarder>);

impl Drop for Forwarder {
    fn drop(&mut self) {
        if let Some(pf) = &self.0 {
            pf.abort();
        }
    }
}

/// Forward one local connection until either side closes it.
async fn serve(pool: ClientPool, spec: ForwardSpec, mut sock: TcpStream) -> Result<()> {
    let client = pool.client(Some(&spec.context)).await?;
    let pods = Api::<Pod>::namespaced(client.clone(), &spec.namespace);
    let (pod, port) = match &spec.target {
        ForwardTarget::Pod(name) => (name.clone(), spec.remote_port),
        ForwardTarget::Service(name) => {
            let svc = Api::<Service>::namespaced(client, &spec.namespace)
                .get(name)
                .await?;
            service_backend(&pods, &svc, spec.remote_port).await?
        }
    };
    let mut pf = Forwarder(Some(pods.portforward(&pod, &[port]).await?));
    let inner = pf.0.as_mut().context("forwarder gone")?;
    let mut upstream = inner.take_stream(port).context("no stream for the port")?;
    let error = inner.take_error(port).context("no error channel")?;
    tokio::select! {
        res = tokio::io::copy_bidirectional(&mut sock, &mut upstream) => {
            // The client hanging up is the normal end.
            if let Err(e) = res
                && !matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe)
            {
                return Err(anyhow!("{}: {e}", spec.target));
            }
        }
        Some(msg) = error => bail!("{pod}:{port}: {msg}"),
    }
    drop(upstream);
    if let Some(pf) = pf.0.take() {
        pf.join().await?;
    }
    Ok(())
}

/// A ready pod behind `svc` and the pod port its port `svc_port` maps to.
async fn service_backend(pods: &Api<Pod>, svc: &Service, svc_port: u16) -> Result<(String, u16)> {
    let spec = svc.spec.as_ref().context("service has no spec")?;
    let selector = spec
        .selector
        .as_ref()
        .filter(|s| !s.is_empty())
        .context("service has no selector")?;
    let port = spec
        .ports
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|p| u16::try_from(p.port).ok() == Some(svc_port))
        .with_context(|| format!("service has no port {svc_port}"))?;
    let labels = selector
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    let list = pods.list(&ListParams::default().labels(&labels)).await?;
    let pod = list
        .items
        .iter()
        .find(|p| is_ready(p))
        .context("no ready pod behind the service")?;
    let target = resolve_target_port(port, pod)
        .with_context(|| format!("pod has no port for service port {svc_port}"))?;
    Ok((pod.metadata.name.clone().unwrap_or_default(), target))
}

fn is_ready(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && pod
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_deref())
            .unwrap_or_default()
            .iter()
            .any(|c| c.type_ == "Ready" && c.status == "True")
}

/// The pod port service port `port` sends to: its `targetPort` (by number
/// or by container port name), or the port itself without one.
pub fn resolve_target_port(port: &ServicePort, pod: &Pod) -> Option<u16> {
    match &port.target_port {
        None => u16::try_from(port.port).ok(),
        Some(IntOrString::Int(n)) => u16::try_from(*n).ok(),
        Some(IntOrString::String(name)) => pod
            .spec
            .as_ref()?
            .containers
            .iter()
            .flat_map(|c| c.ports.as_deref().unwrap_or_default())
            .find(|p| p.name.as_deref() == Some(name))
            .and_then(|p| u16::try_from(p.container_port).ok()),
    }
}

/// Ports `target` declares: container ports of a pod, ports of a service.
///
/// # Errors
/// If the object cannot be read.
pub async fn list_ports(
    pool: ClientPool,
    context: String,
    namespace: String,
    target: ForwardTarget,
) -> Result<Vec<PortInfo>> {
    let client = pool.client(Some(&context)).await?;
    let ports = match target {
        ForwardTarget::Pod(name) => {
            let pod = Api::<Pod>::namespaced(client, &namespace)
                .get(&name)
                .await?;
            pod_ports(&pod)
        }
        ForwardTarget::Service(name) => {
            let svc = Api::<Service>::namespaced(client, &namespace)
                .get(&name)
                .await?;
            svc.spec
                .and_then(|s| s.ports)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|p| {
                    Some(PortInfo {
                        port: u16::try_from(p.port).ok()?,
                        name: p.name,
                        protocol: p.protocol.unwrap_or_else(|| "TCP".into()),
                    })
                })
                .collect()
        }
    };
    Ok(ports)
}

fn pod_ports(pod: &Pod) -> Vec<PortInfo> {
    let mut ports: Vec<PortInfo> = pod
        .spec
        .iter()
        .flat_map(|s| &s.containers)
        .flat_map(|c| c.ports.as_deref().unwrap_or_default())
        .filter_map(|p| {
            Some(PortInfo {
                port: u16::try_from(p.container_port).ok()?,
                name: p.name.clone(),
                protocol: p.protocol.clone().unwrap_or_else(|| "TCP".into()),
            })
        })
        .collect();
    ports.dedup_by_key(|p| p.port);
    ports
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
    use k8s_openapi::api::core::v1::{Container, ContainerPort, PodSpec};

    use super::*;

    fn pod() -> Pod {
        Pod {
            spec: Some(PodSpec {
                containers: vec![Container {
                    name: "app".into(),
                    ports: Some(vec![ContainerPort {
                        name: Some("http".into()),
                        container_port: 8080,
                        ..ContainerPort::default()
                    }]),
                    ..Container::default()
                }],
                ..PodSpec::default()
            }),
            ..Pod::default()
        }
    }

    fn svc_port(target: Option<IntOrString>) -> ServicePort {
        ServicePort {
            port: 80,
            target_port: target,
            ..ServicePort::default()
        }
    }

    #[test]
    fn target_port_by_number_name_or_default() {
        assert_eq!(resolve_target_port(&svc_port(None), &pod()), Some(80));
        assert_eq!(
            resolve_target_port(&svc_port(Some(IntOrString::Int(9000))), &pod()),
            Some(9000)
        );
        assert_eq!(
            resolve_target_port(&svc_port(Some(IntOrString::String("http".into()))), &pod()),
            Some(8080)
        );
        assert_eq!(
            resolve_target_port(&svc_port(Some(IntOrString::String("grpc".into()))), &pod()),
            None
        );
    }

    #[test]
    fn pod_ports_are_listed() {
        assert_eq!(
            pod_ports(&pod()),
            [PortInfo {
                port: 8080,
                name: Some("http".into()),
                protocol: "TCP".into()
            }]
        );
    }

    #[test]
    fn target_display() {
        assert_eq!(ForwardTarget::Service("web".into()).to_string(), "svc/web");
        assert_eq!(ForwardTarget::Pod("web-1".into()).to_string(), "pod/web-1");
    }

    use crate::backend::testutil;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[tokio::test]
    async fn forwards_a_local_port_to_a_real_pod_and_service() {
        let Some(pool) = testutil::pool().await else {
            return;
        };
        let client = pool.client(Some(testutil::CONTEXT)).await.unwrap();
        testutil::run_pod(
            &client,
            "pf-echo",
            8080,
            "mkdir /www && echo hello > /www/index.html && httpd -f -p 8080 -h /www",
        )
        .await;
        testutil::wait_ready(&client, "default", "pf-echo").await;
        let svc: Service = k8s_openapi::serde_json::from_value(k8s_openapi::serde_json::json!({
            "metadata": {"name": "pf-echo"},
            "spec": {"selector": {"app": "pf-echo"}, "ports": [{"port": 80, "targetPort": 8080}]}
        }))
        .unwrap();
        Api::<Service>::namespaced(client, "default")
            .create(&Default::default(), &svc)
            .await
            .unwrap();

        let pod_ports = list_ports(
            pool.clone(),
            testutil::CONTEXT.into(),
            "default".into(),
            ForwardTarget::Pod("pf-echo".into()),
        )
        .await
        .unwrap();
        assert_eq!(pod_ports[0].port, 8080);
        let svc_ports = list_ports(
            pool.clone(),
            testutil::CONTEXT.into(),
            "default".into(),
            ForwardTarget::Service("pf-echo".into()),
        )
        .await
        .unwrap();
        assert_eq!(svc_ports[0].port, 80);

        for (target, remote) in [
            (ForwardTarget::Pod("pf-echo".into()), 8080),
            (ForwardTarget::Service("pf-echo".into()), 80),
        ] {
            let spec = ForwardSpec {
                context: testutil::CONTEXT.into(),
                namespace: "default".into(),
                target,
                remote_port: remote,
                local_port: None,
            };
            let mut events = Box::pin(forward(pool.clone(), spec));
            let ForwardEvent::Listening(port) = events.next().await.unwrap() else {
                panic!("expected Listening")
            };
            // The stream drives the forwarder: keep polling it, as the UI does.
            let driver = tokio::spawn(async move { while events.next().await.is_some() {} });
            let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            sock.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
            let mut body = String::new();
            let mut buf = [0u8; 256];
            while !body.contains("hello") {
                let n =
                    tokio::time::timeout(std::time::Duration::from_secs(60), sock.read(&mut buf))
                        .await
                        .unwrap()
                        .unwrap();
                assert!(n > 0, "closed before the body: {body:?}");
                body.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            driver.abort();
            assert!(body.contains("hello"), "got {body:?}");
        }
    }

    #[tokio::test]
    async fn reports_a_port_already_in_use() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let spec = ForwardSpec {
            context: "x".into(),
            namespace: "d".into(),
            target: ForwardTarget::Pod("p".into()),
            remote_port: 1,
            local_port: Some(held.local_addr().unwrap().port()),
        };
        let mut events = Box::pin(forward(ClientPool::default(), spec));
        assert!(matches!(events.next().await, Some(ForwardEvent::Failed(_))));
    }
}
