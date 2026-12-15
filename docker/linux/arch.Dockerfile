# Arch image for scripts/linux-test.sh. Official Arch publishes no arm64 image;
# the outer script passes --platform when the config sets one (linux/amd64).
# Package names are the distro's. The X11 half of xkbcommon, which GPUI links,
# is its own package (libxkbcommon-x11).
# Xvfb is shipped as xorg-server-xvfb. RUSTUP_HOME and this CARGO_HOME are the
# toolchain; the test user's CARGO_HOME is a volume.

ARG BASE_IMAGE
FROM ${BASE_IMAGE}

# Pacman supplies ollama. The install URL and version are still build args so
# this file and the Ubuntu one share one docker build command; Ubuntu is what
# pins the version the fixtures were recorded with.
ARG OLLAMA_INSTALL_URL
ARG OLLAMA_VERSION
LABEL evy.ollama.install="${OLLAMA_INSTALL_URL}" \
      evy.ollama.version="${OLLAMA_VERSION}"

# pacman's download sandbox needs seccomp and Landlock calls that are missing
# when this amd64 image runs under emulation.
RUN sed -i 's/^#DisableSandbox/DisableSandbox/' /etc/pacman.conf \
    && grep -q '^DisableSandbox' /etc/pacman.conf \
    && pacman -Syu --noconfirm \
    && pacman -S --noconfirm --needed \
        clang \
        cmake \
        pkgconf \
        gcc \
        make \
        git \
        curl \
        ca-certificates \
        zstd \
        libxkbcommon \
        libxkbcommon-x11 \
        wayland \
        libxcb \
        libx11 \
        fontconfig \
        freetype2 \
        alsa-lib \
        openssl \
        vulkan-icd-loader \
        vulkan-headers \
        vulkan-swrast \
        ttf-dejavu \
        jq \
        xorg-server-xvfb \
        xorg-xauth \
        xorg-xwininfo \
        imagemagick \
        iproute2 \
        ollama \
    && if [ ! -e /usr/bin/cc ]; then ln -s gcc /usr/bin/cc; fi \
    && fc-cache -f \
    && rm -rf /var/cache/pacman/pkg/*

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:${PATH}

ARG RUST_CHANNEL
RUN curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o /tmp/rustup-init.sh \
    && sh /tmp/rustup-init.sh -y --no-modify-path --default-toolchain "${RUST_CHANNEL}" \
        --profile minimal --component rustfmt --component clippy \
    && rm /tmp/rustup-init.sh \
    && chmod -R a+rX "${RUSTUP_HOME}" "${CARGO_HOME}"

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
