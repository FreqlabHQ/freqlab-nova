# Linux build container for Freqlab Nova.
#
# Ubuntu 22.04 sets the glibc floor (2.35) for shipped plugins. Mount the repository at
# /nova and keep CARGO_HOME and the target directory in volumes:
#
#   docker build -t nova-linux tools/linux
#   docker run --rm -v "$PWD":/nova -v nova-cargo:/cargo -v nova-target:/target nova-linux \
#     cargo test --workspace
FROM ubuntu:22.04

ARG RUST_VERSION=1.101.0
ARG NODE_MAJOR=22

ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/cargo \
    CARGO_TARGET_DIR=/target \
    CARGO_INCREMENTAL=0 \
    PATH=/cargo/bin:/opt/rustup-cargo/bin:$PATH

# Build tools; the -dev packages for GTK/WebKitGTK (the vendored wry, built by the workspace
# but not linked into plugins), X11 (host_window, the standalone), the standalone's audio
# backends (ALSA, JACK, PipeWire) and gtkmm (the VST3 SDK's validator build); Xvfb for
# windowed tests.
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config cmake ninja-build git curl ca-certificates unzip xz-utils \
      file binutils python3 \
      libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev \
      libx11-dev libx11-xcb-dev libxcb1-dev libxkbcommon-dev libxrandr-dev libxcursor-dev \
      libxinerama-dev libxi-dev libgl-dev libfontconfig1-dev libfreetype-dev \
      libasound2-dev libjack-jackd2-dev libpipewire-0.3-dev libxdo-dev \
      libgtkmm-3.0-dev xvfb xauth \
    && rm -rf /var/lib/apt/lists/*

# clap-wrapper needs CMake 3.27 or newer (policy CMP0149); 22.04 ships 3.22.
ARG CMAKE_VERSION=3.31.6
RUN curl -fsSL "https://github.com/Kitware/CMake/releases/download/v${CMAKE_VERSION}/cmake-${CMAKE_VERSION}-linux-$(uname -m).tar.gz" \
      | tar -xz -C /opt \
    && ln -sf /opt/cmake-${CMAKE_VERSION}-linux-$(uname -m)/bin/* /usr/local/bin/

# Node for the editor builds (pnpm through corepack).
RUN curl -fsSL "https://deb.nodesource.com/setup_${NODE_MAJOR}.x" | bash - \
    && apt-get install -y --no-install-recommends nodejs \
    && corepack enable \
    && rm -rf /var/lib/apt/lists/*

# The toolchain lives in the image; CARGO_HOME (registry, git checkouts, installed tools)
# is meant to be a volume.
RUN curl -fsSL https://sh.rustup.rs | CARGO_HOME=/opt/rustup-cargo sh -s -- -y --profile minimal \
      --no-modify-path --default-toolchain "${RUST_VERSION}" --component clippy,rustfmt

WORKDIR /nova
