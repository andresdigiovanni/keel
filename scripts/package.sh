#!/usr/bin/env bash
# Package a release build of keel for one target into
# dist/keel-v<version>-<target>.tar.gz: the `keel` binary, LICENSE and the Agent
# Skills (skills/), which install.sh offers to install.
#
# Usage: scripts/package.sh <target> [version]
#
# Expects target/<target>/release/keel to exist (cargo build --release
# --locked --target <target>). The version defaults to the one in
# crates/keel/Cargo.toml.
set -euo pipefail

if [ $# -lt 1 ]; then
  echo "usage: $0 <target> [version]" >&2
  exit 2
fi

T="$1"
V="${2:-$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/keel/Cargo.toml | head -n1)}"
BIN="target/$T/release/keel"
[ -x "$BIN" ] || { echo "error: $BIN not found; build it first" >&2; exit 1; }

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp "$BIN" "$STAGE/keel"
cp -R skills "$STAGE/skills"
cp LICENSE "$STAGE/LICENSE"

mkdir -p dist
# COPYFILE_DISABLE: no macOS AppleDouble (._*) entries in the archive.
COPYFILE_DISABLE=1 tar -czf "dist/keel-v${V}-${T}.tar.gz" -C "$STAGE" keel skills LICENSE
echo "dist/keel-v${V}-${T}.tar.gz"
