# <img src="assets/icons/orlens.svg" alt="" width="40" height="40" align="absmiddle"> orlens

![orlens screenshot](docs/picture.png)

A native Kubernetes desktop client written in Rust on top of [GPUI](https://github.com/zed-industries/zed).

It keeps every kubeconfig context one click away: live resource tables backed by watchers, a details drawer with YAML editing and apply, streaming pod logs, terminal shells into containers and nodes, port-forwarding, and CPU/memory charts from metrics-server or Prometheus.

Unlike Electron-based tools, orlens never keeps full API objects in memory. Watchers convert each object into a compact row on the background thread — about 270 B per pod against roughly 15 KB for a full `Pod` object — so 100k pods stay in the tens of megabytes. Watches, pollers and streams run only while their view is open, and are dropped when you switch resource, namespace or context. See [docs/memory.md](docs/memory.md) for the full design.

## Features

- **All your contexts**, in tabs: your kubeconfigs, folders, or contexts listed and fetched by commands of yours (see [Context tabs](#context-tabs)). Read from your kubeconfig, with OIDC / `kubelogin` exec auth and refresh-token logins. Auth programs (exec plugins, gcp `cmd-path`) from kubeconfigs pasted or loaded in orlens run only after you trust them, once per file or always for a whole source (or, for a kubeconfig loaded as a file, for every kubeconfig in its folder); the default kubeconfig is trusted as kubectl trusts it. Trust choices are kept in `~/.orlens/trusted-auth`. Bare auth commands are looked up on the `PATH` orlens started with, then in common install folders (`~/.krew/bin`, `~/.local/bin`, Homebrew, asdf/mise shims and so on); orlens never runs your shell profile to find them, and warns when a resolved program sits where other users could replace it. A login URL that a plugin prints is shown for you to copy, never opened by orlens.
- **Resource views** for workloads, network, config, storage and cluster kinds, backed by watches: filter, sort, group, and a details drawer with metadata, labels, owners, conditions, events and YAML (with or without `managedFields`).
- **Custom filters** in their own sidebar tab: the objects matching Kubernetes label and field selectors, namespaces and a name pattern, across the kinds you pick or all of them (see [Custom filters](#custom-filters)).
- **Custom namespaces**: group objects by the value of a label (e.g. `team`) and pick a group, such as `Team: payments`, from the namespace picker as if it were a namespace (see [Custom namespaces](#custom-namespaces)).
- **YAML editing** with a diff against the server's dry-run result, and ConfigMap / Secret editors that mask secret values until you ask.
- **Pod logs** in their own dock tabs: timestamps, follow with reconnect, ring-buffered and downloadable without a size limit.
- **Shells** into containers, and node shells through a temporary pod that is cleaned up when the tab closes. Besides the built-in privileged pod, you can define your own node-shell pods in Settings (any Pod manifest, with an optional container and command), or local commands that reach the node without a pod (e.g. `ssh`, see [Node-shell commands](#node-shell-commands)), and pick a default. Right-click a node's Shell button to start another one.
- **Port forwards** with local listeners and liveness, plus **metrics and charts** from metrics-server or a Prometheus found in the cluster.
- **Overview pages** for workloads and the whole cluster, with warning events and usage history.
- Demo mode: `ORLENS_DEMO_PODS=10000 ORLENS_FPS=1 cargo run --release` drives the UI without a cluster.

### Context tabs

The contexts window has tabs. **Kubeconfigs** holds the contexts of your default kubeconfig and of the kubeconfigs you loaded. Add your own tabs with **+**: each one is filled either from a **folder** of kubeconfigs, or by two **commands** of yours, for tools that know your clusters and hand out kubeconfigs:

- The **list command** prints one item per line (blank lines and `#` comments are skipped). Its items show in the tab.
- The **fetch command** gets a kubeconfig for item `{name}`. It prints the kubeconfig file's path (its last line), or the kubeconfig YAML itself, which orlens keeps in `~/.orlens/tabs/`. Click an item to fetch it and connect. With **Fetch on connect**, the kubeconfig is fetched again each time one of its contexts is opened, e.g. to renew short-lived credentials. **Fetch all again** runs the fetch command again for every kubeconfig the tab has fetched, and **Fetch kubeconfig again** (right-click a context) for one.

Both commands run on your machine with `/bin/sh -c`; `{name}` and `{tab}` are filled in shell-quoted. Fetched kubeconfigs are scoped to their item so that items never shadow each other's credentials: users and clusters become `item/name`, and a context keeps its name if it contains the item, else becomes the item itself (or `item/name` when there are several). A context whose name is already loaded elsewhere, e.g. in **Kubeconfigs**, is listed in its tab as `tab/name`. A tab can also pick its own default node shell.

The commands run with a terminal of their own, so a tool that asks for a password there (ssh, sudo, git) does not just fail: orlens asks you for it and types it in, then runs the command again. The password is kept until orlens quits, or, if you tick **Save in settings** (or fill in **List password** / **Fetch password** when editing the tab), saved in `settings.toml` as `list_password` / `fetch_password`. Saved passwords are only base64-encoded, which is not encryption: anyone who can read the file can read them.

In `settings.toml`:

```toml
[[context_tabs]]
name = "team-a"
list_command = "my-tool clusters --team a"
fetch_command = "my-tool kubeconfig {name}"
fetch_on_connect = true
node_shell = "ssh"

[[context_tabs]]
name = "lab"
folder = "~/lab/kubeconfigs"
```

The node shell's `{kubeconfig_source}` and `{kubeconfig_dir}` point at the fetched file, so a tool's files kept next to its kubeconfigs (such as an SSH config) can be used.

### Node-shell commands

A node shell can run a command on your machine instead of starting a pod: for example, when your nodes are reachable over SSH. Add one in **Settings → Edit Node Shells…** with the terminal button. orlens fills in the placeholders for the node and runs the line with `/bin/sh -c` in a terminal tab. The same values are also set as environment variables, for scripts. Hover the **?** next to the command for this list:

| Placeholder | Environment variable | Value |
|---|---|---|
| `{node}` | `ORLENS_NODE` | The node's name |
| `{node_ip}` | `ORLENS_NODE_IP` | The node's internal IP (empty if it has none) |
| `{context}` | `ORLENS_CONTEXT` | The kubeconfig context |
| `{cluster}` | `ORLENS_CLUSTER` | The cluster name of the context |
| `{kubeconfig}` | `KUBECONFIG` | A temporary kubeconfig set to the context, removed with the tab |
| `{kubeconfig_source}` | `ORLENS_KUBECONFIG_SOURCE` | The kubeconfig file that defines the context (empty if pasted) |
| `{kubeconfig_dir}` | `ORLENS_KUBECONFIG_DIR` | The folder of that file (empty if pasted) |

Values are shell-quoted for you, so don't quote placeholders yourself. `${…}` and other braces are left to the shell. Example, for an SSH config kept next to each cluster's kubeconfig:

```toml
[[node_shell.commands]]
name = "ssh"
command = "ssh -F {kubeconfig_dir}/ssh-config {node} -t 'sudo su -'"
```

### Custom filters

The sidebar has two tabs. **Resources** lists the built-in views, your sidebar sections and every discovered kind. **Custom Filters** lists your filters. A filter selects objects, not kinds: it takes any of these:

- a **label selector** in Kubernetes syntax: `app=web`, `tier!=db`, `env in (prod,staging)`, `track notin (canary)`, `release`, `!legacy`, `replicas>2`
- a **field selector**: `status.phase=Running`, `spec.nodeName!=node-1`, `metadata.namespace=prod`; escape `,`, `=` and `\` in a value with `\`
- **namespaces**: one or more; a filter's views ignore the namespace picker
- a **name** pattern: a wildcard (`web-*`) or a `/regex/`

Each kind that holds a matching object gets an item under the filter, which opens that kind's usual table with the filter applied. The selectors are sent to the API server. The namespaces (when there are several) and the name pattern are applied as rows arrive.

A filter looks in the kinds its group / version / kind patterns pick, with the same syntax as sidebar sections. With none, it looks in every kind the cluster serves: orlens lists each one once (a single object, with the selectors), and shows those with a match. A kind that a selector doesn't apply to counts as empty, so `status.phase=Running` across every kind finds Pods only. Every kind leaves out `metrics.k8s.io`: pod and node metrics copy their pod's labels, but they are readings, not objects. Name the group to look in it anyway. **Rescan** (right-click the filter) looks again. Unlike sidebar sections, filters never move a kind out of the Resources tab.

Edit filters with **Edit Filters…** at the bottom of the tab, or start one from any resource with **New Filter for This Kind…** (right-click it). In the editor, each selector is a list of requirements, one per row: a key (or field), an operator picked from a menu (labels: exists, does not exist, `=`, `!=`, in, not in, `>`, `<`; fields: `=`, `!=`) and its values. The builder escapes field values for you. **Edit as text** switches to the selector in Kubernetes syntax, and **Use builder** goes back once the text is valid. In `settings.toml`, filters for every cluster go in `[[filters]]`; filters for one context go in `[[context_filters.<context>]]`:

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

### Custom namespaces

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

## Install

### Homebrew (macOS, Apple Silicon)

```sh
# Install
brew install --cask vildibald/tap/orlens

# Update
brew upgrade --cask orlens

# Uninstall
brew uninstall --cask --zap orlens
```

### Debian, Ubuntu (DEB, x86_64)

```sh
# Install or update to the latest release
VERSION=$(curl -fsSL https://api.github.com/repos/vildibald/orlens/releases/latest | sed -n 's/.*"tag_name": *"v\(.*\)".*/\1/p')
curl -fLO "https://github.com/vildibald/orlens/releases/download/v$VERSION/orlens_${VERSION}_amd64.deb"
sudo apt install "./orlens_${VERSION}_amd64.deb"

# Uninstall
sudo apt remove orlens
```

### Fedora, RHEL, openSUSE (RPM, x86_64)

```sh
# Install or update to the latest release
VERSION=$(curl -fsSL https://api.github.com/repos/vildibald/orlens/releases/latest | sed -n 's/.*"tag_name": *"v\(.*\)".*/\1/p')
sudo dnf install "https://github.com/vildibald/orlens/releases/download/v$VERSION/orlens-$VERSION-1.x86_64.rpm"
# (openSUSE: sudo zypper install <the same URL>)

# Uninstall
sudo dnf remove orlens
```

### Release downloads

[GitHub releases](https://github.com/vildibald/orlens/releases) carry a macOS `.dmg` (Apple Silicon), and for Linux x86_64 a `.deb`, an `.rpm`, a tarball and an AppImage. The app is not notarized: after copying it from the `.dmg`, clear the download quarantine once with `xattr -dr com.apple.quarantine /Applications/orlens.app`. The Homebrew cask does this for you. Extract the Linux tarball into `~/.local` with `tar -xzf orlens-*-linux-*.tar.gz --strip-components=1 -C ~/.local`.

To build from source instead, see below.

## Building

Linux and macOS are supported; Windows support is a TODO.

### Prerequisites

The `make` targets download Rust, `kubectl` and `kubelogin` into `.bin/` when they are missing. Install the rest yourself:

```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config curl unzip \
    libx11-dev libxcb1-dev libxcb-xkb-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libfreetype-dev libfontconfig-dev libwayland-dev

# Fedora
sudo dnf install gcc make pkgconf-pkg-config curl unzip \
    libX11-devel libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel \
    freetype-devel fontconfig-devel wayland-devel

# macOS (with Homebrew)
xcode-select --install
brew install pkg-config
```

### Compile and run

```sh
git clone <this repo>
cd orlens
make build        # cargo build
make run          # cargo run
make release      # cargo build --release, LTO + stripped
./target/release/orlens
```

The app reads your existing kubeconfig (`~/.kube/config` and `$KUBECONFIG`); nothing else has to be configured.

### Install to OS

```sh
make install                    # app bundle in /Applications on macOS; binary, desktop entry and icon in ~/.local on Linux
make uninstall                  # removes them again (PREFIX=... / APPS_DIR=... override the locations)
```

### Development

```sh
make lint         # cargo fmt --check + clippy (all, pedantic, nursery, deny)
make test         # cargo test --all-targets
make all          # lint + test + build
```

Measured store cost, independent of a cluster:

```sh
ORLENS_BENCH_PODS=10000 cargo test --release -- --ignored --nocapture rss
```

## License

orlens is licensed under the MIT License — see [LICENSE](LICENSE).

Third-party notices:

- The application icon in `assets/icons/orlens.svg` is derived from the
  [Freelens](https://github.com/freelensapp/freelens) icon, used under the MIT
  License. The full notice, including the OpenLens copyright it carries, is in
  [assets/icons/FREELENS-LICENSE.txt](assets/icons/FREELENS-LICENSE.txt).
- Bundled fonts (Inter, JetBrains Mono) are under the SIL Open Font License —
  see `assets/fonts/*/LICENSE.txt` and `assets/fonts/*/OFL.txt`.
- `alacritty_terminal`, used for the dock's shell tabs, is Apache-2.0.
