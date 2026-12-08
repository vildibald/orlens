# Custom namespaces

A custom namespace groups objects by a label instead of by their namespace: objects with the same value of the label belong together, whatever namespace they are in. Each custom namespace has a **name** and a **grouping label**. Every value of the label found in the cluster is offered at the bottom of the namespace picker as `name: value`. For example, a custom namespace named `Team` with label `team` offers `Team: payments` and `Team: search`.

Picking one shows the objects labelled `team=payments` across every namespace. The label selector is sent to the API server, and it narrows cluster-scoped kinds (Nodes, PersistentVolumes, ClusterRoles…) too. With a custom filter open, both label selectors apply. The overview pages show all namespaces while a custom namespace is picked.

orlens finds the values by listing, metadata only, the objects that have the label among Namespaces, Pods, Services, ConfigMaps, Secrets, PersistentVolumeClaims, Deployments, StatefulSets, DaemonSets, ReplicaSets, Jobs and CronJobs. It looks again when you connect and every 30 seconds after that. Kinds you may not list are skipped.

When the label is on other kinds too, such as custom resources, Ingresses or ServiceAccounts, add them as **kinds to scan**. Group, version and kind each take a wildcard (`*`, `?`) or a `/regex/`, the same as in custom sections and filters. A blank field matches anything, and the core group is `core`. These kinds are scanned as well as the default ones, once the cluster's kinds are discovered.

Edit custom namespaces with the tag button next to the namespace picker, or under Settings → Sidebar. Each one is offered in every cluster or only in the current one, like filters. In `settings.toml`:

```toml
[[custom_namespaces]]
name = "Team"
label = "team"
resources = [
  { group = "*.cert-manager.io" },
  { group = "gateway.networking.k8s.io", kind = "/route$/" },
]

[[context_custom_namespaces.my-context]]
name = "App"
label = "app.kubernetes.io/part-of"
```
