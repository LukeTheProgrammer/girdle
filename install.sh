#!/usr/bin/env bash
# Builds Girdle in release mode and installs the `girdle` binary to ~/.local/bin.
#
# Usage: ./install.sh [extra cargo install options]
# Set PREFIX to install somewhere else; the binary goes to $PREFIX/bin.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
prefix="${PREFIX:-$HOME/.local}"

if ! command -v cargo >/dev/null 2>&1; then
    echo "install.sh: cargo not found; install Rust first (https://rustup.rs)" >&2
    exit 1
fi

cargo install --locked --path "$repo/tui" --root "$prefix" "$@"

# On macOS the keychain's "Always Allow" trusts one exact build unless the binary is signed
# with the same certificate each time. Sign with a local code-signing certificate when there
# is one, so the keychain keeps trusting Girdle after a rebuild. Without it the linker's
# throwaway signature stays, and the keychain asks again after every install.
identity="${GIRDLE_SIGNING_IDENTITY:-Girdle Local Signing}"
if [[ "$(uname)" == Darwin ]]; then
    if security find-identity -p codesigning 2>/dev/null | grep -qF "\"$identity\""; then
        codesign --force --sign "$identity" --identifier girdle "$prefix/bin/girdle"
        echo "Signed with \"$identity\""
    else
        echo "install.sh: no \"$identity\" certificate; the keychain will ask again after this install" >&2
    fi
fi

echo "Installed $prefix/bin/girdle"
