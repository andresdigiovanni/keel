#!/usr/bin/env bash
# Write a version to crates/keel/Cargo.toml and to keel's entry in Cargo.lock.
#
# Usage: scripts/set-version.sh <version>
#
# `make release` runs it through version_command in .standard/config. The
# release workflow runs it too, because a prerelease only creates a tag.
set -euo pipefail

if [ $# -ne 1 ]; then
  echo "usage: $0 <version>" >&2
  exit 2
fi

V="$1"
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT

# Only the first `version` after the matching line, so that the versions of
# the dependencies stay untouched.
set_after() { # <line> <file>
  awk -v line="$1" -v version="$V" '
    $0 == line { inside = 1 }
    inside && /^version = "/ { print "version = \"" version "\""; inside = 0; done = 1; next }
    { print }
    END { exit !done }
  ' "$2" > "$TMP" || { echo "error: no version to replace in $2" >&2; exit 1; }
  cat "$TMP" > "$2"
}

set_after '[package]' crates/keel/Cargo.toml
set_after 'name = "keel"' Cargo.lock
