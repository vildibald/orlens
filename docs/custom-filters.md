# Custom filters

The sidebar has two tabs. **Resources** lists the built-in views, your sidebar sections and every discovered kind. **Custom Filters** lists your filters. A filter selects objects, not kinds: it takes any of these:

- a **label selector** in Kubernetes syntax: `app=web`, `tier!=db`, `env in (prod,staging)`, `track notin (canary)`, `release`, `!legacy`, `replicas>2`
- a **field selector**: `status.phase=Running`, `spec.nodeName!=node-1`, `metadata.namespace=prod`; escape `,`, `=` and `\` in a value with `\`
- **namespaces**: one or more; a filter's views ignore the namespace picker
- a **name** pattern: a wildcard (`web-*`) or a `/regex/`

Each kind that holds a matching object gets an item under the filter, which opens that kind's usual table with the filter applied. The selectors are sent to the API server. The namespaces (when there are several) and the name pattern are applied as rows arrive.

A filter looks in the kinds its group / version / kind patterns pick, with the same syntax as sidebar sections. With none, it looks in every kind the cluster serves: orlens lists each one once (a single object, with the selectors), and shows those with a match. A kind that a selector doesn't apply to counts as empty, so `status.phase=Running` across every kind finds Pods only. Every kind leaves out `metrics.k8s.io`: pod and node metrics copy their pod's labels, but they are readings, not objects. Name the group to look in it anyway. **Rescan** (right-click the filter) looks again. Unlike sidebar sections, filters never move a kind out of the Resources tab.

Add a filter with **Add Filter…** at the top of the tab, edit one with **Edit Filter…** (right-click it), or start one from any resource with **New Filter for This Kind…** (right-click it). In the editor, each selector is a list of requirements, one per row: a key (or field), an operator picked from a menu (labels: exists, does not exist, `=`, `!=`, in, not in, `>`, `<`; fields: `=`, `!=`) and its values. The builder escapes field values for you. **Edit as text** switches to the selector in Kubernetes syntax, and **Use builder** goes back once the text is valid. In `settings.toml`, filters for every cluster go in `[[filters]]`; filters for one context go in `[[context_filters.<context>]]`:

```toml
[[filters]]
name = "Payments"
label_selector = "team=payments,tier in (web,api)"
field_selector = "metadata.namespace!=kube-system"
namespaces = ["prod", "staging"]
object_name = "payments-*"

[[filters.resources]]   # optional; leave out to look in every kind
group = "apps"
kind = "Deployment"
```

In demo mode, demo pods have no labels: only a filter's namespaces and name pattern apply to them.
