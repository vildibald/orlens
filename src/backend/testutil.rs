//! Test fixture: one real k3s cluster in Docker, shared by every integration
//! test of the process. Tests skip (return `None`) when Docker is unavailable
//! so `cargo test` still works on machines without it.

#![allow(clippy::default_trait_access, clippy::doc_markdown)]

use kube::Client;
use kube::config::{KubeConfigOptions, Kubeconfig};
use testcontainers::core::WaitFor;
use testcontainers::runners::AsyncRunner as _;
use testcontainers::{ContainerAsync, GenericImage, ImageExt as _};
use testcontainers_modules::k3s::{K3s, KUBE_SECURE_PORT};
use tokio::sync::OnceCell;

struct Cluster {
    /// Kept alive for the whole test process.
    _container: ContainerAsync<K3s>,
    kubeconfig: String,
    /// Address the server's API is reachable at from other containers.
    server_ip: std::net::IpAddr,
}

static CLUSTER: OnceCell<Option<Cluster>> = OnceCell::const_new();

/// Token the agent joins the server with.
const TOKEN: &str = "orlens-test";
/// Label and `NoSchedule` taint key of the agent node: only pods that select
/// and tolerate it run there, so draining it touches no other test's pods.
pub const AGENT_LABEL: &str = "orlens-test/drain";
/// Developer disks are often nearly full: don't let the kubelet's
/// disk-pressure taint stop test pods from scheduling.
const KUBELET_ARGS: [&str; 3] = [
    "--kubelet-arg=eviction-hard=imagefs.available<1%,nodefs.available<1%",
    "--kubelet-arg=image-gc-high-threshold=100",
    "--kubelet-arg=image-gc-low-threshold=99",
];

fn docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Start the cluster. Without Docker the tests skip; with Docker, a cluster
/// that fails to start is a test failure, not a silent skip.
async fn start() -> Option<Cluster> {
    if !docker_available() {
        eprintln!("testutil: Docker unavailable, skipping cluster tests");
        return None;
    }
    let cluster = try_start().await;
    assert!(
        cluster.is_some(),
        "Docker is available but the k3s test cluster did not start"
    );
    cluster
}

async fn try_start() -> Option<Cluster> {
    // Under target/, not /tmp: snap-packaged Docker cannot bind-mount /tmp.
    let tmp = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/k3s-conf");
    let _ = std::fs::create_dir_all(&tmp);
    // The container lives in a static, which is never dropped: stop the ones
    // earlier runs left behind (`make test` also does, afterwards).
    stop_stale();
    let container = K3s::default()
        .with_conf_mount(&tmp)
        .with_label("orlens-test", "k3s")
        .with_cmd(
            [
                "server",
                "--snapshotter=native",
                &format!("--token={TOKEN}"),
            ]
            .into_iter()
            .map(str::to_owned)
            .chain(KUBELET_ARGS.map(str::to_owned)),
        )
        .with_privileged(true)
        .with_userns_mode("host")
        .start()
        .await
        .map_err(|e| eprintln!("testutil: k3s did not start: {e}"))
        .ok()?;
    let kubeconfig = container
        .image()
        .read_kube_config()
        .map_err(|e| eprintln!("testutil: kubeconfig: {e}"))
        .ok()?;
    import_image(container.id(), "busybox:1.36");
    let port = container.get_host_port_ipv4(KUBE_SECURE_PORT).await.ok()?;
    let server_ip = container.get_bridge_ip_address().await.ok()?;
    // A unique context name, so nothing in the developer's own kubeconfig can clash.
    let kubeconfig = kubeconfig
        .replace(
            "https://127.0.0.1:6443",
            &format!("https://127.0.0.1:{port}"),
        )
        .replace("name: default", &format!("name: {CONTEXT}"))
        .replace("cluster: default", &format!("cluster: {CONTEXT}"))
        .replace("user: default", &format!("user: {CONTEXT}"))
        .replace(
            "current-context: default",
            &format!("current-context: {CONTEXT}"),
        );
    Some(Cluster {
        _container: container,
        kubeconfig,
        server_ip,
    })
}

