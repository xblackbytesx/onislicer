# OniSlicer — Docker-driven build system.
#
# The host needs ONLY Docker. `make build` runs the whole toolchain inside the
# builder image and drops binaries in ./dist. There is no local Rust dependency.
#
#   make image     build the builder image (run once / when Dockerfile changes)
#   make build     cross-compile the CLI (linux x86_64+arm64, windows x86_64) + wasm gate
#   make app       build the native desktop GUI for THIS host (needs a local toolchain or the image)
#   make package-linux    the release downloads for Linux (AppImage, deb, rpm, Arch, tar.gz) in dist/release
#   make install-desktop  install the launcher entry + icon (gives the window its title-bar icon)
#   make bundle-macos     assemble dist/OniSlicer.app (run on macOS)
#   make icons     regenerate the app icons (png/ico/icns) after changing the artwork
#   make test      run the test suite inside the builder
#   make screenshots  render the README pictures into docs/screenshots (software GPU, reproducible)
#   make site      look at the website and the documentation on http://localhost:8000
#   make docs      build the documentation from docs/ into site/docs, and check its links
#   make site-pictures  render the website's pictures into site/img, from our own mascot
#   make docs-pictures  render the documentation's pictures into docs/img
#   make compare OURS=a.goo REF=b.goo [REPORT=page.html]  pixel-compare two slices into an HTML page
#   make clippy    lint
#   make fmt       format
#   make clean     remove target/ and dist/
#
# Override IMAGE / DOCKER as needed.

IMAGE   ?= onislicer-builder
DOCKER  ?= docker
TTY     ?= -t
PWD_DIR := $(shell pwd)

# Run a command inside the builder image, mounting the repo and caching cargo/target.
# `target/` is a named volume (fast, no host clutter), so artifacts must be copied to the
# bind-mounted ./dist from *inside* the container. HOST_UID/GID let us chown them back.
RUN = $(DOCKER) run --rm $(TTY) \
	-e HOST_UID=$(shell id -u) -e HOST_GID=$(shell id -g) \
	-v "$(PWD_DIR)":/src \
	-v onislicer-cargo-registry:/usr/local/cargo/registry \
	-v onislicer-target:/src/target \
	-w /src $(IMAGE)

WASM_CRATES = -p oni-types -p oni-geo -p oni-slice -p oni-support -p oni-hollow -p oni-scene -p oni-profiles -p oni-formats -p oni-core

.PHONY: image build build-linux build-windows build-wasm app package-linux install-desktop uninstall-desktop bundle-macos icons test test-goo screenshots site site-pictures docs docs-pictures oni compare clippy fmt fmt-check clean clean-cache dist-dirs

image:
	$(DOCKER) build -t $(IMAGE) -f docker/builder.Dockerfile .

build: build-linux build-windows build-wasm
	@echo "==> Binaries in ./dist"

dist-dirs:
	@mkdir -p dist

build-linux: dist-dirs
	$(RUN) sh -c 'cargo zigbuild --release -p oni-cli \
		--target x86_64-unknown-linux-gnu --target aarch64-unknown-linux-gnu && \
		cp target/x86_64-unknown-linux-gnu/release/oni  dist/oni-linux-x86_64 && \
		cp target/aarch64-unknown-linux-gnu/release/oni dist/oni-linux-arm64 && \
		chown -R $$HOST_UID:$$HOST_GID dist Cargo.lock'

build-windows: dist-dirs
	$(RUN) sh -c 'cargo zigbuild --release -p oni-cli --target x86_64-pc-windows-gnu && \
		cp target/x86_64-pc-windows-gnu/release/oni.exe dist/oni-windows-x86_64.exe && \
		chown -R $$HOST_UID:$$HOST_GID dist Cargo.lock'

# wasm "gate": the core vertical must keep compiling for the browser (no native-only deps).
build-wasm:
	$(RUN) cargo build --release --target wasm32-unknown-unknown $(WASM_CRATES)

# Native GUI for the current host (Linux build inside the container; runs on a Linux desktop).
# Also stages the desktop entry + icon next to the binary (see `install-desktop` to activate them).
app: dist-dirs
	$(RUN) sh -c 'cargo build --release -p oni-gui && \
		cp target/release/onislicer dist/onislicer && \
		chown -R $$HOST_UID:$$HOST_GID dist Cargo.lock'
	@cp packaging/onislicer.desktop dist/
	@cp crates/oni-gui/assets/icon.png dist/onislicer.png
	@echo "==> dist/onislicer  (run 'make install-desktop' for the title-bar icon + launcher entry)"

