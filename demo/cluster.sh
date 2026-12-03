#!/usr/bin/env bash
# A throwaway 3-node Kubernetes cluster (k3s in Docker) running the OpenTelemetry
# Demo plus a few extra workloads, for screenshots and demos of orlens.
#
#   demo/cluster.sh up       create the cluster, load images, deploy everything
#   demo/cluster.sh down     delete the cluster (add --purge to drop the image cache too)
#   demo/cluster.sh status   nodes and pods
#   demo/cluster.sh apply    re-apply demo/manifests to a running cluster
#   demo/cluster.sh env      print `export KUBECONFIG=...` (use with eval)
#
# Needs only docker and kubectl. Nothing outside Docker and demo/.kube is touched,
# and your own ~/.kube/config is never modified.
#
# Settings (environment variables):
#   DEMO_HTTP_PORT   host port for the shop frontend              (default 8080, or the next free one)
#   DEMO_API_PORT    host port for the Kubernetes API             (default 16443)
#   DEMO_BROKEN      0 skips the deliberately failing pods        (default 1)
#   DEMO_PRELOAD     0 lets the nodes pull images themselves      (default 1)
#   K3S_IMAGE        k3s image used for every node

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
NAME=orlens-demo
NET=$NAME
NODES=("$NAME-server" "$NAME-agent-1" "$NAME-agent-2")
ZONES=(zone-a zone-b zone-c)
K3S_IMAGE="${K3S_IMAGE:-rancher/k3s:v1.37.2-k3s1}"
HTTP_PORT="${DEMO_HTTP_PORT:-8080}"
API_PORT="${DEMO_API_PORT:-16443}"
TOKEN="$NAME-token"
KUBE_DIR="$HERE/.kube"
export KUBECONFIG="$KUBE_DIR/config"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

need() { command -v "$1" >/dev/null || die "$1 is required but not installed"; }

port_busy() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

# First free host port at or above $1.
free_port() {
  local p=$1
  while port_busy "$p"; do p=$((p + 1)); done
  echo "$p"
}

node_exists() { docker container inspect "$1" >/dev/null 2>&1; }

start_node() { # <name> <index> <k3s args...>
  local name=$1 idx=$2
  shift 2
  local publish=()
  if [[ $name == "${NODES[0]}" ]]; then
    publish=(-p "127.0.0.1:$API_PORT:6443" -p "$HTTP_PORT:30080")
  fi
  # --snapshotter=native and host userns mirror the integration-test cluster:
  # they work on overlayfs-backed Docker hosts where k3s's default does not.
  # The kubelet flags keep a nearly full developer disk from tainting nodes.
  docker run -d --name "$name" --hostname "$name" \
    --privileged --userns=host --network "$NET" \
    --label "$NAME=node" \
    --tmpfs /run --tmpfs /var/run \
    -v "$name-containerd:/var/lib/rancher/k3s/agent/containerd" \
    ${publish[@]+"${publish[@]}"} \
    ${K3S_URL:+-e "K3S_URL=$K3S_URL"} -e "K3S_TOKEN=$TOKEN" \
    "$K3S_IMAGE" "$@" \
    --snapshotter=native \
    --node-name "$name" \
    --node-label "topology.kubernetes.io/zone=${ZONES[$idx]}" \
    --kubelet-arg='eviction-hard=imagefs.available<1%,nodefs.available<1%' \
    --kubelet-arg=image-gc-high-threshold=100 \
    --kubelet-arg=image-gc-low-threshold=99 >/dev/null
}

images() { # every image the manifests reference, minus the deliberately unpullable one
  grep -rhE '^\s*(-\s+)?image:' "$HERE/manifests" | awk '{print $NF}' | grep -v '^registry.invalid/' | sort -u
}

preload() {
  log "Loading images into the nodes (cached on the host, so reruns are fast)"
  local img
  while read -r img; do
    docker image inspect "$img" >/dev/null 2>&1 || docker pull -q "$img" >/dev/null ||
      { echo "  could not pull $img on the host; the nodes will pull it themselves" >&2; continue; }
    for n in "${NODES[@]}"; do
      # Skip what a previous run already left in the node's containerd store.
      if docker exec "$n" ctr -n k8s.io images ls -q 2>/dev/null | grep -qxF "$img"; then continue; fi
      (docker save "$img" | docker exec -i "$n" ctr -n k8s.io images import --no-unpack - >/dev/null 2>&1) ||
        echo "  import of $img into $n failed; the node will pull it itself" >&2 &
    done
    wait
    echo "  $img"
  done < <(images)
}