/// A k3s agent joined to the shared server; started by the first [`agent_node`].
struct Agent {
    /// Kept alive for the whole test process.
    _container: ContainerAsync<GenericImage>,
    node: String,
}

static AGENT: OnceCell<Agent> = OnceCell::const_new();

/// Name of a second node, joined to the shared cluster on first use, that
/// carries label and `NoSchedule` taint [`AGENT_LABEL`] (value `true`). Call only
/// with a client of the shared cluster (so Docker is available).
///
/// # Panics
/// If the agent does not start or join.
pub async fn agent_node(client: &Client) -> String {
    AGENT.get_or_init(|| start_agent(client)).await.node.clone()
}

async fn start_agent(client: &Client) -> Agent {
    use k8s_openapi::api::core::v1::Node;
    let cluster = CLUSTER
        .get()
        .and_then(Option::as_ref)
        .expect("agent_node needs the shared cluster");
    // Same image as the server: keep in step with testcontainers_modules::k3s's TAG.
    let container = GenericImage::new("rancher/k3s", "v1.28.8-k3s1")
        .with_wait_for(WaitFor::Nothing)
        .with_cmd(
            [
                "agent".to_owned(),
                "--snapshotter=native".to_owned(),
                format!("--node-label={AGENT_LABEL}=true"),
                format!("--node-taint={AGENT_LABEL}=true:NoSchedule"),
            ]
            .into_iter()
            .chain(KUBELET_ARGS.map(str::to_owned)),
        )
        .with_env_var(
            "K3S_URL",
            format!(
                "https://{}:{}",
                cluster.server_ip,
                KUBE_SECURE_PORT.as_u16()
            ),
        )
        .with_env_var("K3S_TOKEN", TOKEN)
        .with_label("orlens-test", "k3s")
        .with_privileged(true)
        .with_userns_mode("host")
        .start()
        .await
        .unwrap_or_else(|e| panic!("k3s agent did not start: {e}"));
    import_image(container.id(), "busybox:1.36");

    let nodes = kube::Api::<Node>::all(client.clone());
    let lp = kube::api::ListParams::default().labels(&format!("{AGENT_LABEL}=true"));
    let ready = |n: &Node| {
        n.status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    loop {
        if let Ok(list) = nodes.list(&lp).await
            && let Some(n) = list.items.iter().find(|n| ready(n))
        {
            return Agent {
                _container: container,
                node: n.metadata.name.clone().unwrap(),
            };
        }
        assert!(
            std::time::Instant::now() < deadline,
            "k3s agent did not join the cluster in time"
        );
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

/// Name of the shared cluster's server node, never the [`agent_node`].
pub async fn server_node(client: &Client) -> String {
    use k8s_openapi::api::core::v1::Node;
    let lp = kube::api::ListParams::default().labels(&format!("!{AGENT_LABEL}"));
    kube::Api::<Node>::all(client.clone())
        .list(&lp)
        .await
        .unwrap()
        .items[0]
        .metadata
        .name
        .clone()
        .unwrap()
}

/// A client of the shared cluster, or `None` without Docker.
pub async fn client() -> Option<Client> {
    Client::try_from(config().await?).ok()
}

/// [`client`] without kube's built-in retrying of 429, 503 and 504
/// responses, so the code under test sees them.
pub async fn client_without_retry() -> Option<Client> {
    let mut cfg = config().await?;
    cfg.default_retry = false;
    Client::try_from(cfg).ok()
}

async fn config() -> Option<kube::Config> {
    let cluster = CLUSTER.get_or_init(start).await.as_ref()?;
    let kc = Kubeconfig::from_yaml(&cluster.kubeconfig).ok()?;
    kube::Config::from_custom_kubeconfig(kc, &KubeConfigOptions::default())
        .await
        .ok()
}

/// Context name of the shared cluster inside [`pool`].
pub const CONTEXT: &str = "orlens-test";

/// A pool serving the shared cluster as context [`CONTEXT`], or `None`
/// without Docker.
pub async fn pool() -> Option<crate::backend::ClientPool> {
    use crate::backend::kubeconfig::Source;
    let cluster = CLUSTER.get_or_init(start).await.as_ref()?;
    let pool = crate::backend::ClientPool::isolated();
    pool.add_sources(vec![Source::Raw(cluster.kubeconfig.clone())])
        .await
        .ok()?;
    Some(pool)
}

/// Create a busybox pod running `sh -c script`, and wait until it runs. Its
/// readiness probe is a TCP check of `port`: see [`wait_ready`].
pub async fn run_pod(client: &Client, name: &str, port: i32, script: &str) {
    run_pod_in(client, "default", name, port, script).await;
}

/// [`run_pod`] in namespace `ns`.
pub async fn run_pod_in(client: &Client, ns: &str, name: &str, port: i32, script: &str) {
    use k8s_openapi::api::core::v1::Pod;
    use kube::api::{Api, PostParams};
    let pod: Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": name, "labels": {"app": name}},
        "spec": {"containers": [{
            "name": "main", "image": "busybox:1.36",
            "command": ["sh", "-c", script],
            "ports": [{"containerPort": port}],
            "readinessProbe": {"tcpSocket": {"port": port}, "periodSeconds": 1}
        }]}
    }))
    .unwrap();
    let api = Api::<Pod>::namespaced(client.clone(), ns);
    api.create(&PostParams::default(), &pod).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(240),
        kube::runtime::wait::await_condition(
            api,
            name,
            kube::runtime::conditions::is_pod_running(),
        ),
    )
    .await
    .expect("pod did not start in time")
    .unwrap();
}

