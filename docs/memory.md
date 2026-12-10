# Memory: resource store

orlens never keeps full Kubernetes objects for list views. The watcher converts
each object into a compact row on the tokio thread, keeping only the displayed
columns (one row type per kind in `src/backend/store/rows/`: workloads, network,
config, storage and cluster), so `managedFields`, annotations, specs and
statuses are dropped before they reach the UI.
Repeated strings (namespaces, node names, statuses, owner kinds) are interned
per watch. Rows live in `IndexMap<Uid, Row>`, with UUID uids stored as `u128`.

- A watch runs only while its view is open. Switching resource, namespace or
  context drops the `Watched` table, which aborts the watcher task.
- The full object is fetched only when a row is selected (the details drawer),
  and dropped when the drawer closes. On the tokio thread it is turned into
  what the drawer shows (metadata, labels, annotations, owners, conditions,
  pod containers); its JSON form (one object, the selected one) is kept for
  the dock's YAML tab, which renders it with or without `managedFields`.
  Events about it are listed alongside (`involvedObject.uid` field selector,
  newest 50). All of it, including the YAML tab's text, is cleared when the
  drawer closes or changes row. Edit opens the object in a YAML editor tab of
  its own (`YAML: {kind} {namespace}/{name}`), which keeps its text until it is
  applied, cancelled or closed. Each open editor holds one object's YAML.
- ConfigMap and Secret rows hold key counts only, never values. Values are read
  from the fetched object into the drawer; Secret values are masked until the
  user clicks "Show values", and the flag resets on every row change.
- Cluster-scoped kinds (Nodes, Namespaces, PersistentVolumes) share the same
  path: `ScopeApi` on the scope type builds the `Api`, and their rows report an
  empty namespace. The namespace selector is disabled for them.
- The initial list is paged (`page_size = 500`) and applied as one `Reset`.
- The namespace selector is fed by a metadata-only watch of namespace names
  (`src/backend/namespaces.rs`), started once the context answers and dropped
  on context switch. If listing namespaces is forbidden, the selector falls back
  to the context's kubeconfig namespace.

## Metrics

The Pods and Nodes views show CPU and memory usage from metrics-server
(`src/backend/metrics.rs`, `src/ui/resource_table/metrics.rs`). The metrics API
cannot be watched, so while one of these views is open it is listed every
15 s. Each object becomes 8 bytes (millicores and KiB) on the tokio thread.
Closing the view, or switching namespace or context, drops the poller.

- Each row keeps its last 40 samples (about 10 minutes), in a map beside the
  row store keyed by uid, so watch updates never wipe it. That is 320 B of
  samples per row plus map overhead, about 0.5 KiB per row (roughly 5 MiB for
  10 000 pods). A row missing from a sample loses its history. Everything is
  dropped with the view.
- Samples are matched to rows by namespace and name, once per sample.
- The details drawer charts the kept samples of the selected row. It needs no
  extra request.
- If metrics-server is missing (404/503) or reading metrics is forbidden
  (403), the columns show `-`, the drawer says why, and the poller re-checks
  every 5 minutes. Other errors keep the last values and the 15 s cadence.
- Cells show usage against its maximum (`250m / 4.00`): a node's allocatable
  CPU or memory, read from the node watch (8 bytes per `NodeRow`), or a pod's
  limits, falling back to its node's allocatable.
- Demo mode: `ORLENS_DEMO_PODS=<n>` also streams synthetic usage for the
  demo pods every 2 s.

## Volume usage

The drawer of a PVC, or of a pod that mounts claims, shows each claim's used
and total bytes (and inodes) with a chart (`src/backend/volumes.rs`,
`src/ui/volume_usage.rs`). Only the kubelet knows volume usage, so while such a
drawer is open its node's stats summary
(`/api/v1/nodes/{node}/proxy/stats/summary`) is read every 15 s. It is cut down to
the wanted claims on the tokio thread: the summary itself (one per node, often
hundreds of KiB) never reaches the UI.

- A pod's node and claims come from the drawer's fetched object. For a PVC,
  the running pods of its namespace are listed once to find a node that
  mounts it, and listed again only when that node stops reporting the claim.
- Each claim keeps its last 240 samples (56 B each, about 13 KiB a claim), so
  one hour of polls. Everything is dropped when the drawer closes or changes
  row, which also aborts the poller.
- If a Prometheus is found (as for the Cluster page), the last hour of
  `kubelet_volume_stats_*` is read once when the drawer opens, so the chart
  starts filled. Its points go before the first polled sample.
- Reading the summary needs `get` on `nodes/proxy`. If that is forbidden
  (403), the drawer says so, still charts the Prometheus history if there is
  any, and the poller re-checks every 5 minutes.
