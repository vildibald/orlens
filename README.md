# <img src="assets/icons/orlens.svg" alt="" width="40" height="40" align="absmiddle"> orlens

![orlens screenshot](docs/picture.png)

A native Kubernetes desktop client written in Rust on top of [GPUI](https://github.com/zed-industries/zed).

It keeps every kubeconfig context one click away: live resource tables backed by watchers, a details drawer with YAML editing and apply, streaming pod logs, terminal shells into containers and nodes, port-forwarding, and CPU/memory charts from metrics-server or Prometheus.

Unlike Electron-based tools, orlens never keeps full API objects in memory. Watchers convert each object into a compact row on the background thread — about 270 B per pod against roughly 15 KB for a full `Pod` object — so 100k pods stay in the tens of megabytes. Watches, pollers and streams run only while their view is open, and are dropped when you switch resource, namespace or context. See [docs/memory.md](docs/memory.md) for the full design.

## Features

- **All your contexts**, in tabs: kubeconfigs, folders, or contexts fetched by your own commands ([Context tabs](docs/context-tabs.md)), two side by side in a [split view](docs/split-view.md). Exec and OIDC auth run only once trusted ([Auth](docs/auth.md)).
- **Resource views** for workloads, network, config, storage and cluster kinds, backed by watches: filter, sort, group, and a details drawer with labels, owners, events and YAML.
- **Custom filters** by label and field selectors, namespaces and name ([docs](docs/custom-filters.md)), and **custom namespaces** that group objects by a label ([docs](docs/custom-namespaces.md)).
- **YAML editing** with a server dry-run diff, and ConfigMap / Secret editors that mask values.
- **Pod logs** with follow, reconnect and unlimited download.
- **Shells** into containers and nodes, including your own node-shell pods or commands ([docs](docs/node-shell-commands.md)).
- **Port forwards**, **metrics and charts** from metrics-server or Prometheus, and **overview pages** for workloads and the cluster.
- Demo mode: `ORLENS_DEMO_PODS=10000 ORLENS_FPS=1 cargo run --release` drives the UI without a cluster.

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

To build from source instead, see [docs/building.md](docs/building.md).

## Building

Linux and macOS are supported. See [docs/building.md](docs/building.md) for prerequisites, `make` targets and development commands. For a quick start: `make release && ./target/release/orlens`.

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