/// Claim `claim` (64 MiB) in `default` and pod `name` running with it
/// mounted at `/data`, 2 MiB written to it. The claim's volume is `local`:
/// local-path makes hostPath volumes by default, which the kubelet does
/// not measure.
pub async fn run_pod_with_claim(client: &Client, name: &str, claim: &str) {
    use k8s_openapi::api::core::v1::Pod;
    use kube::api::{Api, PostParams};
    create_json(
        client,
        serde_json::json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": {"name": claim, "annotations": {"volumeType": "local"}},
            "spec": {"accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "64Mi"}}}}),
    )
    .await;
    let pod: Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": name},
        "spec": {
            "containers": [{"name": "main", "image": "busybox:1.36", "command": ["sh", "-c",
                "dd if=/dev/zero of=/data/blob bs=1M count=2 && sleep 3600"],
                "volumeMounts": [{"name": "data", "mountPath": "/data"}]}],
            "volumes": [{"name": "data", "persistentVolumeClaim": {"claimName": claim}}],
        },
    }))
    .unwrap();
    let api = Api::<Pod>::namespaced(client.clone(), "default");
    api.create(&PostParams::default(), &pod).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(240),
        kube::runtime::wait::await_condition(
            api,
            name,
            kube::runtime::conditions::is_pod_running(),
        ),
    )
    .await
    .expect("pod did not start in time")
    .unwrap();
}

/// Remove k3s containers labelled by earlier test runs.
fn stale_ids() -> Vec<String> {
    std::process::Command::new("docker")
        .args(["ps", "-aq", "--filter", "label=orlens-test=k3s"])
        .output()
        .map_or_default(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        })
}

fn stop_stale() {
    let ids = stale_ids();
    if !ids.is_empty() {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f"])
            .args(&ids)
            .stdout(std::process::Stdio::null())
            .status();
    }
}

