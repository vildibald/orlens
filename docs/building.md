# Building

Linux and macOS are supported; Windows support is a TODO.

## Prerequisites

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

## Compile and run

```sh
git clone <this repo>
cd orlens
make build        # cargo build
make run          # cargo run
make release      # cargo build --release, LTO + stripped
./target/release/orlens
```

The app reads your existing kubeconfig (`~/.kube/config` and `$KUBECONFIG`); nothing else has to be configured.

## Install to OS

```sh
make install                    # app bundle in /Applications on macOS; binary, desktop entry and icon in ~/.local on Linux
make uninstall                  # removes them again (PREFIX=... / APPS_DIR=... override the locations)
```

## Development

```sh
make lint         # cargo fmt --check + clippy (all, pedantic, nursery, deny)
make test         # cargo test --all-targets
make all          # lint + test + build
```

Measured store cost, independent of a cluster:

```sh
ORLENS_BENCH_PODS=10000 cargo test --release -- --ignored --nocapture rss
```
