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

# Required JSON value. Callers `|| fail` outside the substitution: bash 3.2
# does not exit on a failing assignment.
take() {
    jq -er "$1" "$CONFIG"
}

seconds() {
    [[ "$2" =~ ^[0-9]+$ ]] && [ "$2" -ge 1 ] ||
        fail "$1 must be a positive number of seconds, not '$2'"
}

load_config() {
    command -v jq >/dev/null || fail "jq is required"
    [ -f "$CONFIG" ] || fail "missing $CONFIG"
    TEST_USER=$(take '.test_user') || fail "linux-test.json needs test_user"
    LIVE_MODEL=$(take '.live_model') || fail "linux-test.json needs live_model"
    WINDOW_TITLE=$(take '.window_title') || fail "linux-test.json needs window_title"
    EVY_BIN=$(take '.evy_bin') || fail "linux-test.json needs evy_bin"
    SCREENSHOTS_DIR=$(take '.screenshots_dir') || fail "linux-test.json needs screenshots_dir"
    WINDOW_DATA_DIR=$(take '.window_data_dir') || fail "linux-test.json needs window_data_dir"
    RUSTUP_HOME=$(take '.rustup_home') || fail "linux-test.json needs rustup_home"
    TOOLCHAIN_CARGO_HOME=$(take '.toolchain_cargo_home') ||
        fail "linux-test.json needs toolchain_cargo_home"
    DOCKERD_WAIT=$(take '.wait.dockerd_seconds') || fail "linux-test.json needs wait.dockerd_seconds"
    WINDOW_WAIT=$(take '.wait.window_seconds') || fail "linux-test.json needs wait.window_seconds"
    SHUTDOWN_WAIT=$(take '.wait.shutdown_seconds') || fail "linux-test.json needs wait.shutdown_seconds"
    POLL=$(take '.wait.poll_seconds') || fail "linux-test.json needs wait.poll_seconds"
    SRC=$(take '.paths.src') || fail "linux-test.json needs paths.src"
    OUT=$(take '.paths.out') || fail "linux-test.json needs paths.out"
    CARGO_HOME=$(take '.paths.cargo_home') || fail "linux-test.json needs paths.cargo_home"
    TARGET=$(take '.paths.target') || fail "linux-test.json needs paths.target"
    OLLAMA_MODELS=$(take '.paths.ollama_models') || fail "linux-test.json needs paths.ollama_models"
    HOME_PREFIX=$(take '.home_prefix') || fail "linux-test.json needs home_prefix"
    seconds wait.dockerd_seconds "$DOCKERD_WAIT"
    seconds wait.window_seconds "$WINDOW_WAIT"
    seconds wait.shutdown_seconds "$SHUTDOWN_WAIT"
    seconds wait.poll_seconds "$POLL"
    # The script is on the mounted repository, so its parent is the mount.
    [ "$ROOT" = "$SRC" ] || fail "repository is at $ROOT but paths.src is $SRC"
    USER_HOME="${HOME_PREFIX}/${TEST_USER}"
    # The image's CARGO_HOME holds rustup's binaries. The volume is a second
    # CARGO_HOME the test user can write (registry and git checkouts).
    export RUSTUP_HOME CARGO_HOME CARGO_TARGET_DIR="$TARGET" OLLAMA_MODELS
    export PATH="${TOOLCHAIN_CARGO_HOME}/bin:${PATH}"
}

# runuser keeps the group list (the test user is in `docker`). Pass the
# toolchain environment explicitly: without -l, runuser still replaces HOME.
run_as_user() {
    # Cargo build overrides come from config/linux-test.json via the outer script.
    local profile=() name
    for name in $(compgen -e | grep -E '^CARGO_(PROFILE_|INCREMENTAL)' || true); do
        profile+=("${name}=${!name}")
    done
    runuser -u "$TEST_USER" -- env \
        ${profile[@]+"${profile[@]}"} \
        HOME="$USER_HOME" \
        USER="$TEST_USER" \
        LOGNAME="$TEST_USER" \
        PATH="$PATH" \
        RUSTUP_HOME="$RUSTUP_HOME" \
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
    run_as_user cargo test --workspace --locked
}

clippy_all() {
    run_as_user cargo clippy --workspace --all-targets --locked -- -D warnings
}

