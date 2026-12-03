#!/bin/sh
# Make sure the tools `make install` needs exist: cargo/rustc (build time) and
# kubectl/kubelogin (bundled into the install, found by the app at runtime).
# Anything already on PATH is used as is; anything missing is downloaded into
# $TOOLS_DIR (default .bin). Writes $TOOLS_DIR/env.mk for the Makefile.
# SKIP_TOOLS=1 skips everything (CI that provides its own tools).
set -eu

TOOLS_DIR=${TOOLS_DIR:-.bin}
MIN_RUST=1.85

[ "${SKIP_TOOLS:-0}" = 1 ] && exit 0

case "$(uname -s)" in
Darwin) os=darwin ;;
Linux) os=linux ;;
*) echo "bootstrap-tools: unsupported OS $(uname -s)" >&2; exit 1 ;;
esac
case "$(uname -m)" in
x86_64 | amd64) arch=amd64 ;;
arm64 | aarch64) arch=arm64 ;;
*) echo "bootstrap-tools: unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac

mkdir -p "$TOOLS_DIR"
TOOLS_DIR=$(cd "$TOOLS_DIR" && pwd)
: >"$TOOLS_DIR/env.mk"

have() { command -v "$1" >/dev/null 2>&1; }
fetch() { curl --proto '=https' --tlsv1.2 -fsSL "$1" -o "$2"; }

sha256_of() {
	if have sha256sum; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# --- system build dependencies: checked, never installed (needs sudo/brew) ---
missing=
have cc || missing="$missing cc"
if [ "$os" = linux ]; then
	if have pkg-config; then
		pkg-config --exists freetype2 fontconfig || missing="$missing freetype/fontconfig-dev"
	else
		missing="$missing pkg-config"
	fi
fi
if [ "$os" = darwin ] && ! xcode-select -p >/dev/null 2>&1; then
	missing="$missing xcode-command-line-tools"
fi
if [ -n "$missing" ]; then
	echo "bootstrap-tools: missing system dependencies:$missing" >&2
	echo "See the Building section of README.md for how to install them." >&2
	exit 1
fi

# --- cargo / rustc ---
rust_ok() {
	have cargo && have rustc || return 1
	v=$(rustc --version | cut -d' ' -f2)
	[ "$(printf '%s\n%s\n' "$MIN_RUST" "$v" | sort -V | head -1)" = "$MIN_RUST" ]
}
if rust_ok; then
	echo "cargo: using $(command -v cargo)"
elif [ -x "$TOOLS_DIR/cargo/bin/cargo" ]; then
	echo "cargo: using $TOOLS_DIR/cargo/bin/cargo"
else
	echo "cargo: installing rustup into $TOOLS_DIR"
	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' EXIT
	fetch https://sh.rustup.rs "$tmp/rustup-init.sh"
	RUSTUP_HOME="$TOOLS_DIR/rustup" CARGO_HOME="$TOOLS_DIR/cargo" \
		sh "$tmp/rustup-init.sh" -y --no-modify-path --profile minimal --default-toolchain stable
fi
if ! rust_ok && [ -x "$TOOLS_DIR/cargo/bin/cargo" ]; then
	{
		echo "export RUSTUP_HOME := $TOOLS_DIR/rustup"
		echo "export CARGO_HOME := $TOOLS_DIR/cargo"
		echo "export PATH := $TOOLS_DIR/cargo/bin:\$(PATH)"
	} >>"$TOOLS_DIR/env.mk"
fi

# --- kubectl ---
if have kubectl; then
	echo "kubectl: using $(command -v kubectl)"
elif [ -x "$TOOLS_DIR/kubectl" ]; then
	echo "kubectl: using $TOOLS_DIR/kubectl"
else
	echo "kubectl: downloading into $TOOLS_DIR"
	tmp=$(mktemp -d)
	ver=$(curl --proto '=https' --tlsv1.2 -fsSL https://dl.k8s.io/release/stable.txt)
	base="https://dl.k8s.io/release/$ver/bin/$os/$arch/kubectl"
	fetch "$base" "$tmp/kubectl"
	want=$(curl --proto '=https' --tlsv1.2 -fsSL "$base.sha256")
	[ "$(sha256_of "$tmp/kubectl")" = "$want" ] || { echo "kubectl: checksum mismatch" >&2; rm -rf "$tmp"; exit 1; }
	chmod +x "$tmp/kubectl"
	mv "$tmp/kubectl" "$TOOLS_DIR/kubectl"
	rm -rf "$tmp"
fi

# --- kubelogin (int128/kubelogin; also reachable as `kubectl oidc-login`) ---
if have kubelogin || have kubectl-oidc_login; then
	echo "kubelogin: using $(command -v kubelogin || command -v kubectl-oidc_login)"
elif [ -x "$TOOLS_DIR/kubelogin" ]; then
	echo "kubelogin: using $TOOLS_DIR/kubelogin"
else
	echo "kubelogin: downloading into $TOOLS_DIR"
	have unzip || { echo "bootstrap-tools: unzip is required to unpack kubelogin" >&2; exit 1; }
	tmp=$(mktemp -d)
	base=https://github.com/int128/kubelogin/releases/latest/download
	zip="kubelogin_${os}_${arch}.zip"
	fetch "$base/$zip" "$tmp/$zip"
	want=$(curl --proto '=https' --tlsv1.2 -fsSL "$base/$zip.sha256" | cut -d' ' -f1)
	[ -n "$want" ] && [ "$(sha256_of "$tmp/$zip")" = "$want" ] || { echo "kubelogin: checksum mismatch" >&2; rm -rf "$tmp"; exit 1; }
	unzip -q -o "$tmp/$zip" kubelogin -d "$tmp"
	chmod +x "$tmp/kubelogin"
	mv "$tmp/kubelogin" "$TOOLS_DIR/kubelogin"
	cp "$TOOLS_DIR/kubelogin" "$TOOLS_DIR/kubectl-oidc_login"
	rm -rf "$tmp"
fi
