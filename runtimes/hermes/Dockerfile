# EVY runtime: slim Hermes image for ACP-only use (no s6, no Chromium/Node/TUI/webapp).
# Hermes is installed from the pinned source tag with uv and the configured extras.
# SQLite is rebuilt like the official image does: Debian trixie's 3.46.1 has the WAL-reset bug and
# Hermes falls back to journal_mode=DELETE on every DB when it sees it.
# A build template: EVY supplies every ARG from config/runtimes/hermes/image.json and fills in the
# exec-form ENTRYPOINT and CMD (which cannot expand ARGs) from the same resource before building.
ARG SQLITE_BUILD_IMAGE
ARG PYTHON_IMAGE
ARG UV_IMAGE

FROM ${UV_IMAGE} AS uv

FROM ${SQLITE_BUILD_IMAGE} AS sqlite_build
ARG SQLITE_AUTOCONF_VERSION
ARG SQLITE_SHA256
ARG SQLITE_URL
ARG SQLITE_CFLAGS
ARG SQLITE_PREFIX
RUN apt-get update && apt-get install -y --no-install-recommends build-essential ca-certificates curl \
 && curl -fsSL -o /tmp/sqlite.tar.gz "${SQLITE_URL}" \
 && echo "${SQLITE_SHA256}  /tmp/sqlite.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/sqlite.tar.gz -C /tmp && cd "/tmp/sqlite-autoconf-${SQLITE_AUTOCONF_VERSION}" \
 && CFLAGS="${SQLITE_CFLAGS}" ./configure --prefix="${SQLITE_PREFIX}" --disable-static \
 && make -j"$(nproc)" && make install

FROM ${PYTHON_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates tini && rm -rf /var/lib/apt/lists/*
ARG SQLITE_PREFIX
ARG SQLITE_LIBRARY
ARG SQLITE_MINIMUM
COPY --from=sqlite_build ${SQLITE_PREFIX}/lib/${SQLITE_LIBRARY} /usr/local/lib/
# Replace Debian's libsqlite3.so.0 in place (python's _sqlite3 resolves the distro path first).
RUN for f in $(find /usr/lib -name 'libsqlite3.so.0*'); do ln -sf "/usr/local/lib/${SQLITE_LIBRARY}" "$f"; done && ldconfig \
 && python3 -c "import sqlite3,sys; m=tuple(int(p) for p in sys.argv[1].split('.')); v=sqlite3.sqlite_version_info; sys.exit('old sqlite '+sqlite3.sqlite_version) if v<m else print('sqlite', sqlite3.sqlite_version)" "${SQLITE_MINIMUM}"
COPY --from=uv /uv /usr/local/bin/uv

ARG HERMES_VERSION
ARG HERMES_REF
ARG HERMES_COMMIT
ARG HERMES_REPOSITORY
ARG HERMES_INSTALL
ARG HERMES_EXTRAS
RUN git clone --depth 1 --branch "${HERMES_REF}" "${HERMES_REPOSITORY}" "${HERMES_INSTALL}" \
 && test "$(git -C "${HERMES_INSTALL}" rev-parse HEAD)" = "${HERMES_COMMIT}" \
 && rm -rf "${HERMES_INSTALL}/.git" "${HERMES_INSTALL}/website" "${HERMES_INSTALL}/apps" "${HERMES_INSTALL}/tests"
WORKDIR ${HERMES_INSTALL}
RUN set -- ; for extra in ${HERMES_EXTRAS}; do set -- "$@" --extra "${extra}"; done \
 && uv sync --frozen --no-dev "$@" --python /usr/local/bin/python3 && rm -rf /root/.cache/uv
# Version identity for `hermes --version` / ACP agentInfo (the official image writes the same stamp).
ARG HERMES_INSTALL_STAMP
RUN printf '%s\n' "${HERMES_INSTALL_STAMP}" > "${HERMES_INSTALL}/install-stamp.json"

ARG HERMES_VENV_BIN
ARG HERMES_HOME
ARG PYTHONUNBUFFERED
ARG PYTHONDONTWRITEBYTECODE
ARG HERMES_USER
ARG HERMES_UID
ENV PATH=${HERMES_VENV_BIN}:$PATH \
    HERMES_HOME=${HERMES_HOME} \
    PYTHONUNBUFFERED=${PYTHONUNBUFFERED} \
    PYTHONDONTWRITEBYTECODE=${PYTHONDONTWRITEBYTECODE}
RUN useradd -u "${HERMES_UID}" -m -d "${HERMES_HOME}" "${HERMES_USER}"
USER ${HERMES_USER}
WORKDIR ${HERMES_HOME}
LABEL evy.hermes.version="${HERMES_VERSION}"
# Long-lived: the default-profile gateway (it multiplexes every profile, incl. EVY's).
# ACP viewers attach with:  docker exec -i <container> hermes -p <profile> acp
ENTRYPOINT {{entrypoint}}
CMD {{command}}
