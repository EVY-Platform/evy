# syntax=docker/dockerfile:1
# EVY spike: Pi coding agent + pi-acp adapter, driven over ACP on stdio.
# Node 24.24.0 on Debian bookworm, multi-arch index digest (arm64 verified).
ARG NODE_IMAGE=node:24-bookworm-slim@sha256:115c0283a4266dd3efe6c0cd3841738842d8fd66fb8b4fd2eebbaee2ff7d27b8

# ---- build pi-acp from a pinned commit (lockfile-pinned deps) ----
FROM ${NODE_IMAGE} AS acp-build
RUN apt-get update \
 && apt-get install -y --no-install-recommends git ca-certificates \
 && rm -rf /var/lib/apt/lists/*
ARG PI_ACP_COMMIT=69377cb5f21f0564624fc7925d5f6c098ce27017
WORKDIR /src/pi-acp
RUN git init -q . \
 && git fetch -q --depth 1 https://github.com/svkozak/pi-acp.git "${PI_ACP_COMMIT}" \
 && git checkout -q FETCH_HEAD \
 && npm ci --ignore-scripts --no-audit --no-fund \
 && npm run build \
 && npm ci --omit=dev --ignore-scripts --no-audit --no-fund \
 && mkdir -p /opt/pi-acp \
 && cp -r dist node_modules package.json /opt/pi-acp/ \
 && echo "${PI_ACP_COMMIT}" > /opt/pi-acp/COMMIT

# ---- runtime ----
FROM ${NODE_IMAGE}
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tini \
 && rm -rf /var/lib/apt/lists/*
ARG PI_VERSION=1.8.0
RUN npm install -g --ignore-scripts --no-audit --no-fund "@earendil-works/pi-coding-agent@${PI_VERSION}" \
 && npm cache clean --force
COPY --from=acp-build /opt/pi-acp /opt/pi-acp
RUN ln -s /opt/pi-acp/dist/index.js /usr/local/bin/pi-acp && chmod +x /opt/pi-acp/dist/index.js

# Profile (Pi agent dir + pi-acp session map) lives under ~/.pi -> mount one volume there.
# NPM_CONFIG_OFFLINE: pi-acp @69377cb runs `npm view @earendil-works/pi-coding-agent version`
# on every session/new (ignores PI_OFFLINE) and may emit a "New version available" chunk.
ENV HOME=/home/node \
    PI_CODING_AGENT_DIR=/home/node/.pi/agent \
    PI_OFFLINE=1 \
    PI_SKIP_VERSION_CHECK=1 \
    NPM_CONFIG_OFFLINE=true \
    NODE_ENV=production
RUN mkdir -p /home/node/.pi/agent /workspace && chown -R node:node /home/node /workspace
USER node
WORKDIR /workspace
VOLUME ["/home/node/.pi", "/workspace"]
LABEL org.opencontainers.image.title="evy-spike-pi" \
      evy.pi.version="${PI_VERSION}"
# tini: PID 1 that forwards SIGTERM and reaps the pi children pi-acp spawns.
ENTRYPOINT ["/usr/bin/tini", "--", "pi-acp"]
