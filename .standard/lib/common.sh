# shellcheck shell=bash
# Output, configuration and Git helpers.

VIOLATIONS=0

if [ -t 2 ] && [ -z "${NO_COLOR:-}" ]; then
  RED=$'\033[31m' YELLOW=$'\033[33m' GREEN=$'\033[32m' RESET=$'\033[0m'
else
  RED='' YELLOW='' GREEN='' RESET=''
fi

info() { printf '%s\n' "$*" >&2; }
warn() { printf '%swarning:%s %s\n' "$YELLOW" "$RESET" "$*" >&2; }
die() {
  printf '%serror:%s %s\n' "$RED" "$RESET" "$*" >&2
  exit 1
}

violation() { # RULE MESSAGE
  VIOLATIONS=$((VIOLATIONS + 1))
  printf '%s✗ %s%s %s\n' "$RED" "$1" "$RESET" "$2" >&2
}
notice() { # RULE MESSAGE: a SHOULD rule, which never blocks
  printf '%s! %s%s %s\n' "$YELLOW" "$1" "$RESET" "$2" >&2
}

# Return a failure if there were violations, unless the project is in warn mode.
finish() {
  [ "$VIOLATIONS" -gt 0 ] || return 0
  if [ "$(config mode strict)" = warn ]; then
    warn "$VIOLATIONS violation(s) found; not blocking because mode=warn"
    return 0
  fi
  info "$VIOLATIONS violation(s) found. The rules are in .standard/STANDARD.md"
  return 1
}

need_value() { [ $# -ge 2 ] || die "$1 needs a value"; }

enter_repo() {
  local root
  root=$(git rev-parse --show-toplevel 2>/dev/null) || die "not inside a Git repository"
  cd "$root" || die "cannot enter $root"
}

require_project() {
  enter_repo
  [ -f .standard/config ] || die "this project has not adopted the standard; run: devstd init"
}

# Read a key from .standard/config. The file is parsed, never executed.
config() { # KEY [DEFAULT]
  local line value=''
  if [ -f .standard/config ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      case $line in "$1="*) value=${line#*=} ;; esac
    done <.standard/config
  fi
  printf '%s\n' "${value:-${2:-}}"
}

confirm() { # QUESTION
  local answer=''
  printf '%s [y/N] ' "$1" >&2
  IFS= read -r answer || true
  case $answer in y | Y | yes | YES) return 0 ;; *) return 1 ;; esac
}

resolve_commit() { git rev-parse -q --verify "$1^{commit}" 2>/dev/null; }

# Print "^SHA" to leave out everything up to the adoption commit.
adoption_exclude() {
  local adopted sha
  adopted=$(config adopted_at)
  [ -n "$adopted" ] || return 0
  if sha=$(resolve_commit "$adopted"); then
    printf '^%s\n' "$sha"
  else
    warn "adopted_at=$adopted is not in this clone; checking without it"
  fi
}

require_full_history() {
  [ "$(git rev-parse --is-shallow-repository)" != true ] ||
    die "this is a shallow clone; the full history is needed (fetch-depth: 0 on GitHub, clone: depth: full on Bitbucket, or: git fetch --unshallow)"
}

# Run a Make target without the variables Git sets for hooks. They would make
# any Git command inside the project's tests act on this repository.
run_make() { # TARGET
  (
    # shellcheck disable=SC2046
    unset $(git rev-parse --local-env-vars) MAKEFLAGS MFLAGS MAKELEVEL
    make "$1" </dev/null
  )
}

make_has_target() { # TARGET
  (
    unset MAKEFLAGS MFLAGS MAKELEVEL
    { make -pqRr __devstd_none__ 2>/dev/null || true; } | LC_ALL=C awk -v target="$1" '
      /^# Not a target/ { skip = 1; next }
      index($0, target ":") == 1 { if (!skip) found = 1 }
      { skip = 0 }
      END { exit !found }'
  )
}
