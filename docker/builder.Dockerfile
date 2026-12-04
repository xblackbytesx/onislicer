# OniSlicer cross-compilation builder.
# One Linux image that can produce Linux / Windows / macOS native binaries and a
# wasm bundle, so the host needs *only* Docker — no local Rust toolchain.
#
# Strategy: cargo-zigbuild uses Zig as the cross C linker, which is the simplest
# way to cross-compile (incl. macOS-from-Linux) from a single image.
#
# NOTE: building the GUI (oni-app, which pulls winit/wgpu) for macOS additionally
# needs the macOS SDK and Apple frameworks; `make build` therefore cross-compiles the
# headless CLI for Linux/Windows and verifies the wasm gate. The GUI builds natively
# (`make app`) or on a macOS CI runner at release time. See AGENTS.md > Build system.

FROM rust:1.99-bookworm

ARG ZIG_VERSION=0.13.0

# mesa-vulkan-drivers + libvulkan1: lavapipe, the CPU Vulkan driver `make screenshots` renders on.
RUN apt-get update \
 && apt-get install -y --no-install-recommends xz-utils curl ca-certificates \
    mesa-vulkan-drivers libvulkan1 \
 && rm -rf /var/lib/apt/lists/*

# Zig (cross linker used by cargo-zigbuild)
RUN set -eux; \
    arch="$(uname -m)"; \
    url="https://ziglang.org/download/${ZIG_VERSION}/zig-linux-${arch}-${ZIG_VERSION}.tar.xz"; \
    curl -fsSL "$url" -o /tmp/zig.tar.xz; \
    mkdir -p /opt/zig; \
    tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1; \
    ln -s /opt/zig/zig /usr/local/bin/zig; \
    rm /tmp/zig.tar.xz; \
    zig version

# Pinned for reproducibility. 0.23.x requires rustc >= 1.88 (the base image is newer).
RUN cargo install cargo-zigbuild --version 0.23.4 --locked

# Install exactly the toolchain `rust-toolchain.toml` pins, with its components and targets, and
# make it the default. The base image's own toolchain can be a different patch release (the
# `1.99` tag follows the newest 1.99.x); when it is, rustup finds the pinned one "missing" and
# downloads all of it again on every `docker run`, since the containers are thrown away.
# Keep this version and the lists in step with rust-toolchain.toml.
ARG RUST_TOOLCHAIN=1.99.0
RUN rustup toolchain install "${RUST_TOOLCHAIN}" --profile minimal \
      --component rustfmt --component clippy \
      --target x86_64-unknown-linux-gnu \
      --target aarch64-unknown-linux-gnu \
      --target x86_64-pc-windows-gnu \
      --target aarch64-apple-darwin \
      --target x86_64-apple-darwin \
      --target wasm32-unknown-unknown \
 && rustup default "${RUST_TOOLCHAIN}"

WORKDIR /src
