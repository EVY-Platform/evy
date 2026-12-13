# syntax=docker/dockerfile:1
# EVY runtime: Pi coding agent + pi-acp adapter, driven over ACP on stdio.
# A build template: EVY supplies every ARG from config/runtimes/pi/image.json and fills in the
# exec-form ENTRYPOINT (which cannot expand ARGs) from the same resource before building.
ARG NODE_IMAGE

# ---- build pi-acp from a pinned commit (lockfile-pinned deps) ----
FROM ${NODE_IMAGE} AS acp-build
RUN apt-get update \
 && apt-get install -y --no-install-recommends git ca-certificates \
 && rm -rf /var/lib/apt/lists/*
ARG PI_ACP_REPOSITORY
ARG PI_ACP_COMMIT
ARG PI_ACP_SOURCE
ARG PI_ACP_PREFIX
WORKDIR ${PI_ACP_SOURCE}
RUN git init -q . \
 && git fetch -q --depth 1 "${PI_ACP_REPOSITORY}" "${PI_ACP_COMMIT}" \
 && git checkout -q FETCH_HEAD \
 && npm ci --ignore-scripts --no-audit --no-fund \
 && npm run build \
 && npm ci --omit=dev --ignore-scripts --no-audit --no-fund \
 && mkdir -p "${PI_ACP_PREFIX}" \
 && cp -r dist node_modules package.json "${PI_ACP_PREFIX}/" \
 && echo "${PI_ACP_COMMIT}" > "${PI_ACP_PREFIX}/COMMIT"

# ---- runtime ----
FROM ${NODE_IMAGE}
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tini \
 && rm -rf /var/lib/apt/lists/*
ARG PI_PACKAGE
ARG PI_VERSION
RUN npm install -g --ignore-scripts --no-audit --no-fund "${PI_PACKAGE}@${PI_VERSION}" \
 && npm cache clean --force
ARG PI_ACP_PREFIX
ARG PI_ACP_BIN
COPY --from=acp-build ${PI_ACP_PREFIX} ${PI_ACP_PREFIX}
RUN ln -s "${PI_ACP_PREFIX}/dist/index.js" "${PI_ACP_BIN}" && chmod +x "${PI_ACP_PREFIX}/dist/index.js"

# Profile (Pi agent dir + pi-acp session map) lives under PI_HOME -> mount one volume there.
# NPM_CONFIG_OFFLINE: pi-acp @69377cb runs `npm view <pi package> version` on every session/new
# (ignores PI_OFFLINE) and may emit a "New version available" chunk.
ARG PI_USER
ARG PI_USER_HOME
ARG PI_HOME
ARG PI_AGENT_DIR
ARG PI_OFFLINE
ARG PI_SKIP_VERSION_CHECK
ARG NPM_CONFIG_OFFLINE
ARG NODE_ENV
ARG WORKSPACE
ENV HOME=${PI_USER_HOME} \
    PI_CODING_AGENT_DIR=${PI_AGENT_DIR} \
    PI_OFFLINE=${PI_OFFLINE} \
    PI_SKIP_VERSION_CHECK=${PI_SKIP_VERSION_CHECK} \
    NPM_CONFIG_OFFLINE=${NPM_CONFIG_OFFLINE} \
    NODE_ENV=${NODE_ENV}
RUN mkdir -p "${PI_AGENT_DIR}" "${WORKSPACE}" \
 && chown -R "${PI_USER}:${PI_USER}" "${PI_USER_HOME}" "${WORKSPACE}"
USER ${PI_USER}
WORKDIR ${WORKSPACE}
VOLUME ${PI_HOME} ${WORKSPACE}
ARG IMAGE_TITLE
LABEL org.opencontainers.image.title="${IMAGE_TITLE}" \
      evy.pi.version="${PI_VERSION}"
# tini: PID 1 that forwards SIGTERM and reaps the pi children pi-acp spawns.
ENTRYPOINT {{entrypoint}}