# The release downloads for Linux, x86_64. The `.2.28` is the oldest C library they run on (Debian
# 10, Ubuntu 20.04, RHEL 8); zig links against it, so the build machine's own version is irrelevant.
LINUX_TARGET = x86_64-unknown-linux-gnu
package-linux: dist-dirs
	@rm -rf dist/release
	$(RUN) sh -c 'set -e; \
		cargo zigbuild --locked --release -p oni-gui -p oni-cli --target $(LINUX_TARGET).2.28; \
		packaging/notices.sh linux target/THIRD-PARTY-LICENSES.txt; \
		SOURCE_DATE_EPOCH=$(shell git log -1 --format=%ct) packaging/linux/package.sh \
			target/$(LINUX_TARGET)/release target/THIRD-PARTY-LICENSES.txt dist/release; \
		chown -R $$HOST_UID:$$HOST_GID dist'

# Install the desktop entry + icon into the user's XDG dirs. This is what gives the window its
# **title-bar icon and proper name on Wayland**: compositors resolve those by matching the window's
# app_id (`onislicer`) to <app_id>.desktop — running the binary alone can't supply them, because
# winit 0.30 has no Wayland icon protocol. Harmless on X11 (where the embedded icon already works).
install-desktop:
	@install -Dm644 packaging/onislicer.desktop \
		$(HOME)/.local/share/applications/onislicer.desktop
	@install -Dm644 crates/oni-gui/assets/icon.png \
		$(HOME)/.local/share/icons/hicolor/256x256/apps/onislicer.png
	@update-desktop-database $(HOME)/.local/share/applications 2>/dev/null || true
	@gtk-update-icon-cache -f -t $(HOME)/.local/share/icons/hicolor 2>/dev/null || true
	@echo "==> Installed launcher + icon. If OniSlicer is running, restart it to pick them up."
	@echo "    (Exec=onislicer expects the binary on PATH — e.g. symlink dist/onislicer into ~/.local/bin)"

uninstall-desktop:
	@rm -f $(HOME)/.local/share/applications/onislicer.desktop
	@rm -f $(HOME)/.local/share/icons/hicolor/256x256/apps/onislicer.png
	@update-desktop-database $(HOME)/.local/share/applications 2>/dev/null || true
	@echo "==> Removed launcher + icon."

# The app for this Mac, as Finder and the Dock want it. Must run **on a Mac**: Apple's frameworks are
# not in the builder image. The release download is packaging/macos/package.sh, the Windows one
# packaging/windows/package.ps1; both run on GitHub.
bundle-macos: dist-dirs
	@cargo build --locked --release -p oni-gui -p oni-cli
	@packaging/macos/bundle.sh target/release dist/OniSlicer.app
	@echo "==> dist/OniSlicer.app"

# Regenerate the app icons (png/ico/icns) from the single source drawing. Only needed when the artwork
# changes; the outputs are committed. `--preview` writes a magnified sheet of the small sizes.
icons:
	@cargo run --release --manifest-path packaging/icongen/Cargo.toml -- crates/oni-gui/assets
	@echo "==> Regenerated crates/oni-gui/assets/icon.{png,ico,icns}"

test:
	$(RUN) cargo test --workspace --features oni-core/parallel

# The README pictures: the real app, scripted and rendered without a window on Mesa's lavapipe
# (a CPU Vulkan driver), so they come out the same on every machine. Uses the built-in oni, and
# the Sukuna torso from the ignored screenshots/ folder for the four pictures of a large model.
screenshots:
	$(RUN) sh -c 'icd=$$(ls /usr/share/vulkan/icd.d/lvp_icd.*.json 2>/dev/null | head -n1); \
		[ -n "$$icd" ] || { echo "No lavapipe in the builder image: run make image first."; exit 1; }; \
		VK_ICD_FILENAMES=$$icd cargo test --release -p oni-gui readme_screenshots -- --ignored --nocapture && \
		chown -R $$HOST_UID:$$HOST_GID docs/screenshots Cargo.lock'

# The website (site/, published by .github/workflows/pages.yml) is plain files. Only the
# documentation is built: mdBook turns docs/ into site/docs.
docs:
	$(RUN) sh -c 'python3 site/tools/docs.py && chown -R $$HOST_UID:$$HOST_GID site/docs'

SITE_PORT    ?= 8000
PYTHON_IMAGE ?= python:3.13-slim
PYTHON = $(DOCKER) run --rm $(TTY) -v "$(PWD_DIR)":/src -w /src $(PYTHON_IMAGE)
site: docs
	@echo "==> http://localhost:$(SITE_PORT)"
	@$(DOCKER) run --rm $(TTY) --init -v "$(PWD_DIR)/site":/site:ro -p 127.0.0.1:$(SITE_PORT):8000 \
		$(PYTHON_IMAGE) python3 -m http.server --directory /site

