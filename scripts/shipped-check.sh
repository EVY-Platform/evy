#!/usr/bin/env bash
# The desktop app as shipped: it compiles without evy-host's `test-support` feature (the fake
# runtime, the engine's test hooks), and nothing it depends on turns that feature on.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

fail() {
    echo "shipped-check: $*" >&2
    exit 1
}

cargo check -p evy-desktop --locked

# The features of evy-host in the app's own tree, on every platform, without dev-dependencies.
features=$(cargo tree -p evy-desktop -e normal,build,features -i evy-host --target all --locked)
case "$features" in
    *'evy-host feature "test-support"'*)
        echo "$features" >&2
        fail "the desktop app turns on evy-host's test-support feature"
        ;;
    # Proves the tree still names features the way the pattern above reads them.
    *'evy-host feature "default"'*) ;;
    *)
        echo "$features" >&2
        fail "cargo tree does not list evy-host's features"
        ;;
esac
