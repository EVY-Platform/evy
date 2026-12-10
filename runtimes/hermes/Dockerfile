# EVY spike: slim Hermes v1.0.0 image for ACP-only use (no s6, no Chromium/Node/TUI/webapp).
# Hermes is installed from the pinned source tag with uv (uv.lock is uv-0.13-format) and only the `acp` extra.
# SQLite is rebuilt like the official image does: Debian trixie's 3.46.1 has the WAL-reset bug and
# Hermes falls back to journal_mode=DELETE on every DB when it sees it.

FROM debian:trixie-slim AS sqlite_build
ARG SQLITE_AUTOCONF_VERSION=3530400
ARG SQLITE_SHA256=0e9483900e92cd5de8fd48d16bf9200145a61f7fd5be542a5ac81d8a9516eb9c
RUN apt-get update && apt-get install -y --no-install-recommends build-essential ca-certificates curl \
 && curl -fsSL -o /tmp/sqlite.tar.gz "https://sqlite.org/2026/sqlite-autoconf-${SQLITE_AUTOCONF_VERSION}.tar.gz" \
 && echo "${SQLITE_SHA256}  /tmp/sqlite.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/sqlite.tar.gz -C /tmp && cd /tmp/sqlite-autoconf-${SQLITE_AUTOCONF_VERSION} \
 && CFLAGS="-O2 -DSQLITE_ENABLE_FTS3 -DSQLITE_ENABLE_FTS3_PARENTHESIS -DSQLITE_ENABLE_FTS4 -DSQLITE_ENABLE_FTS5 \
      -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_COLUMN_METADATA -DSQLITE_ENABLE_UNLOCK_NOTIFY -DSQLITE_ENABLE_DBSTAT_VTAB \
      -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_SECURE_DELETE -DSQLITE_THREADSAFE=1 -DSQLITE_MAX_VARIABLE_NUMBER=250000" \
    ./configure --prefix=/opt/sqlite-fixed --disable-static && make -j"$(nproc)" && make install

FROM python:3.14-slim-trixie
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates tini && rm -rf /var/lib/apt/lists/*
COPY --from=sqlite_build /opt/sqlite-fixed/lib/libsqlite3.so.3.53.4 /usr/local/lib/
# Replace Debian's libsqlite3.so.0 in place (python's _sqlite3 resolves the distro path first).
RUN for f in $(find /usr/lib -name 'libsqlite3.so.0*'); do ln -sf /usr/local/lib/libsqlite3.so.3.53.4 "$f"; done && ldconfig \
 && python3 -c "import sqlite3,sys; v=sqlite3.sqlite_version_info; sys.exit('old sqlite '+sqlite3.sqlite_version) if v<(3,51,3) else print('sqlite', sqlite3.sqlite_version)"
COPY --from=ghcr.io/astral-sh/uv:0.13.5 /uv /usr/local/bin/uv

ARG HERMES_REF=v1.0.0
ARG HERMES_COMMIT=2e0157dd930767521e3f9ed1a7f61a7b59a0576d
RUN git clone --depth 1 --branch ${HERMES_REF} https://github.com/NousResearch/hermes-agent /opt/hermes \
 && test "$(git -C /opt/hermes rev-parse HEAD)" = "${HERMES_COMMIT}" \
 && rm -rf /opt/hermes/.git /opt/hermes/website /opt/hermes/apps /opt/hermes/tests
WORKDIR /opt/hermes
RUN uv sync --frozen --no-dev --extra acp --python /usr/local/bin/python3 && rm -rf /root/.cache/uv
# Version identity for `hermes --version` / ACP agentInfo (the official image writes the same stamp).
RUN printf '{"schemaVersion": 2, "commit": "%s", "branch": "main", "dirty": false, "source": "ci", "distribution": "docker", "updateMechanism": "external", "baseVersion": "1.0.0", "displayVersion": "1.0.0", "distance": 0, "tag": null}\n' "${HERMES_COMMIT}" > /opt/hermes/install-stamp.json

ENV PATH=/opt/hermes/.venv/bin:$PATH HERMES_HOME=/data PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
RUN useradd -u 10000 -m -d /data hermes
USER hermes
WORKDIR /data
# Long-lived: the default-profile gateway (it multiplexes every profile, incl. `evy`).
# ACP viewers attach with:  docker exec -i <container> hermes -p evy acp
ENTRYPOINT ["/usr/bin/tini", "--", "hermes"]
CMD ["gateway", "run"]
