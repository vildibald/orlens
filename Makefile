# `tools` (scripts/bootstrap-tools.sh) downloads a missing cargo/kubectl/kubelogin into TOOLS_DIR
# and writes env.mk, which puts a downloaded cargo on PATH for the recipes below.
TOOLS_DIR ?= .bin
export TOOLS_DIR
-include $(TOOLS_DIR)/env.mk

CARGO ?= cargo

# Strict lint levels (clippy all + pedantic + nursery) are configured in Cargo.toml [lints].
CLIPPY_FLAGS := -D warnings

.PHONY: tools distclean all lint fmt test coverage build release run run-release clean install-desktop package-mac install-mac package-linux package-appimage package-deb-rpm install-linux uninstall-linux uninstall-mac uninstall

all: lint test build

# Check build prerequisites and download a missing cargo, kubectl or kubelogin into $(TOOLS_DIR).
tools:
	@scripts/bootstrap-tools.sh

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

# clean, plus the tools downloaded into $(TOOLS_DIR).
distclean: clean
	rm -rf $(TOOLS_DIR)

# Install the .desktop entry + icon so the compositor shows the app icon
# (on Wayland the window icon is resolved from the desktop file matching app_id).
PREFIX ?= $(HOME)/.local
install-desktop:
	install -Dm644 assets/icons/orlens.svg $(PREFIX)/share/icons/hicolor/scalable/apps/orlens.svg
	install -Dm644 packaging/orlens.desktop $(PREFIX)/share/applications/orlens.desktop

# macOS: build a .app bundle (icon rendered from assets/icons/orlens.svg) and wrap it in a .dmg.
APP_NAME := orlens
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
DIST := target/dist
APP := $(DIST)/$(APP_NAME).app
DMG := $(DIST)/$(APP_NAME)-$(VERSION)-$(shell uname -m).dmg
APPS_DIR ?= /Applications
# Ad-hoc by default; set SIGN_IDENTITY="Developer ID Application: ..." and CODESIGN_FLAGS="--options runtime --timestamp" to sign for distribution.
SIGN_IDENTITY ?= -
CODESIGN_FLAGS ?=

# Copy the downloaded kubectl/kubelogin (whichever exist in $(TOOLS_DIR)) into $(1).
define bundle_tools
	mkdir -p $(1)
	for t in kubectl kubelogin kubectl-oidc_login; do \
		[ -x $(TOOLS_DIR)/$$t ] && install -m755 $(TOOLS_DIR)/$$t $(1)/$$t || true; \
	done
endef

package-mac: tools
	$(MAKE) release
	@[ "$$(uname)" = Darwin ] || { echo "package-mac only runs on macOS"; exit 1; }
	rm -rf $(DIST)
	mkdir -p $(APP)/Contents/MacOS $(APP)/Contents/Resources $(DIST)/icon $(DIST)/dmg
	qlmanage -t -s 1024 -o $(DIST)/icon assets/icons/orlens.svg >/dev/null 2>&1
	mkdir $(DIST)/icon/$(APP_NAME).iconset
	for s in 16 32 128 256 512; do \
		sips -z $$s $$s $(DIST)/icon/orlens.svg.png --out $(DIST)/icon/$(APP_NAME).iconset/icon_$${s}x$${s}.png >/dev/null; \
		sips -z $$((s * 2)) $$((s * 2)) $(DIST)/icon/orlens.svg.png --out $(DIST)/icon/$(APP_NAME).iconset/icon_$${s}x$${s}@2x.png >/dev/null; \
	done
	iconutil -c icns $(DIST)/icon/$(APP_NAME).iconset -o $(APP)/Contents/Resources/$(APP_NAME).icns
	cp target/release/$(APP_NAME) $(APP)/Contents/MacOS/$(APP_NAME)
	$(call bundle_tools,$(APP)/Contents/Resources/bin)
	sed 's/@VERSION@/$(VERSION)/g' packaging/macos/Info.plist.in > $(APP)/Contents/Info.plist
	codesign --force --deep $(CODESIGN_FLAGS) -s "$(SIGN_IDENTITY)" $(APP)
	cp -R $(APP) $(DIST)/dmg/
	ln -s /Applications $(DIST)/dmg/Applications
	hdiutil create -volname $(APP_NAME) -srcfolder $(DIST)/dmg -ov -format UDZO $(DMG)
	rm -rf $(DIST)/icon $(DIST)/dmg
	@echo "Built $(DMG)"