# README.md "Run tests", with the live model from config.
live_tests() {
    run_as_user env "EVY_MODEL=${LIVE_MODEL}" \
        cargo test --workspace --locked --no-fail-fast --test live_pi --test live_hermes --test live_engine --test live_tools -- --ignored --test-threads=1
}

live_screenshots() {
    run_as_user env EVY_LIVE=1 cargo test --workspace --locked --test screenshots
}

# Screenshots land in $CARGO_TARGET_DIR/screenshots (live scenes under live/).
# CARGO_TARGET_TMPDIR is <target>/tmp and the test joins its parent with
# "screenshots". A piped while-loop would be a subshell and could not report
# that nothing was copied.
copy_screenshots() {
    local src="${TARGET}/${SCREENSHOTS_DIR}" found=0 file rel
    if [ ! -d "$src" ]; then
        echo "screenshot directory $src does not exist" >&2
        return 1
    fi
    while IFS= read -r file; do
        [ -n "$file" ] || continue
        found=1
        rel=${file#"$src"/}
        mkdir -p "${OUT}/$(dirname "$rel")"
        cp "$file" "${OUT}/${rel}"
    done <<EOF
$(find "$src" -name '*.png' | sort)
EOF
    if [ "$found" != 1 ]; then
        echo "no PNGs under $src" >&2
        return 1
    fi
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

stop_pid() {
    local child=$1 waited=0
    [ -n "$child" ] || return 0
    if kill -0 "$child" 2>/dev/null; then
        kill -TERM "$child" 2>/dev/null || true
    fi
    while kill -0 "$child" 2>/dev/null; do
        if [ "$waited" -ge "$SHUTDOWN_WAIT" ]; then
            echo "process $child ignored SIGTERM for ${SHUTDOWN_WAIT}s" >&2
            return 1
        fi
        sleep "$POLL"
        waited=$((waited + POLL))
    done
    wait "$child" 2>/dev/null || true
}

# Runs under xvfb-run, as the test user, so DISPLAY is set and new files in
# the data directory are owned by that user. X11 is selected because DISPLAY
# is set and WAYLAND_DISPLAY is not.
window_capture() {
    local data=$1 bin=$2 seen=0 elapsed=0 strangers
    [ -n "$data" ] && [ -n "$bin" ] || fail "window capture needs a data directory and the evy binary"
    [ -x "$bin" ] || fail "evy binary is not executable: $bin"
    "$bin" --data-dir "$data" >"${OUT}/evy.log" 2>&1 &
    EVY_PID=$!
    while [ "$elapsed" -lt "$WINDOW_WAIT" ]; do
        if xwininfo -root -tree 2>/dev/null | grep -F -q -- "$WINDOW_TITLE"; then
            seen=1
            break
        fi
        if ! kill -0 "$EVY_PID" 2>/dev/null; then
            echo "evy exited before a window whose title contains ${WINDOW_TITLE} appeared; see ${OUT}/evy.log" >&2
            stop_pid "$EVY_PID" || true
            EVY_PID=
            return 1
        fi
        sleep "$POLL"
        elapsed=$((elapsed + POLL))
    done
    if [ "$seen" != 1 ]; then
        echo "no window title containing ${WINDOW_TITLE} after ${WINDOW_WAIT}s; see ${OUT}/evy.log" >&2
        stop_pid "$EVY_PID" || true
        EVY_PID=
        return 1
    fi
    import -window root "${OUT}/window.png"
    stop_pid "$EVY_PID"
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
    if [ "$failed" -ne 0 ]; then
        echo "FAIL"
        completed=1
        exit 1
    fi
    echo "PASS"
    completed=1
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
    run_step "git safe.directory" trust_checkout
    if [ "$tier" = live ]; then
        run_step "start dockerd" start_dockerd
        if [ "$dockerd_ready" = 1 ]; then
            run_step "live tests" live_tests
            run_step "live screenshots" live_screenshots
            run_step "copy screenshots" copy_screenshots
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
            # The EXIT trap of this process must not replace window_capture's status.
            trap 'status=$?; trap - EXIT; [ -z "${EVY_PID-}" ] || stop_pid "$EVY_PID" || true; exit "$status"' EXIT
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
