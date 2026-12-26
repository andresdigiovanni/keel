#!/usr/bin/env bash
# install.sh — install the `keel` binary from GitHub Releases.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/andresdigiovanni/keel/main/install.sh | bash
#   curl -fsSL .../install.sh | bash -s -- --version v0.2.0
#   ./install.sh [--version vX.Y.Z] [--bin-dir DIR] [--skills AGENT]... [--no-skills]
#
# Installs to ~/.local/bin/keel (no sudo) after verifying the download
# against the published SHA256SUMS. Re-running upgrades in place and
# refreshes the keel Agent Skills wherever they were installed before.
set -euo pipefail

REPO="andresdigiovanni/keel"
BIN_DIR="$HOME/.local/bin"
VERSION=""
SKILLS=()        # agents to install the Skills for, without asking
NO_SKILLS=""
PI_MIN="1.7.0"

usage() {
  cat <<EOF
Usage: install.sh [--version vX.Y.Z] [--bin-dir DIR] [--skills AGENT]... [--no-skills]

Installs the keel binary from GitHub Releases ($REPO) into ~/.local/bin.

Options:
  --version vX.Y.Z   Install a specific release instead of the latest one.
  --bin-dir DIR      Install the binary into DIR instead of ~/.local/bin.
  --skills AGENT     Also install the keel Agent Skills for AGENT, without
                     asking: claude (~/.claude/skills) or pi
                     (~/.pi/agent/skills). Repeatable.
  --no-skills        Neither install nor refresh the Agent Skills.
  --help             Show this help.

Skills installed before are refreshed on every run, unless --no-skills.
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      [ $# -ge 2 ] || { echo "error: --version needs a value (e.g. v0.1.0)" >&2; exit 2; }
      VERSION="$2"; shift 2 ;;
    --bin-dir)
      [ $# -ge 2 ] || { echo "error: --bin-dir needs a directory" >&2; exit 2; }
      BIN_DIR="$2"; shift 2 ;;
    --skills)
      [ $# -ge 2 ] || { echo "error: --skills needs an agent: claude or pi" >&2; exit 2; }
      case "$2" in
        claude|pi) SKILLS+=("$2") ;;
        *) echo "error: unknown agent for --skills: $2 (claude or pi)" >&2; exit 2 ;;
      esac
      shift 2 ;;
    --no-skills) NO_SKILLS=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done
if [ -n "$NO_SKILLS" ] && [ ${#SKILLS[@]} -gt 0 ]; then
  echo "error: --skills and --no-skills exclude each other" >&2
  exit 2
fi

# --- downloader: pick once by availability (no silent fallback on failure) ---
if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL --retry 3 --retry-delay 1 "$1"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -qO- "$1"; }
else
  echo "error: curl or wget is required" >&2
  exit 1
fi

# Network failures die with a clean message and exit code 1 instead of a
# raw curl/wget status under set -e.
try_fetch() { # <url> <dest-file> <what>
  if ! fetch "$1" > "$2"; then
    echo "error: could not download $3 from GitHub (network issue, or wrong --version?)" >&2
    exit 1
  fi
  [ -s "$2" ] || { echo "error: empty download for $3" >&2; exit 1; }
}

# --- platform detection -> release target triple ---
case "$(uname -s)" in
  Linux) OS="unknown-linux-gnu" ;;
  Darwin) OS="apple-darwin" ;;
  *)
    echo "error: unsupported OS '$(uname -s)' (keel supports macOS and Linux)" >&2
    exit 1
    ;;
esac
case "$(uname -m)" in
  x86_64|amd64) ARCH="x86_64" ;;
  arm64|aarch64) ARCH="aarch64" ;;
  *)
    echo "error: unsupported architecture '$(uname -m)'" >&2
    exit 1
    ;;
esac
TARGET="$ARCH-$OS"

# --- checksum tool ---
if command -v sha256sum >/dev/null 2>&1; then
  SUM=(sha256sum)
elif command -v shasum >/dev/null 2>&1; then
  SUM=(shasum -a 256)
else
  echo "error: sha256sum or shasum is required to verify the download" >&2
  exit 1
fi

# --- resolve release tag ---
if [ -z "$VERSION" ]; then
  echo "==> Resolving latest release..."
  if ! VERSION="$(fetch "https://api.github.com/repos/$REPO/releases/latest" \
    | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n1)"; then
    echo "error: could not reach GitHub to resolve the latest release of $REPO (rate limit? pass --version v0.1.0)" >&2
    exit 1
  fi
  if [ -z "$VERSION" ]; then
    echo "error: could not determine the latest release of $REPO" >&2
    exit 1
  fi
fi
if ! [[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-(alpha|beta|rc)\.[0-9]+)?$ ]]; then
  echo "error: version must look like v0.1.0, got: $VERSION" >&2
  exit 2
fi

ASSET="keel-$VERSION-$TARGET.tar.gz"
# KEEL_INSTALL_BASE_URL points the download at another copy of the release
# assets (CI tests the installer against a local file:// one).
BASE_URL="${KEEL_INSTALL_BASE_URL:-https://github.com/$REPO/releases/download/$VERSION}"
echo "==> Installing $REPO $VERSION for $TARGET"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"; rm -f "$BIN_DIR/.keel.new" 2>/dev/null || true' EXIT

# --- download + verify ---
echo "==> Downloading $ASSET"
try_fetch "$BASE_URL/$ASSET" "$TMP/$ASSET" "$ASSET"
try_fetch "$BASE_URL/SHA256SUMS" "$TMP/SHA256SUMS" "SHA256SUMS"

