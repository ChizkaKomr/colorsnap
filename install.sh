#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo is not installed. Please install Rust (https://rustup.rs) first." >&2
    exit 1
fi

echo "Building and installing colorsnap..."
cargo install --path "$SCRIPT_DIR"

if [ -d "${XDG_CONFIG_HOME:-$HOME/.config}/matugen/templates" ]; then
    cp "$SCRIPT_DIR/matugen/colorsnap-colors.conf" \
       "${XDG_CONFIG_HOME:-$HOME/.config}/matugen/templates/colorsnap-colors.conf"
    echo "Copied Matugen template to ${XDG_CONFIG_HOME:-$HOME/.config}/matugen/templates/colorsnap-colors.conf"
fi

if ! command -v colorsnap >/dev/null 2>&1; then
    echo "Note: ensure \$HOME/.cargo/bin is in your PATH to run 'colorsnap' directly."
fi

echo "Done! Run 'colorsnap' to take a screenshot."
