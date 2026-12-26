# shellcheck shell=bash
# Git hooks and the CI entry point, which runs the same checks and the tests.

HOOKS='pre-commit commit-msg pre-push'
HOOK_MARK='# Installed by development-standard'

cmd_setup() {
  local dir hook path blocked=''
  require_project
  dir=$(git rev-parse --git-path hooks)
  if [ -n "$(git config core.hooksPath || true)" ]; then
    # Another tool, such as Husky, or the user manages this directory.
    if hooks_integrated; then
      info "Hooks are already integrated through $dir"
      return 0
    fi
    print_integration "$dir"
    die "hooks not installed: core.hooksPath is already set to $dir"
  fi

  mkdir -p "$dir"
  for hook in $HOOKS; do
    path=$dir/$hook
    if [ -e "$path" ] && ! grep -q "devstd" "$path"; then
      blocked="$blocked $hook"
      continue
    fi
    if [ ! -e "$path" ] || grep -qF "$HOOK_MARK" "$path"; then
      write_hook "$path" "$hook"
    fi
  done
  if [ -n "$blocked" ]; then
    print_integration "$dir"
    die "existing hooks were left untouched:$blocked"
  fi
  info "Git hooks installed"
}

write_hook() { # PATH HOOK
  cat >"$1" <<HOOK
#!/bin/sh
$HOOK_MARK
root=\$(git rev-parse --show-toplevel) || exit 1
# Do nothing on branches that predate the standard.
[ -x "\$root/.standard/bin/devstd" ] || exit 0
exec "\$root/.standard/bin/devstd" hook $2 "\$@"
HOOK
  chmod +x "$1"
}

print_integration() { # HOOKS_DIR
  local hook
  info "This repository already has hooks in $1."
  info "Add one line to each of them so that they also run the standard:"
  for hook in $HOOKS; do
    info "  $hook: .standard/bin/devstd hook $hook \"\$@\" || exit 1"
  done
}

hooks_integrated() {
  local dir hook
  dir=$(git rev-parse --git-path hooks)
  for hook in $HOOKS; do
    # Husky keeps the editable hooks one level above core.hooksPath.
    grep -qs "devstd" "$dir/$hook" "$dir/../$hook" || return 1
  done
}

cmd_hook() {
  local hook=${1:-}
  [ $# -eq 0 ] || shift
  require_project
  case $hook in
    pre-commit) hook_pre_commit ;;
    commit-msg) hook_commit_msg "$@" ;;
    pre-push) hook_pre_push ;;
    *) die "unknown hook: $hook" ;;
  esac
}

check_make() { # TARGET
  info "Running make $1"
  run_make "$1" >&2 || violation "MAKE-2" "make $1 failed"
}

# Identify the uncommitted changes in tracked files.
tracked_state() { git diff --no-ext-diff --no-textconv HEAD | git hash-object --stdin; }

check_make_clean() { # TARGET: also check that it does not modify tracked files
  local before
  before=$(tracked_state)
  check_make "$1"
  if [ "$(tracked_state)" != "$before" ]; then
    violation MAKE-4 "make $1 must not modify tracked files. Files with changes:"
    git diff --name-only HEAD | sed 's/^/    /' >&2
  fi
}

hook_pre_commit() {
  check_staged
  if [ -z "${DEVSTD_RELEASING:-}" ]; then
    check_make check
    [ "$(config test_on_commit false)" != true ] || check_make test
  fi
  finish
}

hook_commit_msg() { # FILE
  local message
  [ $# -ge 1 ] || die "commit-msg needs the message file"
  if git rev-parse -q --verify MERGE_HEAD >/dev/null; then return 0; fi
  # Drop the diff that "git commit --verbose" adds, and then the comments.
  message=$(sed '/^. -* >8 -*$/,$d' "$1" | git stripspace --strip-comments)
  check_message "$message" "the message" allow-fixup
  finish
}

hook_pre_push() {
  local local_ref local_sha remote_ref remote_sha tag adopted
  adopted=$(adoption_exclude)
  adopted=${adopted#^}
  while read -r local_ref local_sha remote_ref remote_sha; do
    case $remote_ref in
      refs/tags/*)
        tag=${remote_ref#refs/tags/}
        if [[ $local_sha =~ ^0+$ ]]; then
          ! is_valid_tag "$tag" || violation VERSION-3 "published tag $tag must not be deleted"
          continue
        fi
        if ! [[ $remote_sha =~ ^0+$ ]] && is_valid_tag "$tag"; then
          violation VERSION-3 "published tag $tag must not be moved"
        fi
        if [ -n "$adopted" ] && git merge-base --is-ancestor "$local_sha" "$adopted" 2>/dev/null; then
          continue
        fi
        if [ "$local_ref" = "$remote_ref" ]; then
          check_tag "$tag"
        elif ! is_valid_tag "$tag"; then
          violation VERSION-2 "tag $tag is not valid"
        fi
        ;;
    esac
  done
  finish
}

cmd_ci() {
  local base=${DEVSTD_BASE:-} range
  while [ $# -gt 0 ]; do
    case $1 in
      --base) need_value "$@"; base=$2; shift 2 ;;
      *) die "unknown option: $1" ;;
    esac
  done
  require_project
  require_full_history
  resolve_commit HEAD >/dev/null || die "there are no commits yet"
  range=$(ci_range "$base")
  # The pull request title becomes the commit message in a squash merge.
  [ -z "${DEVSTD_PR_TITLE:-}" ] || check_message "$DEVSTD_PR_TITLE" "the pull request title"
  # shellcheck disable=SC2086
  check_commits $range
  # shellcheck disable=SC2086
  check_contents $range
  check_tags
  check_make_clean check
  check_make_clean test
  finish || exit 1
  info "${GREEN}Checks finished${RESET}"
}