echo "==> Verifying checksum"
if ! ( cd "$TMP" && grep "  $ASSET\$" SHA256SUMS | "${SUM[@]}" -c - ); then
  echo "error: $ASSET is not listed in SHA256SUMS or its checksum mismatches (wrong --version?)" >&2
  exit 1
fi

# --- install ---
echo "==> Extracting"
mkdir "$TMP/pkg"
tar -xzf "$TMP/$ASSET" -C "$TMP/pkg"
[ -f "$TMP/pkg/keel" ] || { echo "error: archive did not contain a keel binary" >&2; exit 1; }

echo "==> Smoke-testing the binary"
if ! "$TMP/pkg/keel" --version >/dev/null 2>&1; then
  echo "error: downloaded binary failed to run on this system" >&2
  echo "       (open an issue at https://github.com/$REPO/issues with your OS/arch)" >&2
  exit 1
fi

mkdir -p "$BIN_DIR"
chmod +x "$TMP/pkg/keel"
mv "$TMP/pkg/keel" "$BIN_DIR/.keel.new"
mv "$BIN_DIR/.keel.new" "$BIN_DIR/keel"   # atomic swap, upgrades in place

echo "==> Installed: $("$BIN_DIR/keel" --version 2>/dev/null || echo "keel $VERSION") at $BIN_DIR/keel"

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *)
    echo "NOTE: $BIN_DIR is not on your PATH. Add this to your shell profile:"
    echo "  export PATH=\"$BIN_DIR:\$PATH\""
    ;;
esac

# --- Agent Skills: `keel` (operating runs) and `keel-workflows` (writing them) ---
skills_dir() { # <agent>
  case "$1" in
    claude) echo "$HOME/.claude/skills" ;;
    pi) echo "${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}/skills" ;;
  esac
}
agent_home() { # <agent>: the folder whose presence says the agent is installed
  case "$1" in
    claude) echo "$HOME/.claude" ;;
    pi) echo "${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}" ;;
  esac
}
agent_name() { # <agent>
  case "$1" in
    claude) echo "Claude Code" ;;
    pi) echo "pi" ;;
  esac
}

# Copy every skill of the archive into <dir>, replacing older copies. A
# skill that is a symlink (a link into a keel checkout) is left alone.
install_skills() { # <agent>
  local dir name
  dir="$(skills_dir "$1")"
  mkdir -p "$dir"
  for src in "$TMP"/pkg/skills/*/; do
    name="$(basename "$src")"
    if [ -L "$dir/$name" ]; then
      echo "    $dir/$name is a symlink; left as it is"
      continue
    fi
    rm -rf "${dir:?}/.${name:?}.new"
    cp -R "$src" "$dir/.$name.new"
    rm -rf "${dir:?}/${name:?}"
    mv "$dir/.$name.new" "$dir/$name"
    echo "    $dir/$name"
  done
}

if [ -z "$NO_SKILLS" ] && [ -d "$TMP/pkg/skills" ]; then
  # Already installed (a real folder, not a link) → refreshed without asking.
  for agent in claude pi; do
    d="$(skills_dir "$agent")/keel"
    if [ -f "$d/SKILL.md" ] && [ ! -L "$d" ]; then
      case " ${SKILLS[*]-} " in *" $agent "*) ;; *) SKILLS+=("$agent") ;; esac
    fi
  done

  if [ ${#SKILLS[@]} -eq 0 ]; then
    # First install: ask on the terminal (not stdin under `curl | bash`)
    # for each agent present on this machine.
    if (: </dev/tty) 2>/dev/null; then
      for agent in claude pi; do
        [ -d "$(agent_home "$agent")" ] || continue
        printf "Install the keel Agent Skills for %s in %s? [y/N] " \
          "$(agent_name "$agent")" "$(skills_dir "$agent")" >/dev/tty
        read -r answer </dev/tty || answer=""
        case "$answer" in [yY]|[yY][eE][sS]) SKILLS+=("$agent") ;; esac
      done
    else
      echo
      echo "To install the keel Agent Skills, run this script again with --skills claude (or --skills pi)."
    fi
  fi

  for agent in ${SKILLS[@]+"${SKILLS[@]}"}; do
    echo "==> Agent Skills for $(agent_name "$agent")"
    install_skills "$agent"
  done
fi

# --- pi: every agent step runs on it ---
version_ge() { # <a> <b>: a >= b, both X.Y.Z
  [ "$(printf '%s\n%s\n' "$2" "$1" | sort -t. -k1,1n -k2,2n -k3,3n | head -n1)" = "$2" ]
}
echo
if ! command -v pi >/dev/null 2>&1; then
  echo "NOTE: pi is not on your PATH. keel runs every agent step on pi >= $PI_MIN:"
  echo "  https://github.com/earendil-works/pi"
else
  PI_V="$(pi --version 2>/dev/null | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -n1 || true)"
  if [ -z "$PI_V" ]; then
    echo "NOTE: could not read pi's version; keel needs pi >= $PI_MIN."
  elif ! version_ge "$PI_V" "$PI_MIN"; then
    echo "NOTE: pi $PI_V found; keel needs pi >= $PI_MIN. Upgrade pi before running a workflow."
  fi
fi

echo "Get started: keel workflows · keel --help"
echo "Docs: https://github.com/$REPO#readme"
