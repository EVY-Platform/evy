#!/usr/bin/env bash
# Build and test EVY in an Ubuntu or Arch container.
#
#   scripts/linux-test.sh <ubuntu|arch> [--live] [--clean]
#
# The default tier needs no extra privileges. --live starts dockerd in the same
# container (privileged) and runs the README live tests plus a window capture.
# --clean removes that distro's volumes and image, not the shared Ollama models
# volume, and exits. It cannot be combined with --live.
#
# Images, timeouts, the test user and paths come from config/linux-test.json.
# The Rust channel comes from rust-toolchain.toml. Requires docker and jq.

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CONFIG=$ROOT/config/linux-test.json
TOOLCHAIN=$ROOT/rust-toolchain.toml

fail() {
    echo "linux-test: $*" >&2
    exit 1
}

require_tools() {
    command -v docker >/dev/null || fail "docker is required"
    command -v jq >/dev/null || fail "jq is required"
    docker info >/dev/null 2>&1 || fail "docker is not running"
}

# A required JSON value. Empty strings fail `jq -e`, so platform is read separately.
config() {
    jq -er "$1" "$CONFIG"
}

# Distro platform may be "" (native). A missing key still fails: `jq -r` would print null.
distro_platform() {
    jq -e --arg distro "$1" '.distros[$distro] | has("platform")' "$CONFIG" >/dev/null &&
        jq -r --arg distro "$1" '.distros[$distro].platform' "$CONFIG"
}

plain_name() {
    [[ "$2" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || fail "$1 must be a plain name, not '$2'"
}

# `channel = "..."` in rust-toolchain.toml. No TOML parser: jq is the only extra tool.
toolchain_channel() {
    local channel
    channel=$(sed -n 's/^channel = "\([^"]*\)"$/\1/p' "$TOOLCHAIN")
    [ -n "$channel" ] || fail "rust-toolchain.toml does not set channel"
    printf '%s\n' "$channel"
}

parse_args() {
    distro=
    live=0
    clean=0
    local arg
    for arg in "$@"; do
        case "$arg" in
            --live) live=1 ;;
            --clean) clean=1 ;;
            --*) fail "unknown option '$arg'" ;;
            *)
                [ -z "$distro" ] || fail "only one distro can be given, not also '$arg'"
                distro=$arg
                ;;
        esac
    done
    [ -n "$distro" ] || fail "usage: scripts/linux-test.sh <ubuntu|arch> [--live] [--clean]"
    plain_name distro "$distro"
    if [ "$live" = 1 ] && [ "$clean" = 1 ]; then
        fail "--clean removes volumes and exits; it cannot be combined with --live"
    fi
}

load_distro() {
    [ -f "$CONFIG" ] || fail "missing $CONFIG"
    jq -e --arg distro "$distro" '.distros | has($distro)' "$CONFIG" >/dev/null ||
        fail "unknown distro '$distro' (expected a key of .distros)"
    image=$(config ".distros[\"$distro\"].image") || fail "distro $distro has no image"
    dockerfile=$(config ".distros[\"$distro\"].dockerfile") || fail "distro $distro has no dockerfile"
    platform=$(distro_platform "$distro") || fail "distro $distro has no platform"
    plain_name dockerfile "$dockerfile"
    image_repository=$(config '.image_repository') || fail "linux-test.json needs image_repository"
    context=$(config '.context') || fail "linux-test.json needs context"
    inside_script=$(config '.inside_script') || fail "linux-test.json needs inside_script"
    host_out=$(config '.host_out') || fail "linux-test.json needs host_out"
    volume_prefix=$(config '.volume_prefix') || fail "linux-test.json needs volume_prefix"
    ollama_install_url=$(config '.ollama_install_url') || fail "linux-test.json needs ollama_install_url"
    ollama_version=$(config '.ollama_version') || fail "linux-test.json needs ollama_version"
    test_user=$(config '.test_user') || fail "linux-test.json needs test_user"
    test_uid=$(config '.test_uid') || fail "linux-test.json needs test_uid"
    src_path=$(config '.paths.src') || fail "linux-test.json needs paths.src"
    out_path=$(config '.paths.out') || fail "linux-test.json needs paths.out"
    cargo_home=$(config '.paths.cargo_home') || fail "linux-test.json needs paths.cargo_home"
    target_path=$(config '.paths.target') || fail "linux-test.json needs paths.target"
    docker_data=$(config '.paths.docker_data') || fail "linux-test.json needs paths.docker_data"
    ollama_models=$(config '.paths.ollama_models') || fail "linux-test.json needs paths.ollama_models"
    plain_name volume_prefix "$volume_prefix"
    case "$context" in
        *..*) fail "context must stay inside the repository, not '$context'" ;;
    esac
    [ -f "$ROOT/$context/$dockerfile" ] || fail "missing $context/$dockerfile"
    [ -f "$ROOT/$inside_script" ] || fail "missing $inside_script"
    # Per-distro volumes, plus one models volume shared by every distro.
    cargo_volume="${volume_prefix}-${distro}-cargo"
    target_volume="${volume_prefix}-${distro}-target"
    docker_volume="${volume_prefix}-${distro}-docker"
    models_volume="${volume_prefix}-models"
    tag="${image_repository}:${distro}"
}

