#!/usr/bin/env bash
# Container entrypoint for scripts/linux-test.sh. Starts as root, chowns the
# named volumes (Docker creates them root-owned), starts dockerd only for
# --live, and runs every test as the config's test user.
#
# gpui-pre-wgpu 0.3.16 accepts a CPU adapter on the first device
# (WgpuContext::new passes reject_software = false; only device recovery
# skips software). Nothing in gpui-pre-linux or gpui-pre-wgpu reads an
# environment variable that opts lavapipe in, so none is set. Mesa's
# lavapipe ICD is the only Vulkan driver installed here.

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CONFIG=$ROOT/config/linux-test.json

fail() {
    echo "linux-test: $*" >&2
    exit 1
}

# Assign a required JSON value. The error names the path. Do not fold this into
# `local`: bash 3.2 does not exit on a failing assignment.
need() {
    local var=$1 path=$2 value
    value=$(jq -er "$path" "$CONFIG") || fail "linux-test.json needs ${path#.}"
    printf -v "$var" '%s' "$value"
}

# A relative path with no `.`, `..` or empty parts, so it stays below the directory it is joined to.
relative_path() {
    case "/$2/" in
        *//* | */./* | */../*) fail "$1 must be a relative path without . or .. parts, not '$2'" ;;
    esac
}

seconds() {
    [[ "$2" =~ ^[0-9]+$ ]] && [ "$2" -ge 1 ] ||
        fail "$1 must be a positive number of seconds, not '$2'"
}

load_config() {
    command -v jq >/dev/null || fail "jq is required"
    [ -f "$CONFIG" ] || fail "missing $CONFIG"
    need TEST_USER .test_user
    need LIVE_MODEL .live_model
    need WINDOW_TITLE .window_title
    need EVY_BIN .evy_bin
    need SCREENSHOTS_DIR .screenshots_dir
    need LIVE_SCREENSHOTS_DIR .live_screenshots_dir
    need WINDOW_DATA_DIR .window_data_dir
    need DOCKERD_WAIT .wait.dockerd_seconds
    need WINDOW_WAIT .wait.window_seconds
    need SHUTDOWN_WAIT .wait.shutdown_seconds
    need POLL .wait.poll_seconds
    need SRC .paths.src
    need OUT .paths.out
    need CARGO_HOME .paths.cargo_home
    need TARGET .paths.target
    need OLLAMA_MODELS .paths.ollama_models
    relative_path screenshots_dir "$SCREENSHOTS_DIR"
    relative_path live_screenshots_dir "$LIVE_SCREENSHOTS_DIR"
    seconds wait.dockerd_seconds "$DOCKERD_WAIT"
    seconds wait.window_seconds "$WINDOW_WAIT"
    seconds wait.shutdown_seconds "$SHUTDOWN_WAIT"
    seconds wait.poll_seconds "$POLL"
    # The script is on the mounted repository, so its parent is the mount.
    [ "$ROOT" = "$SRC" ] || fail "repository is at $ROOT but paths.src is $SRC"
    # The image ENV holds the toolchain (RUSTUP_HOME, PATH, its own CARGO_HOME).
    # This CARGO_HOME is the writable volume.
    export CARGO_HOME CARGO_TARGET_DIR="$TARGET" OLLAMA_MODELS
}

# Without -l, runuser keeps the environment and sets HOME, SHELL, USER and
# LOGNAME from passwd (util-linux). ALWAYS_SET_PATH can still replace PATH, and
# the image's CARGO_HOME is the toolchain rather than the volume, so those are
# set again after PAM. Cargo profile vars arrive through `docker -e` and stay.
run_as_user() {
    runuser -u "$TEST_USER" -- env \
        PATH="$PATH" \
        CARGO_HOME="$CARGO_HOME" \
        CARGO_TARGET_DIR="$TARGET" \
        OLLAMA_MODELS="$OLLAMA_MODELS" \
        "$@"
}

# Docker creates named volumes as root. The test user has to own the ones it
# writes. /var/lib/docker stays root: dockerd runs as root.
chown_mounts() {
    chown -R "$TEST_USER" "$CARGO_HOME" "$TARGET" "$OLLAMA_MODELS" "$OUT"
}

# Bind-mount results back to the developer. uid 4242 cannot be deleted from
# the host otherwise.
give_back() {
    if [ -n "${EVY_HOST_UID-}" ] && [ -n "${EVY_HOST_GID-}" ]; then
        chown -R "${EVY_HOST_UID}:${EVY_HOST_GID}" "$OUT" ||
            echo "linux-test: could not give $OUT back to uid ${EVY_HOST_UID}" >&2
    fi
}

# The checkout is owned by the developer. Git 2.35+ refuses to touch it until
# this directory is marked safe, and Cargo will call git. `-C /` keeps git from reading the
# checkout itself: a worktree's `.git` file points at a host path that does not exist here.
trust_checkout() {
    run_as_user git -C / config --global --replace-all safe.directory "$ROOT"
}