# The built-in models, sculpted again. Only needed after a change to site/tools/oni.py or daruma.py.
oni:
	$(PYTHON) sh -c 'pip install -q --root-user-action=ignore -r site/tools/requirements.txt && \
		python3 site/tools/oni.py crates/oni-gui/assets/oni.3mf && \
		python3 site/tools/daruma.py crates/oni-gui/assets/daruma.3mf && \
		chown $(shell id -u):$(shell id -g) crates/oni-gui/assets/oni.3mf crates/oni-gui/assets/daruma.3mf'

# Its pictures: the real app slices and photographs the oni (as `screenshots` does), then they are
# cropped and compressed.
site-pictures:
	@mkdir -p site/build
	$(RUN) sh -c 'icd=$$(ls /usr/share/vulkan/icd.d/lvp_icd.*.json 2>/dev/null | head -n1); \
		[ -n "$$icd" ] || { echo "No lavapipe in the builder image: run make image first."; exit 1; }; \
		VK_ICD_FILENAMES=$$icd ONI_SHOTS_OUT=/src/site/build/shots \
			cargo test --release -p oni-gui site_pictures -- --ignored --nocapture && \
		chown -R $$HOST_UID:$$HOST_GID site/build Cargo.lock'
	$(PYTHON) sh -c 'pip install -q --root-user-action=ignore -r site/tools/requirements.txt && \
		python3 site/tools/pictures.py site/build/shots site/img && \
		chown -R $(shell id -u):$(shell id -g) site/build site/img'

# The pictures of the documentation: the app goes through the guide by itself.
docs-pictures:
	@mkdir -p site/build
	$(RUN) sh -c 'icd=$$(ls /usr/share/vulkan/icd.d/lvp_icd.*.json 2>/dev/null | head -n1); \
		[ -n "$$icd" ] || { echo "No lavapipe in the builder image: run make image first."; exit 1; }; \
		VK_ICD_FILENAMES=$$icd ONI_SHOTS_OUT=/src/site/build/docs-shots \
			cargo test --release -p oni-gui docs_pictures -- --ignored --nocapture --test-threads=1 && \
		chown -R $$HOST_UID:$$HOST_GID site/build Cargo.lock'
	$(PYTHON) sh -c 'pip install -q --root-user-action=ignore -r site/tools/requirements.txt && \
		python3 site/tools/pictures.py --docs site/build/docs-shots docs/img && \
		chown -R $(shell id -u):$(shell id -g) docs/img'

# Compare our slice with another slicer's of the same plate and write an HTML page (verdicts,
# score, pictures). Both files must sit inside the repo (it is all the container sees), e.g. the
# ignored feedback-data/. The page lands next to OURS unless REPORT says otherwise.
REPORT ?= $(basename $(OURS))-comparison.html
compare:
	@[ -n "$(OURS)" ] && [ -n "$(REF)" ] || { \
		echo "Usage: make compare OURS=ours.goo REF=reference.goo [REPORT=page.html]"; \
		ls feedback-data/*.goo >/dev/null 2>&1 && { echo "Files in feedback-data/:"; ls -1 feedback-data/*.goo | sed 's/^/  /'; }; \
		exit 1; }
	@for f in "$(OURS)" "$(REF)"; do [ -f "$$f" ] || { echo "No such file: $$f"; exit 1; }; done
	@for f in "$(OURS)" "$(REF)" "$(REPORT)"; do \
		case "$$(realpath -m "$$f")/" in "$(PWD_DIR)"/*) ;; \
		*) echo "$$f is outside $(PWD_DIR): only the repo is mounted in the builder."; exit 1;; esac; done
	$(RUN) sh -c 'cargo run --release -q -p oni-cli -- inspect "$(OURS)" --compare "$(REF)" --report "$(REPORT)" && \
		chown $$HOST_UID:$$HOST_GID "$(REPORT)"'

# Byte-diff the GOO encoder against the MIT reference `goo` crate (dev-dependency).
test-goo:
	$(RUN) cargo test -p oni-formats --features goo-reference

clippy:
	$(RUN) cargo clippy --workspace --all-targets --features oni-core/parallel -- -D warnings

fmt:
	$(RUN) cargo fmt --all

fmt-check:
	$(RUN) cargo fmt --all --check

# `target/` lives in a Docker volume, so host-side clean only needs ./dist.
clean:
	rm -rf dist

# Drop the cached cargo registry + target volumes too (forces a full rebuild next time).
clean-cache: clean
	-$(DOCKER) volume rm onislicer-target onislicer-cargo-registry