# Copy the bundle into /Applications (override with APPS_DIR=$HOME/Applications) so Finder and Spotlight find it.
install-mac: package-mac
	rm -rf $(APPS_DIR)/$(APP_NAME).app
	ditto $(APP) $(APPS_DIR)/$(APP_NAME).app
	touch $(APPS_DIR)/$(APP_NAME).app
	mdimport $(APPS_DIR)/$(APP_NAME).app
	@echo "Installed $(APPS_DIR)/$(APP_NAME).app"

# Linux: a tarball laid out as a prefix (bin/, share/applications/, share/icons/),
# so `tar -xzf ... --strip-components=1 -C ~/.local` installs it.
LINUX_PKG := $(APP_NAME)-$(VERSION)-linux-$(shell uname -m)
LINUX_STAGE := $(DIST)/$(LINUX_PKG)
TARBALL := $(DIST)/$(LINUX_PKG).tar.gz

package-linux: tools
	$(MAKE) release
	@[ "$$(uname)" = Linux ] || { echo "package-linux only runs on Linux"; exit 1; }
	rm -rf $(LINUX_STAGE) $(TARBALL)
	install -Dm755 target/release/$(APP_NAME) $(LINUX_STAGE)/bin/$(APP_NAME)
	install -Dm644 assets/icons/orlens.svg $(LINUX_STAGE)/share/icons/hicolor/scalable/apps/orlens.svg
	install -Dm644 packaging/orlens.desktop $(LINUX_STAGE)/share/applications/orlens.desktop
	install -Dm644 LICENSE $(LINUX_STAGE)/share/doc/$(APP_NAME)/LICENSE
	$(call bundle_tools,$(LINUX_STAGE)/libexec/$(APP_NAME)/bin)
	tar -czf $(TARBALL) -C $(DIST) $(LINUX_PKG)
	rm -rf $(LINUX_STAGE)
	@echo "Built $(TARBALL)"

# Linux: an AppImage built with appimagetool (downloaded into target/dist on first use).
# It bundles the binary, desktop entry and icon; X11/Wayland/GPU libraries come from the host.
APPIMAGE := $(DIST)/$(APP_NAME)-$(VERSION)-$(shell uname -m).AppImage
APPDIR := $(DIST)/AppDir
APPIMAGETOOL := $(DIST)/appimagetool-$(shell uname -m).AppImage
APPIMAGETOOL_URL ?= https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-$(shell uname -m).AppImage

package-appimage: tools
	$(MAKE) release
	@[ "$$(uname)" = Linux ] || { echo "package-appimage only runs on Linux"; exit 1; }
	rm -rf $(APPDIR) $(APPIMAGE)
	install -Dm755 target/release/$(APP_NAME) $(APPDIR)/usr/bin/$(APP_NAME)
	install -Dm644 assets/icons/orlens.svg $(APPDIR)/usr/share/icons/hicolor/scalable/apps/orlens.svg
	install -Dm644 packaging/orlens.desktop $(APPDIR)/usr/share/applications/orlens.desktop
	install -Dm644 assets/icons/orlens.svg $(APPDIR)/orlens.svg
	install -Dm644 packaging/orlens.desktop $(APPDIR)/orlens.desktop
	$(call bundle_tools,$(APPDIR)/usr/libexec/$(APP_NAME)/bin)
	ln -s usr/bin/$(APP_NAME) $(APPDIR)/AppRun
	[ -x $(APPIMAGETOOL) ] || { curl -fsSL -o $(APPIMAGETOOL) $(APPIMAGETOOL_URL) && chmod +x $(APPIMAGETOOL); }
	ARCH=$$(uname -m) APPIMAGE_EXTRACT_AND_RUN=1 $(APPIMAGETOOL) $(APPDIR) $(APPIMAGE)
	rm -rf $(APPDIR)
	@echo "Built $(APPIMAGE)"