# Named volumes are created root-owned. --clean drops this distro's copies and
# the image. The models volume is shared, so a cleaned distro does not force
# the next one to download qwen3.5:2b again.
remove_if_present() {
    local kind=$1 name=$2
    if [ "$kind" = volume ]; then
        docker volume inspect "$name" >/dev/null 2>&1 || return 0
        docker volume rm "$name"
        return 0
    fi
    docker image inspect "$name" >/dev/null 2>&1 || return 0
    docker image rm "$name"
}

clean_distro() {
    echo "=== clean $distro ==="
    remove_if_present volume "$cargo_volume"
    remove_if_present volume "$target_volume"
    remove_if_present volume "$docker_volume"
    remove_if_present image "$tag"
    echo "removed $distro volumes and image (kept $models_volume)"
}

build_image() {
    local channel args
    channel=$(toolchain_channel)
    args=(docker build -f "$ROOT/$context/$dockerfile" -t "$tag")
    if [ -n "$platform" ]; then
        args+=(--platform "$platform")
    fi
    args+=(
        --build-arg "BASE_IMAGE=${image}"
        --build-arg "RUST_CHANNEL=${channel}"
        --build-arg "OLLAMA_INSTALL_URL=${ollama_install_url}"
        --build-arg "OLLAMA_VERSION=${ollama_version}"
        --build-arg "TEST_USER=${test_user}"
        --build-arg "TEST_UID=${test_uid}"
        "$ROOT/$context"
    )
    echo "=== build $tag ==="
    "${args[@]}"
}

# A previous run's files may be owned by the test uid. Refuse to delete them
# as the developer; the inside script chowns /out back when it finishes.
prepare_out() {
    out_dir=$ROOT/$host_out/$distro
    if [ -e "$out_dir" ] && ! rm -rf "$out_dir"; then
        fail "cannot remove $out_dir (a previous run may have left files owned by uid $test_uid)"
    fi
    mkdir -p "$out_dir"
}

run_container() {
    local args host_uid host_gid
    host_uid=$(id -u)
    host_gid=$(id -g)
    # --init reaps dockerd's and Xvfb's children; without it this script would be PID 1.
    args=(docker run --rm --init -w "$src_path")
    if [ -n "$platform" ]; then
        args+=(--platform "$platform")
    fi
    if [ "$live" = 1 ]; then
        args+=(--privileged -v "${docker_volume}:${docker_data}")
    fi
    # Full debug info and incremental caches would not fit a Docker Desktop disk; line tables keep
    # backtraces readable.
    local pair
    while IFS= read -r pair; do
        args+=(-e "$pair")
    done < <(jq -r '.cargo_environment | to_entries[] | "\(.key)=\(.value)"' "$CONFIG")
    args+=(
        -e "EVY_HOST_UID=${host_uid}"
        -e "EVY_HOST_GID=${host_gid}"
        -v "${ROOT}:${src_path}:ro"
        -v "${out_dir}:${out_path}"
        -v "${cargo_volume}:${cargo_home}"
        -v "${target_volume}:${target_path}"
        -v "${models_volume}:${ollama_models}"
        "$tag"
        "${src_path}/${inside_script}"
    )
    if [ "$live" = 1 ]; then
        args+=(--live)
    fi
    echo "=== run $tag ==="
    "${args[@]}"
}

main() {
    set -euo pipefail
    require_tools
    parse_args "$@"
    load_distro
    if [ "$clean" = 1 ]; then
        clean_distro
        exit 0
    fi
    build_image
    prepare_out
    run_container
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
