CARGO ?= cargo

# Strict lint levels (clippy all + pedantic + nursery) are configured in Cargo.toml [lints].
CLIPPY_FLAGS := -D warnings

.PHONY: all lint fmt test build release run run-release clean install-desktop

all: lint test build

lint:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --all-targets --all-features -- $(CLIPPY_FLAGS)

fmt:
	$(CARGO) fmt --all

test:
	$(CARGO) test --all-targets

build:
	$(CARGO) build

release:
	$(CARGO) build --release

run:
	$(CARGO) run

run-release:
	$(CARGO) run --release

clean:
	$(CARGO) clean

# Install the .desktop entry + icon so the compositor shows the app icon
# (on Wayland the window icon is resolved from the desktop file matching app_id).
PREFIX ?= $(HOME)/.local
install-desktop:
	install -Dm644 assets/icons/orlens.svg $(PREFIX)/share/icons/hicolor/scalable/apps/orlens.svg
	install -Dm644 packaging/orlens.desktop $(PREFIX)/share/applications/orlens.desktop
