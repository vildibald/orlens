# orlens

![orlens screenshot](docs/picture.png)

A native Kubernetes desktop client written in Rust on top of [GPUI](https://github.com/zed-industries/zed).

It keeps every kubeconfig context one click away: live resource tables backed by watchers, a details drawer with YAML editing and apply, streaming pod logs, terminal shells into containers and nodes, port-forwarding, and CPU/memory charts from metrics-server or Prometheus.

Unlike Electron-based tools, orlens never keeps full API objects in memory. Watchers convert each object into a compact row on the background thread — about 270 B per pod against roughly 15 KB for a full `Pod` object — so 100k pods stay in the tens of megabytes. Watches, pollers and streams run only while their view is open, and are dropped when you switch resource, namespace or context. See [docs/memory.md](docs/memory.md) for the full design.

## Features

- **All your contexts**, read from your kubeconfig, with OIDC / `kubelogin` exec auth and refresh-token logins. Auth programs (exec plugins, gcp `cmd-path`) from kubeconfigs pasted or loaded in orlens run only after you trust them, once per file or always for a whole source (or, for a kubeconfig loaded as a file, for every kubeconfig in its folder); the default kubeconfig is trusted as kubectl trusts it. Trust choices are kept in `~/.orlens/trusted-auth`. Bare auth commands are looked up on the `PATH` orlens started with, then in common install folders (`~/.krew/bin`, `~/.local/bin`, Homebrew, asdf/mise shims and so on); orlens never runs your shell profile to find them, and warns when a resolved program sits where other users could replace it. A login URL that a plugin prints is shown for you to copy, never opened by orlens.
- **Resource views** for workloads, network, config, storage and cluster kinds, backed by watches: filter, sort, group, and a details drawer with metadata, labels, owners, conditions, events and YAML (with or without `managedFields`).
- **YAML editing** with a diff against the server's dry-run result, and ConfigMap / Secret editors that mask secret values until you ask.
- **Pod logs** in their own dock tabs: timestamps, follow with reconnect, ring-buffered and downloadable without a size limit.
- **Shells** into containers, and node shells through a temporary privileged pod that is cleaned up when the tab closes.
- **Port forwards** with local listeners and liveness, plus **metrics and charts** from metrics-server or a Prometheus found in the cluster.
- **Overview pages** for workloads and the whole cluster, with warning events and usage history.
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

### Release downloads

[GitHub releases](https://github.com/vildibald/orlens/releases) carry a macOS `.dmg` (Apple Silicon), and for Linux x86_64 a `.deb`, an `.rpm`, a tarball and an AppImage. The app is not notarized: after copying it from the `.dmg`, clear the download quarantine once with `xattr -dr com.apple.quarantine /Applications/orlens.app`. The Homebrew cask does this for you. Install the `.deb` with `sudo apt install ./orlens_*_amd64.deb`, or the `.rpm` with `sudo dnf install ./orlens-*.x86_64.rpm`. Or extract the Linux tarball into `~/.local` with `tar -xzf orlens-*-linux-*.tar.gz --strip-components=1 -C ~/.local`.

To build from source instead, see below.

## Building

Linux and macOS are supported; Windows support is a TODO.

### Prerequisites

- A C toolchain — and on Linux `pkg-config` plus the development libraries listed below. `freetype` is compiled from source.

`make install` also checks for `cargo` (Rust 1.85 or newer; the crate uses edition 2024), [`kubectl`](https://kubernetes.io/docs/tasks/tools/) and [`kubelogin`](https://github.com/int128/kubelogin) (`kubectl oidc-login`, only needed for OIDC exec auth). Anything missing is downloaded (checksum-verified) into the git-ignored `.bin/` folder — Rust via rustup into `.bin/cargo`, `kubectl` and `kubelogin` as plain binaries. The downloaded `kubectl`/`kubelogin` are copied next to the installed app (`orlens.app/Contents/Resources/bin` on macOS, `~/.local/libexec/orlens/bin` on Linux) and used as a fallback when they are not on your `PATH`, including in the dock's terminal tabs. Run `make tools` to do just that step, `SKIP_TOOLS=1 make ...` to skip it, and `make distclean` to remove `.bin/`.

To install them yourself instead:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
# macOS
brew install kubectl int128/kubelogin/kubelogin
# Linux: kubectl via your distro or the official docs, kubelogin via krew or a release binary
kubectl krew install oidc-login
```

#### Linux

Install the C toolchain and the development libraries for the GPUI windowing backends:

```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config \
    libx11-dev libxcb1-dev libxcb-xkb-dev libxkbcommon-dev libxkbcommon-x11-dev \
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