# Linux: a .deb and an .rpm built with nFPM from packaging/nfpm.yaml (nFPM is
# downloaded into target/dist on first use and checked against its checksum).
NFPM_VERSION := 2.49.0
NFPM_ARCH := $(subst aarch64,arm64,$(shell uname -m))
NFPM_SHA256_x86_64 := 2afaa5ffb5e3493402e31e7c67a5a1fb42133e3f66fc315ca0051934125561c7
NFPM_SHA256_arm64 := d4eee71839e92c68cbd3b101640bad32d2856fc551acae0635be9118e48c9d9c
NFPM := $(DIST)/nfpm-$(NFPM_VERSION)/nfpm
NFPM_URL := https://github.com/goreleaser/nfpm/releases/download/v$(NFPM_VERSION)/nfpm_$(NFPM_VERSION)_Linux_$(NFPM_ARCH).tar.gz
# Also named in packaging/nfpm.yaml.
PKG_ROOT := $(DIST)/pkgroot

package-deb-rpm: tools
	$(MAKE) release
	@[ "$$(uname)" = Linux ] || { echo "package-deb-rpm only runs on Linux"; exit 1; }
	rm -rf $(PKG_ROOT)
	install -Dm755 target/release/$(APP_NAME) $(PKG_ROOT)/bin/$(APP_NAME)
	$(call bundle_tools,$(PKG_ROOT)/libexec/$(APP_NAME)/bin)
	[ -x $(NFPM) ] || { \
		mkdir -p $(dir $(NFPM)) && \
		curl -fsSL -o $(NFPM).tar.gz $(NFPM_URL) && \
		echo "$(NFPM_SHA256_$(NFPM_ARCH))  $(NFPM).tar.gz" | sha256sum -c - && \
		tar -xzf $(NFPM).tar.gz -C $(dir $(NFPM)) nfpm && rm $(NFPM).tar.gz; }
	for p in deb rpm; do \
		VERSION=$(VERSION) PKG_ARCH=$(subst x86_64,amd64,$(NFPM_ARCH)) \
			$(NFPM) package -f packaging/nfpm.yaml -p $$p -t $(DIST)/ || exit 1; \
	done
	rm -rf $(PKG_ROOT)
	@echo "Built the .deb and .rpm in $(DIST)"

# Install the release binary plus desktop entry and icon into PREFIX (default ~/.local;
# PREFIX/bin must be on PATH for the desktop entry's Exec=orlens).
install-linux: tools install-desktop
	$(MAKE) release
	install -Dm755 target/release/$(APP_NAME) $(PREFIX)/bin/$(APP_NAME)
	$(call bundle_tools,$(PREFIX)/libexec/$(APP_NAME)/bin)
	-update-desktop-database $(PREFIX)/share/applications >/dev/null 2>&1
	-gtk-update-icon-cache -q -t $(PREFIX)/share/icons/hicolor >/dev/null 2>&1
	@echo "Installed $(PREFIX)/bin/$(APP_NAME)"

uninstall-linux:
	rm -rf $(PREFIX)/libexec/$(APP_NAME)
	rm -f $(PREFIX)/bin/$(APP_NAME) \
		$(PREFIX)/share/applications/orlens.desktop \
		$(PREFIX)/share/icons/hicolor/scalable/apps/orlens.svg
	-update-desktop-database $(PREFIX)/share/applications >/dev/null 2>&1

uninstall-mac:
	rm -rf $(APPS_DIR)/$(APP_NAME).app
	@echo "Removed $(APPS_DIR)/$(APP_NAME).app"

# Platform-aware install: the app bundle on macOS, binary + desktop entry elsewhere.
install:
ifeq ($(shell uname),Darwin)
	$(MAKE) install-mac
else
	$(MAKE) install-linux
endif

# Platform-aware uninstall, the counterpart of `install`.
uninstall:
ifeq ($(shell uname),Darwin)
	$(MAKE) uninstall-mac
else
	$(MAKE) uninstall-linux
endif