/// Create the object `body` (any kind, by its `apiVersion` and `kind`); a
/// namespaced one goes to `default`.
pub async fn create_json(client: &Client, body: serde_json::Value) {
    use kube::api::{Api, ApiResource, DynamicObject, GroupVersionKind, PostParams};
    let api_version = body["apiVersion"].as_str().unwrap().to_owned();
    let kind = body["kind"].as_str().unwrap().to_owned();
    let (group, version) = api_version.split_once('/').unwrap_or(("", &api_version));
    let ar = ApiResource::from_gvk(&GroupVersionKind::gvk(group, version, &kind));
    let cluster_scoped = ["PersistentVolume", "StorageClass", "Namespace"].contains(&kind.as_str());
    let api: Api<DynamicObject> = if cluster_scoped {
        Api::all_with(client.clone(), &ar)
    } else {
        Api::namespaced_with(client.clone(), "default", &ar)
    };
    let obj: DynamicObject = serde_json::from_value(body).unwrap();
    api.create(&PostParams::default(), &obj)
        .await
        .unwrap_or_else(|e| panic!("creating {kind}: {e}"));
}

/// Load `image` into the k3s container `id` from the host's Docker, pulling it
/// there first if needed: pulling inside k3s is slow and fails on flaky DNS.
fn import_image(id: &str, image: &str) {
    use std::process::{Command, Stdio};
    let have = Command::new("docker")
        .args(["image", "inspect", image])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !have {
        let _ = Command::new("docker")
            .args(["pull", "-q", image])
            .stdout(Stdio::null())
            .status();
    }
    let Ok(mut save) = Command::new("docker")
        .args(["save", image])
        .stdout(Stdio::piped())
        .spawn()
    else {
        return;
    };
    let Some(tar) = save.stdout.take() else {
        return;
    };
    let _ = Command::new("docker")
        .args([
            "exec", "-i", id, "ctr", "-n", "k8s.io", "images", "import", "-",
        ])
        .stdin(tar)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = save.wait();
}

static RT: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime")
});

/// Run `fut` on a shared tokio runtime, for tests that are not on tokio
/// (gpui tests).
pub fn block_on<T>(fut: impl std::future::Future<Output = T>) -> T {
    RT.block_on(fut)
}

/// [`pool`] for tests that do not run on tokio (gpui tests).
pub fn pool_blocking() -> Option<crate::backend::ClientPool> {
    block_on(pool())
}

/// Wait until pod `name` in `ns` is Ready, i.e. something listens on its port.
pub async fn wait_ready(client: &Client, ns: &str, name: &str) {
    use k8s_openapi::api::core::v1::Pod;
    let api = kube::Api::<Pod>::namespaced(client.clone(), ns);
    let ready = |pod: Option<&Pod>| {
        pod.and_then(|p| p.status.as_ref()?.conditions.as_ref())
            .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        kube::runtime::wait::await_condition(api, name, ready),
    )
    .await
    .expect("pod did not become ready in time")
    .unwrap();
}

/// A pod answering every Prometheus query with one two-point series,
/// behind service `lens-metrics/prometheus`, as the Lens provider finds it.
pub async fn fake_prometheus(client: &Client) {
    static DONE: OnceCell<()> = OnceCell::const_new();
    DONE.get_or_init(|| create_fake_prometheus(client)).await;
}

async fn create_fake_prometheus(client: &Client) {
    const SCRIPT: &str = r#"mkdir -p /www/cgi-bin
cat > /www/cgi-bin/api <<'EOF'
#!/bin/sh
cat >/dev/null
echo "Content-Type: application/json"
echo
echo '{"status":"success","data":{"resultType":"matrix","result":[{"metric":{},"values":[[1,"2.5"],[2,"3.5"]]}]}}'
EOF
chmod +x /www/cgi-bin/api
exec httpd -f -p 8080 -h /www"#;
    create_json(client, serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "lens-metrics"}})).await;
    run_pod_in(client, "lens-metrics", "fake-prom", 8080, SCRIPT).await;
    wait_ready(client, "lens-metrics", "fake-prom").await;
    let svc: k8s_openapi::api::core::v1::Service =
        k8s_openapi::serde_json::from_value(serde_json::json!({
            "metadata": {"name": "prometheus"},
            "spec": {"selector": {"app": "fake-prom"}, "ports": [{"port": 8080}]}
        }))
        .unwrap();
    kube::Api::<k8s_openapi::api::core::v1::Service>::namespaced(client.clone(), "lens-metrics")
        .create(&Default::default(), &svc)
        .await
        .unwrap();
}
