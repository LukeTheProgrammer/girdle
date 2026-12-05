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

echo "Installed $prefix/bin/girdle"