cmd_up() {
  need docker
  need kubectl
  docker info >/dev/null 2>&1 || die "cannot talk to the Docker daemon"
  # Every k3s node runs as host root and opens many inotify instances. With the
  # usual default of 128 the agents' containerd fails ("too many open files")
  # and they silently never join the cluster.
  local inst
  inst=$(cat /proc/sys/fs/inotify/max_user_instances 2>/dev/null || echo 0)
  if ((inst < 512)); then
    die "fs.inotify.max_user_instances is $inst; a 3-node cluster needs at least 512. Run:
    sudo sysctl -w fs.inotify.max_user_instances=1024
  and to keep it across reboots:
    echo 'fs.inotify.max_user_instances=1024' | sudo tee /etc/sysctl.d/99-orlens-demo.conf"
  fi
  for n in "${NODES[@]}"; do
    node_exists "$n" && die "$n already exists: run '$0 down' first (or '$0 apply' to redeploy)"
  done

  local want_http=$HTTP_PORT
  HTTP_PORT=$(free_port "$HTTP_PORT")
  API_PORT=$(free_port "$API_PORT")
  [[ $HTTP_PORT == "$want_http" ]] || echo "host port $want_http is busy, publishing the shop on $HTTP_PORT instead"

  log "Creating network and nodes ($K3S_IMAGE)"
  docker network inspect "$NET" >/dev/null 2>&1 || docker network create "$NET" >/dev/null
  start_node "${NODES[0]}" 0 server
  K3S_URL="https://${NODES[0]}:6443" start_node "${NODES[1]}" 1 agent
  K3S_URL="https://${NODES[0]}:6443" start_node "${NODES[2]}" 2 agent

  log "Waiting for the API server"
  mkdir -p "$KUBE_DIR"
  local i
  for i in $(seq 1 90); do
    if docker exec "${NODES[0]}" test -s /etc/rancher/k3s/k3s.yaml 2>/dev/null; then break; fi
    sleep 2
  done
  # Rename the generic "default" cluster/context/user and point at the published port.
  docker exec "${NODES[0]}" cat /etc/rancher/k3s/k3s.yaml |
    sed -E "s#https://127.0.0.1:6443#https://127.0.0.1:$API_PORT#; s/(name|cluster|user|current-context): default\$/\1: $NAME/" \
      >"$KUBECONFIG"
  chmod 600 "$KUBECONFIG"
  for i in $(seq 1 60); do kubectl get nodes >/dev/null 2>&1 && break; sleep 2; done

  log "Waiting for 3 nodes to be Ready"
  for i in $(seq 1 60); do
    [[ $(kubectl get nodes --no-headers 2>/dev/null | grep -c ' Ready') -ge 3 ]] && break
    sleep 3
  done
  kubectl wait --for=condition=Ready node --all --timeout=120s >/dev/null

  [[ ${DEMO_PRELOAD:-1} == 1 ]] && preload
  cmd_apply

  cat <<EOF

Cluster ready. The OpenTelemetry Demo needs a few minutes to settle
(Java and .NET services start slowly); watch it with: $0 status

  Shop frontend:   http://localhost:$HTTP_PORT
  Load generator:  http://localhost:$HTTP_PORT/loadgen/
  Feature flags:   http://localhost:$HTTP_PORT/feature
  Grafana:         http://localhost:$HTTP_PORT/grafana/   (no login)
  Jaeger traces:   http://localhost:$HTTP_PORT/jaeger/ui/
  Use in orlens:   export KUBECONFIG=$KUBECONFIG   (or: eval "\$($0 env)")
                   then start orlens and pick the "$NAME" context.
EOF
}

cmd_apply() {
  [[ -s $KUBECONFIG ]] || die "no running demo cluster ($KUBECONFIG is missing): run '$0 up'"
  log "Applying manifests"
  kubectl apply -f "$HERE/manifests/otel-demo/00-namespace.yaml" >/dev/null
  kubectl apply -f "$HERE/manifests/monitoring/monitoring.yaml"
  kubectl apply -f "$HERE/manifests/otel-demo"
  kubectl apply -f "$HERE/manifests/extras/10-platform.yaml"
  if [[ ${DEMO_BROKEN:-1} == 1 ]]; then
    kubectl apply -f "$HERE/manifests/extras/20-broken.yaml"
  fi
}

cmd_down() {
  need docker
  local n found=0
  for n in "${NODES[@]}"; do
    if node_exists "$n"; then
      docker rm -f "$n" >/dev/null
      echo "removed $n"
      found=1
    fi
  done
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -f "$KUBECONFIG"
  if [[ ${1:-} == --purge ]]; then
    for n in "${NODES[@]}"; do docker volume rm "$n-containerd" >/dev/null 2>&1 || true; done
    echo "removed the cached node images"
  fi
  [[ $found == 1 ]] || echo "no demo cluster was running"
}

cmd_status() {
  [[ -s $KUBECONFIG ]] || die "no running demo cluster: run '$0 up'"
  kubectl get nodes -o wide
  echo
  kubectl get pods -A -o wide --sort-by=.metadata.namespace |
    grep -v -E '^kube-system +(helm-install|svclb)' || true
}

cmd_env() { echo "export KUBECONFIG=$KUBECONFIG"; }

case "${1:-}" in
  up) cmd_up ;;
  down) shift; cmd_down "$@" ;;
  status) cmd_status ;;
  apply) cmd_apply ;;
  env) cmd_env ;;
  *) sed -n '2,20p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
