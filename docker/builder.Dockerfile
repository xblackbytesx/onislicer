# OniSlicer cross-compilation builder.
# One Linux image that can produce Linux / Windows / macOS native binaries and a
# wasm bundle, so the host needs *only* Docker — no local Rust toolchain.
#
# Strategy: cargo-zigbuild uses Zig as the cross C linker, which is the simplest
# way to cross-compile (incl. macOS-from-Linux) from a single image.
#
# NOTE: building the GUI (oni-gui, which pulls winit/wgpu) for macOS additionally
# needs the macOS SDK and Apple frameworks; `make build` therefore cross-compiles the
# headless CLI for Linux/Windows and verifies the wasm gate. The GUI builds natively
# (`make app`) or on a macOS CI runner at release time. See AGENTS.md > Build system.

FROM rust:1.99-bookworm

# The checksums are ziglang.org's own (download/index.json); update them with the version.
ARG ZIG_VERSION=0.13.0
ARG ZIG_SHA256_X86_64=d45312e61ebcc48032b77bc4cf7fd6915c11fa16e4aad116b66c9468211230ea
ARG ZIG_SHA256_AARCH64=041ac42323837eb5624068acd8b00cd5777dac4cf91179e8dad7a7e90dd0c556

# mesa-vulkan-drivers + libvulkan1: lavapipe, the CPU Vulkan driver `make screenshots` renders on.
# squashfs-tools, desktop-file-utils, appstream: `make package-linux`.
RUN apt-get update \
 && apt-get install -y --no-install-recommends xz-utils curl ca-certificates \
    mesa-vulkan-drivers libvulkan1 \
    squashfs-tools desktop-file-utils appstream \
 && rm -rf /var/lib/apt/lists/*

# Zig (cross linker used by cargo-zigbuild)
RUN set -eux; \
    arch="$(uname -m)"; \
    case "$arch" in \
      x86_64) sum="$ZIG_SHA256_X86_64" ;; \
      aarch64) sum="$ZIG_SHA256_AARCH64" ;; \
      *) echo "no Zig checksum for $arch"; exit 1 ;; \
    esac; \
    url="https://ziglang.org/download/${ZIG_VERSION}/zig-linux-${arch}-${ZIG_VERSION}.tar.xz"; \
    curl -fsSL "$url" -o /tmp/zig.tar.xz; \
    echo "$sum  /tmp/zig.tar.xz" | sha256sum -c -; \
    mkdir -p /opt/zig; \
    tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1; \
    ln -s /opt/zig/zig /usr/local/bin/zig; \
    rm /tmp/zig.tar.xz; \
    zig version

# What `make package-linux` needs: nfpm writes the .deb, .rpm and Arch packages, cargo-about the
# third-party license notices, and the runtime is the first part of the AppImage (always x86_64,
# as that is what is packaged). The checksums are the projects' own; update them with the versions.
ARG NFPM_VERSION=2.49.2
ARG NFPM_SHA256_X86_64=494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15
ARG NFPM_SHA256_AARCH64=c8fbda66464c76d0dff238ac6edbca5d818c14b333a10611f7dd9a492b7cefde
ARG ABOUT_VERSION=0.9.3
ARG ABOUT_SHA256_X86_64=3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4
ARG ABOUT_SHA256_AARCH64=eb4d9ff6ebd2518152a8308729431a04b3836e71d2bd5ead7aea69f91a71162e
ARG APPIMAGE_RUNTIME_VERSION=20251108
ARG APPIMAGE_RUNTIME_SHA256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
ENV APPIMAGE_RUNTIME=/opt/appimage/runtime-x86_64
RUN set -eux; \
    arch="$(uname -m)"; \
    case "$arch" in \
      x86_64) nfpm_arch=x86_64; nfpm_sum="$NFPM_SHA256_X86_64"; about_sum="$ABOUT_SHA256_X86_64" ;; \
      aarch64) nfpm_arch=arm64; nfpm_sum="$NFPM_SHA256_AARCH64"; about_sum="$ABOUT_SHA256_AARCH64" ;; \
      *) echo "no packaging tools for $arch"; exit 1 ;; \
    esac; \
    about="cargo-about-${ABOUT_VERSION}-${arch}-unknown-linux-musl"; \
    curl -fsSL "https://github.com/goreleaser/nfpm/releases/download/v${NFPM_VERSION}/nfpm_${NFPM_VERSION}_Linux_${nfpm_arch}.tar.gz" -o /tmp/nfpm.tar.gz; \
    curl -fsSL "https://github.com/EmbarkStudios/cargo-about/releases/download/${ABOUT_VERSION}/${about}.tar.gz" -o /tmp/about.tar.gz; \
    curl -fsSL --create-dirs "https://github.com/AppImage/type2-runtime/releases/download/${APPIMAGE_RUNTIME_VERSION}/runtime-x86_64" -o "$APPIMAGE_RUNTIME"; \
    echo "$nfpm_sum  /tmp/nfpm.tar.gz" | sha256sum -c -; \
    echo "$about_sum  /tmp/about.tar.gz" | sha256sum -c -; \
    echo "$APPIMAGE_RUNTIME_SHA256  $APPIMAGE_RUNTIME" | sha256sum -c -; \
    tar -xzf /tmp/nfpm.tar.gz -C /usr/local/bin nfpm; \
    tar -xzf /tmp/about.tar.gz -C /usr/local/bin --strip-components=1 "$about/cargo-about"; \
    rm /tmp/nfpm.tar.gz /tmp/about.tar.gz

# mdBook makes the documentation of the website. The Website workflow reads this version too.
ARG MDBOOK_VERSION=0.5.4
ARG MDBOOK_SHA256_X86_64=5222beabd3e37dc5be0d18ff99b79058469354db5c220153a1b92db5ba12be89
ARG MDBOOK_SHA256_AARCH64=753e5c5c363ee8a56972344dcf91466f005a51db84a7aeffe427ae3ef83d6d44
RUN set -eux; \
    arch="$(uname -m)"; \
    case "$arch" in \
      x86_64) sum="$MDBOOK_SHA256_X86_64" ;; \
      aarch64) sum="$MDBOOK_SHA256_AARCH64" ;; \
      *) echo "no mdBook checksum for $arch"; exit 1 ;; \
    esac; \
    curl -fsSL "https://github.com/rust-lang/mdBook/releases/download/v${MDBOOK_VERSION}/mdbook-v${MDBOOK_VERSION}-${arch}-unknown-linux-musl.tar.gz" -o /tmp/mdbook.tar.gz; \
    echo "$sum  /tmp/mdbook.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/mdbook.tar.gz -C /usr/local/bin mdbook; \
    rm /tmp/mdbook.tar.gz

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