- The kubelet does not measure hostPath volumes (local-path's default).
  Such a claim shows no value.
- Not available in demo mode.

## Logs

Each pod log opened gets its own dock tab, streaming one container at a time
(`src/backend/logs.rs`, `src/ui/logs/`). There are no log tabs until one is
opened. Each tab's lines go into its own ring buffer, capped at 50 000 lines or
32 MiB, whichever is reached first, and the oldest lines are evicted, so memory
grows by at most that much per open tab. A single line is cut at 64 KiB. Only
the visible rows are built. Closing a tab, or switching to another context
(which closes that context's tabs), drops the tab's view and aborts its stream.

- Timestamps are always requested and split off on the tokio thread, so the
  Timestamps switch only changes what is shown.
- Following a live container, a closed stream reconnects with `sinceTime` set
  to the last line's timestamp (backoff 1 s to 30 s). Lines already in the
  buffer are skipped.
- Download fetches the whole log again and copies it to the chosen file chunk
  by chunk on the tokio thread. It never goes through the ring buffer, so its
  size does not matter.
- Demo mode: `ORLENS_DEMO_PODS=1000 ORLENS_DEMO_LOG_RATE=5000` streams synthetic
  lines into any pod's log.

## Shells

Each shell opened gets its own dock tab: `Shell: ns/pod` for a container, or
`Node: name` (`src/backend/exec.rs`, `src/ui/terminal/`). Each tab holds one TTY
`exec` session and one `alacritty_terminal` grid. The grid keeps a scrollback of
10 000 lines, so memory per tab is bounded by its columns × 10 000 cells. Output
is parsed on the UI thread, once per frame-sized batch. Rendering takes a
snapshot of only the visible cells. Closing a tab, or switching context, drops
the session.

- Node shells run in a temporary pod `orlens-node-shell-*` in `kube-system`:
  privileged, `hostPID`/`hostNetwork`/`hostIPC`, pinned to the node, tolerating
  every taint. The shell is `nsenter -t 1` into the host's namespaces. The pod
  is deleted when its tab closes, when its context is switched away from, and
  on quit. On quit, `Backend::on_quit` cleanups block for up to 3 s before the
  runtime stops. If the tab closes while the pod is still starting, the pod is
  deleted once it comes up. A pod left behind by a killed app sleeps out its
  24 h and exits. Leftovers carry the label `orlens/node-shell=true`.
- In demo mode, shells show "Not available in demo mode."

## Overview pages

Workloads › Overview and Cluster (`src/ui/overview/`) keep their own compact
rows (`src/backend/store/rows/overview.rs`), separate from the list views'
rows, and only while the page is open. Leaving the page, or switching
namespace or context, drops the page entity and with it every watch and
poller it started.

- Workloads › Overview watches pods, deployments, daemon sets, stateful sets,
  replica sets, jobs, cron jobs and events in the selected namespace (all
  when none is picked). A pod row keeps its status, owner uid, interned
  labels and summed requests/limits (16 bytes); a deployment its interned
  template labels; the other workloads only uid, name and namespace. Status
  counts are recomputed per watch batch, not per frame. Deployments are
  matched to pods through an index by (namespace, label, value).
- Cluster watches nodes and pods cluster-wide, and only `type=Warning`
  events (field selector), since only warnings are shown. Node rows keep
  role, warning condition messages, capacity and allocatable.
- Prometheus is looked for once per poller (every provider's lookup at once,
  first match in Freelens's order) and queried every minute through the API
  server's service proxy: 13 range queries, at most a few hundred points
  each. A fixed custom range is queried once. Changing the range or (when
  the cluster has both roles) the node role restarts the poller.
- Without Prometheus, node usage comes from metrics-server every 15 s. The
  page keeps one sample per poll (time plus summed usage of control plane
  and worker nodes, 40 bytes), capped at 5760 samples (24 h, about 230 KiB).

## Measured RSS (store only)

`ORLENS_BENCH_PODS=<n> cargo test --release -- --ignored --nocapture rss`
(`src/backend/store/bench.rs`). Synthetic pods are shaped like real ones: 4
managedFields entries, a 2 KiB `last-applied-configuration` annotation, two
containers, owner reference, 50 namespaces, 200 nodes. Each size runs in its own
process.

| Pods    | Compact rows | Full `Pod` objects |
|--------:|-------------:|-------------------:|
| 10 000  |      2.6 MiB |          147.0 MiB |
| 50 000  |     12.9 MiB |          735.1 MiB |
| 100 000 |     25.6 MiB |         1470.3 MiB |

`size_of::<PodRow>()` is 160 B. With the name and index overhead, each row costs
about 270 B, against about 15 KB for a full object (roughly 57× smaller).

## Whole-app RSS against a live cluster

Pending. Not yet measured on a real cluster. Procedure:

1. `kwokctl create cluster` (or kind with KWOK fake nodes), then create 10k pods
   (e.g. a Deployment with `replicas: 10000` scheduled onto fake nodes).
2. `cargo run --release`, select the context, open Pods (all namespaces).
3. Once the table shows `Name (10000)`, record `ps -o rss= -p $(pidof orlens)`.
   Compare with the idle app (a view that is not watched) to get the store's share.

## Table performance

The resource table is a gpui-component `DataTable` (`src/ui/resource_table/`).
Only visible rows are built. Watch events are applied in frame-sized batches
(`bridge::spawn_batched`) to the table entity only, so `AppShell` does not
re-render per batch. The filter and sort are recomputed once per batch, and only
when the store generation, query or sort changed.

Stress run without a cluster: 10 000 synthetic pods, then about 1000 updates/s
(status, readiness and restart churn, plus creates and deletes), with the
frame-time HUD:

```
ORLENS_DEMO_PODS=10000 ORLENS_FPS=1 cargo run --release
```

| Scenario (10k pods, ~1000 updates/s)      | Result                      |
|-------------------------------------------|-----------------------------|
| Idle window, updates streaming            | ~21% CPU, 142 MiB RSS       |
| Fling-scrolling top to bottom             | Pending: read the HUD       |
