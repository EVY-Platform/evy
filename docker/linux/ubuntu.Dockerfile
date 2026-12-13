# Ubuntu image for scripts/linux-test.sh. Package names are the distro's; the
# values that also live in config/linux-test.json arrive as build args.
# Paths below match rustup_home and toolchain_cargo_home in that file. The
# harness mounts a different CARGO_HOME for the test user; this one holds the
# toolchain, which stays on PATH.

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
        docker.io \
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

# The engine package creates group docker; groupadd -f covers one that did not.
# useradd's home is /home/$TEST_USER, which is home_prefix in the config.
# Stay root: the inside script chowns volumes and starts dockerd, then drops
# to this user.
ARG TEST_USER
ARG TEST_UID
RUN groupadd -f docker \
    && useradd --create-home --uid "${TEST_UID}" --groups docker --shell /bin/bash "${TEST_USER}"

WORKDIR /src
