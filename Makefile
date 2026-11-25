CARGO ?= cargo

# Strict lint levels (clippy all + pedantic + nursery) are configured in Cargo.toml [lints].
CLIPPY_FLAGS := -D warnings

.PHONY: all lint fmt test coverage build release run run-release clean install-desktop

all: lint test build

lint:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --all-targets --all-features -- $(CLIPPY_FLAGS)

fmt:
	$(CARGO) fmt --all

# Integration tests start a k3s cluster in Docker (src/backend/testutil.rs); skipped without Docker.
test:
	$(CARGO) test --all-targets; status=$$?; \
	docker ps -aq --filter label=orlens-test=k3s | xargs -r docker rm -f >/dev/null 2>&1; exit $$status

coverage:
	$(CARGO) llvm-cov --summary-only; status=$$?; \
	docker ps -aq --filter label=orlens-test=k3s | xargs -r docker rm -f >/dev/null 2>&1; exit $$status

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