run_step() {
    local name=$1
    shift
    echo "=== ${name} ==="
    if "$@"; then
        summary="${summary}PASS  ${name}"$'\n'
        return 0
    fi
    echo "=== ${name} FAILED ===" >&2
    summary="${summary}FAIL  ${name}"$'\n'
    failed=1
    return 0
}

skip_step() {
    local name=$1 reason=$2
    echo "=== ${name} ==="
    echo "skipped: ${reason}" >&2
    summary="${summary}FAIL  ${name} (${reason})"$'\n'
    failed=1
}

workspace_tests() {
    run_as_user cargo test --workspace --locked --no-fail-fast
}

clippy_all() {
    run_as_user cargo clippy --workspace --all-targets --locked -- -D warnings
}

# The README's macOS command is `cargo test -p evy-host` with no `--locked`. The same
# ignored binaries run here under `--workspace --locked`, like every other cargo command
# in this harness, and `--no-fail-fast` so one failure does not hide the rest.
live_tests() {
    run_as_user cargo test --workspace --locked --no-fail-fast --test live_pi --test live_hermes --test live_engine --test live_tools -- --ignored --test-threads=1
}

live_screenshots() {
    run_as_user env EVY_LIVE=1 cargo test --workspace --locked --test screenshots
}

# Screenshots land in $CARGO_TARGET_DIR/screenshots (live scenes under live/).
# CARGO_TARGET_TMPDIR is <target>/tmp and the test joins its parent with "screenshots".
# The target volume outlives the run, so run_root clears this before either tier.
clear_screenshots() {
    rm -rf "${TARGET}/${SCREENSHOTS_DIR}"
}

has_png() {
    [ -d "$1" ] && find "$1" -name '*.png' -print -quit | grep -q .
}

# An argument names a subdirectory that must also hold a PNG (the live scenes).
copy_screenshots() {
    local src="${TARGET}/${SCREENSHOTS_DIR}" required=${1-}
    if ! has_png "$src"; then
        echo "no PNGs under $src" >&2
        return 1
    fi
    if [ -n "$required" ] && ! has_png "$src/$required"; then
        echo "no PNGs under $src/$required" >&2
        return 1
    fi
    (cd "$src" && find . -name '*.png' -exec cp --parents -t "$OUT" {} +)
}

# Group `docker` is the one the engine package creates; the image adds the
# test user to it. The socket still comes up as root:root until we chgrp it.
start_dockerd() {
    if ! command -v dockerd >/dev/null; then
        echo "dockerd is not installed" >&2
        return 1
    fi
    dockerd >"${OUT}/dockerd.log" 2>&1 &
    docker_pid=$!
    local elapsed=0
    while [ "$elapsed" -lt "$DOCKERD_WAIT" ]; do
        if docker info >/dev/null 2>&1; then
            if [ -S /var/run/docker.sock ]; then
                chgrp docker /var/run/docker.sock
                chmod 660 /var/run/docker.sock
            fi
            run_as_user docker info >/dev/null || return 1
            dockerd_ready=1
            return 0
        fi
        if ! kill -0 "$docker_pid" 2>/dev/null; then
            echo "dockerd exited before it was ready; see ${OUT}/dockerd.log" >&2
            return 1
        fi
        sleep "$POLL"
        elapsed=$((elapsed + POLL))
    done
    echo "dockerd was not ready after ${DOCKERD_WAIT}s; see ${OUT}/dockerd.log" >&2
    return 1
}

# Fails if the child had already exited, ignores SIGTERM, or exits non-zero after it.
stop_pid() {
    local child=$1 waited=0 status=0
    [ -n "$child" ] || return 0
    if ! kill -TERM "$child" 2>/dev/null; then
        wait "$child" 2>/dev/null || status=$?
        echo "process $child exited on its own with status $status before SIGTERM" >&2
        return 1
    fi
    while kill -0 "$child" 2>/dev/null; do
        if [ "$waited" -ge "$SHUTDOWN_WAIT" ]; then
            echo "process $child ignored SIGTERM for ${SHUTDOWN_WAIT}s" >&2
            return 1
        fi
        sleep "$POLL"
        waited=$((waited + POLL))
    done
    wait "$child" 2>/dev/null || status=$?
    if [ "$status" -ne 0 ]; then
        echo "process $child exited with status $status after SIGTERM" >&2
        return 1
    fi
}

# The id of the first window whose line in the tree holds the title, or nothing.
# The title holds an em dash; in the C locale xwininfo prints a conversion error instead.
find_window() {
    local tree line id rest
    tree=$(LC_ALL=C.UTF-8 xwininfo -root -tree 2>/dev/null) || return 0
    line=$(printf '%s\n' "$tree" | grep -F -- "$WINDOW_TITLE") || return 0
    read -r id rest <<<"$line"
    case "$id" in
        0x*) printf '%s\n' "$id" ;;
    esac
}

