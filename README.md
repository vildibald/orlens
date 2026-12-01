# orlens

A native Kubernetes desktop client written in Rust on top of [GPUI](https://github.com/zed-industries/zed).

It keeps every kubeconfig context one click away: live resource tables backed by watchers, a details drawer with YAML editing and apply, streaming pod logs, terminal shells into containers and nodes, port-forwarding, and CPU/memory charts from metrics-server or Prometheus.

Unlike Electron-based tools, orlens never keeps full API objects in memory. Watchers convert each object into a compact row on the background thread — about 270 B per pod against roughly 15 KB for a full `Pod` object — so 100k pods stay in the tens of megabytes. Watches, pollers and streams run only while their view is open, and are dropped when you switch resource, namespace or context. See [docs/memory.md](docs/memory.md) for the full design.

## Features

- **All your contexts**, read from your kubeconfig, with OIDC / `kubelogin` exec auth and refresh-token logins.
- **Resource views** for workloads, network, config, storage and cluster kinds, backed by watches: filter, sort, group, and a details drawer with metadata, labels, owners, conditions, events and YAML (with or without `managedFields`).
- **YAML editing** with a diff against the server's dry-run result, and ConfigMap / Secret editors that mask secret values until you ask.
- **Pod logs** in their own dock tabs: timestamps, follow with reconnect, ring-buffered and downloadable without a size limit.
- **Shells** into containers, and node shells through a temporary privileged pod that is cleaned up when the tab closes.
- **Port forwards** with local listeners and liveness, plus **metrics and charts** from metrics-server or a Prometheus found in the cluster.
- **Overview pages** for workloads and the whole cluster, with warning events and usage history.
- Demo mode: `ORLENS_DEMO_PODS=10000 ORLENS_FPS=1 cargo run --release` drives the UI without a cluster.

## Building

Linux and macOS are supported; Windows support is a TODO.

### Prerequisites

- A C toolchain and `pkg-config` — `freetype` is compiled from source.
- [rustup](https://rustup.rs) and the Rust toolchain it installs (1.85 or newer; the crate uses edition 2024):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup default stable
```

- `kubectl` should already be on your `PATH`; exec-auth plugins such as `kubelogin` are only needed by kubeconfigs that use them.

#### Linux

Install the C toolchain and the development libraries for the GPUI windowing backends:

```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config \
    libx11-dev libxcb1-dev libxcb-xkb-dev libxkbcommon-dev \
    libfreetype-dev libfontconfig-dev libwayland-dev
```

```sh
# Fedora
sudo dnf install gcc pkgconf-pkg-config \
    libX11-devel libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel \
    freetype-devel fontconfig-devel wayland-devel
```

Rendering picks EGL or Vulkan from your GPU drivers at runtime, and Wayland sessions additionally need `libwayland-client` (pulled in by any desktop session).

#### macOS

Assuming [Homebrew](https://brew.sh) is installed:

```sh
xcode-select --install          # C toolchain (clang, make) and the macOS SDK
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
make install
```

### Linux package

```sh
make package-linux              # target/dist/orlens-<version>-linux-<arch>.tar.gz (bin/, share/applications/, share/icons/)
make install-linux              # installs binary, desktop entry and icon into ~/.local (override with PREFIX=...)
make uninstall-linux            # removes them again
```

The tarball is laid out as a prefix: `tar -xzf orlens-*.tar.gz --strip-components=1 -C ~/.local`.

### macOS app bundle

```sh
make package-mac                # target/dist/orlens-<version>-<arch>.dmg, icon rendered from assets/icons/orlens.svg
make install-mac                # also copies orlens.app into /Applications (override with APPS_DIR=...) for Finder/Spotlight
```

The bundle is ad-hoc signed only, so a copy downloaded from elsewhere needs right-click > Open on first launch.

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
