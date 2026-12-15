# Ubuntu image for scripts/linux-test.sh. Package names are the distro's; the
# values that also live in config/linux-test.json arrive as build args.
# RUSTUP_HOME and this CARGO_HOME are the toolchain. The harness mounts a
# different CARGO_HOME for the test user; this one stays on PATH.

ARG BASE_IMAGE
FROM ${BASE_IMAGE}

# gcc is rustc's linker (`cc`). zstd's CLI is what the Ollama installer
# extracts with; libzstd-dev is the library GPUI links. lspci and lshw are
# left out on purpose: without them the Ollama installer stops after the
# binary instead of adding a GPU driver. systemd is absent, so it does not
# start a service.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        clang \
        cmake \
        pkg-config \
        gcc \
        libc6-dev \
        make \
        git \
        curl \
        ca-certificates \
        zstd \
        libzstd-dev \
        libxkbcommon-dev \
        libxkbcommon-x11-dev \
        libwayland-dev \
        libxcb1-dev \
        libx11-xcb-dev \
        fontconfig \
        libfontconfig1-dev \
        libfreetype6-dev \
        libasound2-dev \
        libssl-dev \
        libvulkan-dev \
        mesa-vulkan-drivers \
        fonts-dejavu-core \
        jq \
        xvfb \
        xauth \
        x11-utils \
        imagemagick \
        iproute2 \
    && rm -rf /var/lib/apt/lists/* \
    && if [ ! -e /usr/bin/cc ]; then ln -s gcc /usr/bin/cc; fi \
    && fc-cache -f

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:${PATH}

ARG RUST_CHANNEL
RUN curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o /tmp/rustup-init.sh \
    && sh /tmp/rustup-init.sh -y --no-modify-path --default-toolchain "${RUST_CHANNEL}" \
        --profile minimal --component rustfmt --component clippy \
    && rm /tmp/rustup-init.sh \
    && chmod -R a+rX "${RUSTUP_HOME}" "${CARGO_HOME}"

ARG OLLAMA_INSTALL_URL
ARG OLLAMA_VERSION
RUN curl -fsSL "${OLLAMA_INSTALL_URL}" -o /tmp/ollama-install.sh \
    && OLLAMA_VERSION="${OLLAMA_VERSION}" sh /tmp/ollama-install.sh \
    && rm /tmp/ollama-install.sh \
    && command -v ollama

# The same Nextest release CI installs. The script selects the architecture and checks the archive checksum.
RUN curl --proto '=https' --tlsv1.2 -fsSL https://get.nexte.st/install.sh -o /tmp/nextest-install.sh \
    && sh /tmp/nextest-install.sh --version 0.9.154 --install-dir /usr/local/cargo/bin \
    && rm /tmp/nextest-install.sh \
    && chmod a+rX /usr/local/cargo/bin/cargo-nextest

# useradd --create-home writes /home/$TEST_USER; runuser sets HOME from that.
# Stay root: the inside script chowns volumes, then drops to this user.
ARG TEST_USER
ARG TEST_UID
RUN useradd --create-home --uid "${TEST_UID}" --shell /bin/bash "${TEST_USER}"

WORKDIR /src
