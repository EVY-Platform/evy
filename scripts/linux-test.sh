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
    command -v git >/dev/null || fail "git is required"
    docker info >/dev/null 2>&1 || fail "docker is not running"
}

# Assign a required value. The error names the path. Do not fold this into `local`:
# bash 3.2 does not exit on a failing assignment. Empty strings fail `jq -e`.
need() {
    local var=$1 path=$2 value
    value=$(jq -er "$path" "$CONFIG") || fail "linux-test.json needs ${path#.}"
    printf -v "$var" '%s' "$value"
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
    need image ".distros[\"$distro\"].image"
    need dockerfile ".distros[\"$distro\"].dockerfile"
    # Absent platform means DOCKER_DEFAULT_PLATFORM, else the native architecture (Ubuntu). Arch
    # sets linux/amd64. Passing it explicitly puts it in the image inputs hash.
    platform=$(jq -r --arg distro "$distro" '.distros[$distro].platform // empty' "$CONFIG")
    if [ -z "$platform" ] && [ -n "${DOCKER_DEFAULT_PLATFORM-}" ]; then
        platform=$DOCKER_DEFAULT_PLATFORM
    fi
    plain_name dockerfile "$dockerfile"
    need image_repository .image_repository
    need context .context
    need inside_script .inside_script
    need host_out .host_out
    need volume_prefix .volume_prefix
    need ollama_install_url .ollama_install_url
    need ollama_version .ollama_version
    need test_user .test_user
    need test_uid .test_uid
    need src_path .paths.src
    need out_path .paths.out
    need cargo_home .paths.cargo_home
    need target_path .paths.target
    need docker_data .paths.docker_data
    need ollama_models .paths.ollama_models
    plain_name volume_prefix "$volume_prefix"
    platform_args=()
    if [ -n "$platform" ]; then
        platform_args=(--platform "$platform")
    fi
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
    docker "$kind" inspect "$name" >/dev/null 2>&1 || return 0
    docker "$kind" rm "$name"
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
    args=(
        docker build
        ${platform_args[@]+"${platform_args[@]}"}
        -f "$ROOT/$context/$dockerfile"
        -t "$tag"
    )
    args+=(
        --build-arg "BASE_IMAGE=${image}"
        --build-arg "RUST_CHANNEL=${channel}"
        --build-arg "OLLAMA_INSTALL_URL=${ollama_install_url}"
        --build-arg "OLLAMA_VERSION=${ollama_version}"
        --build-arg "TEST_USER=${test_user}"
        --build-arg "TEST_UID=${test_uid}"
    )
    # Docker Desktop evicts the build cache when its disk fills, and a rebuild needs several
    # GB. Reuse the image when its Dockerfile and build arguments are unchanged.
    local inputs current
    inputs=$({ cat "$ROOT/$context/$dockerfile"; printf '%s\n' "${args[@]}"; } | git hash-object --stdin)
    current=$(docker image inspect --format '{{ index .Config.Labels "evy.inputs" }}' "$tag" 2>/dev/null || true)
    if [ "$current" = "$inputs" ]; then
        echo "=== reuse $tag ==="
        return 0
    fi
    # A builder that does not load its result would leave the old image under the tag.
    args+=(--load --label "evy.inputs=${inputs}" "$ROOT/$context")
    echo "=== build $tag ==="
    "${args[@]}"
    current=$(docker image inspect --format '{{ index .Config.Labels "evy.inputs" }}' "$tag" 2>/dev/null || true)
    [ "$current" = "$inputs" ] ||
        fail "the build did not load $tag into the local image store (it does not carry evy.inputs=${inputs})"
}

# A previous run's files may be owned by the test uid. Refuse to delete them
# as the developer; the inside script chowns /out back when it finishes.
# The parent is resolved through symlinks so rm -rf never reaches outside the repository.
prepare_out() {
    local parent root
    mkdir -p "$ROOT/$host_out"
    parent=$(cd -P "$ROOT/$host_out" && pwd -P)
    root=$(cd -P "$ROOT" && pwd -P)
    case "$parent/" in
        "$root"/?*) ;;
        *) fail "host_out must resolve inside the repository, not to '$parent'" ;;
    esac
    out_dir=$parent/$distro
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
    args=(docker run --rm --init ${platform_args[@]+"${platform_args[@]}"} -w "$src_path")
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
