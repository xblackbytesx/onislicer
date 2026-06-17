# OniSlicer — Docker-driven build system.
#
# The host needs ONLY Docker. `make build` runs the whole toolchain inside the
# builder image and drops binaries in ./dist. There is no local Rust dependency.
#
#   make image     build the builder image (run once / when Dockerfile changes)
#   make build     cross-compile the CLI (linux x86_64+arm64, windows x86_64) + wasm gate
#   make app       build the native desktop GUI for THIS host (needs a local toolchain or the image)
#   make test      run the test suite inside the builder
#   make clippy    lint
#   make fmt       format
#   make clean     remove target/ and dist/
#
# Override IMAGE / DOCKER as needed.

IMAGE   ?= onislicer-builder
DOCKER  ?= docker
PWD_DIR := $(shell pwd)

# Run a command inside the builder image, mounting the repo and caching cargo/target.
# `target/` is a named volume (fast, no host clutter), so artifacts must be copied to the
# bind-mounted ./dist from *inside* the container. HOST_UID/GID let us chown them back.
RUN = $(DOCKER) run --rm -t \
	-e HOST_UID=$(shell id -u) -e HOST_GID=$(shell id -g) \
	-v "$(PWD_DIR)":/src \
	-v onislicer-cargo-registry:/usr/local/cargo/registry \
	-v onislicer-target:/src/target \
	-w /src $(IMAGE)

WASM_CRATES = -p oni-types -p oni-geo -p oni-slice -p oni-support -p oni-profiles -p oni-formats -p oni-core

.PHONY: image build build-linux build-windows build-wasm app test test-goo clippy fmt fmt-check clean clean-cache dist-dirs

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
app: dist-dirs
	$(RUN) sh -c 'cargo build --release -p oni-app && \
		cp target/release/oni-app dist/oni-app && \
		chown -R $$HOST_UID:$$HOST_GID dist Cargo.lock'

test:
	$(RUN) cargo test --workspace --features oni-core/parallel

# Byte-diff the GOO encoder against the MIT reference `goo` crate (dev-dependency).
test-goo:
	$(RUN) cargo test -p oni-formats --features goo-reference

clippy:
	$(RUN) cargo clippy --workspace --all-targets -- -D warnings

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
