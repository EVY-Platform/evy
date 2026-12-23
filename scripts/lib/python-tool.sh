# shellcheck shell=bash
# Sourced by the scripts that run a Python tool at the version scripts/versions.env pins.

# python_tool <package> <version> <command> [arguments]
# CI's runners have pipx; scripts/check.sh requires uv.
python_tool() {
    local package=$1 version=$2
    shift 2
    if command -v uv >/dev/null; then
        uv tool run --from "$package==$version" "$@"
    elif command -v pipx >/dev/null; then
        pipx run --spec "$package==$version" "$@"
    else
        echo "$package needs uv or pipx on PATH" >&2
        return 1
    fi
}