# Runs under xvfb-run, as the test user, so DISPLAY is set and new files in
# the data directory are owned by that user. X11 is selected because DISPLAY
# is set and WAYLAND_DISPLAY is not.
window_capture() {
    local data=$1 bin=$2 window= elapsed=0 strangers
    [ -n "$data" ] && [ -n "$bin" ] || fail "window capture needs a data directory and the evy binary"
    [ -x "$bin" ] || fail "evy binary is not executable: $bin"
    "$bin" --data-dir "$data" >"${OUT}/evy.log" 2>&1 &
    EVY_PID=$!
    while [ "$elapsed" -lt "$WINDOW_WAIT" ]; do
        window=$(find_window)
        if [ -n "$window" ]; then
            break
        fi
        if ! kill -0 "$EVY_PID" 2>/dev/null; then
            echo "evy exited before a window whose title contains ${WINDOW_TITLE} appeared; see ${OUT}/evy.log" >&2
            return 1
        fi
        sleep "$POLL"
        elapsed=$((elapsed + POLL))
    done
    if [ -z "$window" ]; then
        echo "no window title containing ${WINDOW_TITLE} after ${WINDOW_WAIT}s; see ${OUT}/evy.log" >&2
        return 1
    fi
    import -window "$window" "${OUT}/window.png"
    stop_pid "$EVY_PID" || {
        echo "see ${OUT}/evy.log" >&2
        return 1
    }
    EVY_PID=
    strangers=$(find "$data" ! -user "$TEST_USER" -print)
    if [ -n "$strangers" ]; then
        echo "files in $data are not owned by ${TEST_USER}:" >&2
        printf '%s\n' "$strangers" >&2
        return 1
    fi
}

window_smoke() {
    local data="${TARGET}/${WINDOW_DATA_DIR}" bin="${TARGET}/${EVY_BIN}"
    rm -rf "$data"
    mkdir -p "$data"
    cargo build --workspace --locked --bins || return 1
    # `--` keeps `--window-capture` from being read as an xvfb-run option.
    xvfb-run -a -- "$0" --window-capture "$data" "$bin"
}

finish() {
    give_back
    printf '%s' "$summary"
    completed=1
    if [ "$failed" -ne 0 ]; then
        echo "FAIL"
        exit 1
    fi
    echo "PASS"
    exit 0
}

# Preserve the real exit status: an EXIT trap would otherwise replace it.
on_exit() {
    local status=$?
    trap - EXIT
    if [ -n "${docker_pid-}" ]; then
        kill -TERM "$docker_pid" 2>/dev/null || true
        wait "$docker_pid" 2>/dev/null || true
        docker_pid=
    fi
    if [ "$completed" != 1 ]; then
        if [ -n "${OUT-}" ]; then
            give_back
        fi
        echo "FAIL"
    fi
    exit "$status"
}

run_root() {
    local tier=$1
    [ "$(id -u)" -eq 0 ] || fail "linux-test-inside.sh must start as root"
    command -v runuser >/dev/null || fail "runuser is required"
    completed=0
    failed=0
    summary=
    docker_pid=
    dockerd_ready=0
    trap on_exit EXIT
    cd "$ROOT" || fail "cannot enter $ROOT"
    chown_mounts
    clear_screenshots
    run_step "git safe.directory" trust_checkout
    if [ "$tier" = live ]; then
        # Every live step starts real hosts; without this they pull the packaged Linux model,
        # which neither fits the disk nor answers within the tests' timeouts on a CPU.
        export EVY_MODEL=$LIVE_MODEL
        run_step "start dockerd" start_dockerd
        if [ "$dockerd_ready" = 1 ]; then
            run_step "live tests" live_tests
            run_step "live screenshots" live_screenshots
            run_step "copy screenshots" copy_screenshots "$LIVE_SCREENSHOTS_DIR"
        else
            skip_step "live tests" "dockerd is not ready"
            skip_step "live screenshots" "dockerd is not ready"
            skip_step "copy screenshots" "dockerd is not ready"
        fi
        run_step "window smoke" run_as_user "$0" --window-smoke
    else
        run_step "cargo test" workspace_tests
        run_step "cargo clippy" clippy_all
        run_step "copy screenshots" copy_screenshots
    fi
    finish
}

main() {
    set -euo pipefail
    load_config
    case "${1-}" in
        --window-capture)
            # The EXIT trap stops EVY_PID if it still runs. It must not replace window_capture's status.
            trap 'status=$?; trap - EXIT; if [ -n "${EVY_PID-}" ] && kill -0 "$EVY_PID" 2>/dev/null; then stop_pid "$EVY_PID" || true; fi; exit "$status"' EXIT
            window_capture "${2-}" "${3-}"
            ;;
        --window-smoke)
            [ "$(id -u)" -ne 0 ] || fail "the window smoke test must run as ${TEST_USER}"
            cd "$ROOT" || fail "cannot enter $ROOT"
            window_smoke
            ;;
        --live) run_root live ;;
        "") run_root default ;;
        *) fail "unknown argument '${1-}'" ;;
    esac
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
