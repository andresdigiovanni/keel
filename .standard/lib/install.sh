# shellcheck shell=bash
# Adoption, updates and removal.

BLOCK_START='# >>> development-standard >>>'
BLOCK_END='# <<< development-standard <<<'
DRY_RUN=''

plan() { # DESCRIPTION: announce a change, and succeed if it has to be made
  if [ -n "$DRY_RUN" ]; then
    info "would $1"
    return 1
  fi
  info "$1"
}

cmd_init() {
  local mode=strict release_mode=direct main='' ci=auto url
  while [ $# -gt 0 ]; do
    case $1 in
      --dry-run) DRY_RUN=yes; shift ;;
      --mode) need_value "$@"; mode=$2; shift 2 ;;
      --release-mode) need_value "$@"; release_mode=$2; shift 2 ;;
      --main) need_value "$@"; main=$2; shift 2 ;;
      --ci) need_value "$@"; ci=$2; shift 2 ;;
      *) die "unknown option: $1" ;;
    esac
  done
  case $mode in strict | warn) ;; *) die "--mode must be strict or warn" ;; esac
  case $release_mode in direct | pr) ;; *) die "--release-mode must be direct or pr" ;; esac
  case $ci in auto | github | bitbucket | none) ;; *) die "--ci must be github, bitbucket or none" ;; esac
  enter_repo
  [ ! -f .standard/config ] || die "already installed; run: devstd update"

  [ -n "$main" ] || main=$(detect_main)
  if [ "$ci" = auto ]; then
    url=$(git remote get-url origin 2>/dev/null) || url=''
    case $url in
      *github.com*) ci=github ;;
      *bitbucket.org*) ci=bitbucket ;;
      *) ci=none ;;
    esac
  fi

  if [ "$DEVSTD_HOME" != "$(pwd -P)/.standard" ] && plan "copy the tool to .standard/"; then
    copy_tool .standard
  fi
  if plan "create .standard/config"; then
    print_config "$mode" "$main" "$release_mode" >.standard/config
  fi
  # Before the project gets the files of the standard.
  report_conflicts
  install_makefile
  install_template CHANGELOG.md CHANGELOG.md
  install_template AGENTS.md AGENTS.md
  install_template editorconfig .editorconfig
  case $ci in
    github)
      install_template pull_request_template.md .github/pull_request_template.md
      install_template github.yml .github/workflows/ci.yml "$main"
      ;;
    bitbucket) install_template bitbucket.yml bitbucket-pipelines.yml "$main" ;;
    none) info "no CI file added; in your provider, run: .standard/bin/devstd ci" ;;
  esac
  if plan "install the Git hooks in this clone"; then
    # In a subshell: existing hooks must not stop the installation.
    (cmd_setup) || warn "the rest is installed; run make setup once the hooks are integrated"
  fi
  [ -z "$DRY_RUN" ] || return 0

  info ""
  info "${GREEN}Installed development-standard $(cat .standard/VERSION)${RESET}"
  info "Next steps:"
  info "  1. Make sure that 'make check' and 'make test' work"
  info "  2. Review and commit the new files"
  info "  3. Run '.standard/bin/devstd doctor' to see what is missing"
  info "Everyone else who clones the project has to run 'make setup' once"
}

# Warn about what the project already has and "make release" would not handle.
report_conflicts() {
  local file files=''
  check_version_files
  [ -z "$(unreleased_entries)" ] ||
    warn "the Unreleased section of CHANGELOG.md will stay unpublished: make release generates its entries from the commits"
  for file in .github/workflows/*.yml .github/workflows/*.yaml bitbucket-pipelines.yml .gitlab-ci.yml; do
    if makes_releases "$file"; then files="$files $file"; fi
  done
  for file in .releaserc* release.config.* release-please-config.json .changeset; do
    if [ -e "$file" ]; then files="$files $file"; fi
  done
  [ -z "$files" ] ||
    warn "these files may push commits or create releases by themselves, which conflicts with make release:$files"
}

# A guess. "gh release create --verify-tag" only publishes an existing tag.
makes_releases() { # CI_FILE
  [ -f "$1" ] || return 1
  grep -vE '^[[:space:]]*#' "$1" |
    grep -E 'git push|gh release create|semantic-release|release-please|release-plz|changesets/action' |
    grep -qv -e --verify-tag
}

detect_main() {
  local ref
  if ref=$(git symbolic-ref -q --short refs/remotes/origin/HEAD); then
    printf '%s\n' "${ref#origin/}"
  elif git rev-parse -q --verify refs/heads/main >/dev/null; then
    echo main
  elif git rev-parse -q --verify refs/heads/master >/dev/null; then
    echo master
  else
    git symbolic-ref -q --short HEAD || echo main
  fi
}

copy_tool() { # DESTINATION
  local item
  mkdir -p "$1"
  for item in bin lib templates standard.mk VERSION STANDARD.md; do
    # -L: in the source repository STANDARD.md is a symbolic link.
    cp -RL "$DEVSTD_HOME/$item" "$1/"
  done
}

print_config() { # MODE MAIN RELEASE_MODE
  local source adopted
  source=$(git -C "$DEVSTD_HOME" remote get-url origin 2>/dev/null) || source=''
  adopted=$(resolve_commit HEAD) || adopted=''
  cat <<CONFIG
# Settings of development-standard, as key=value. "devstd update" keeps this file.

# strict blocks on violations; warn only reports them.
mode=$1

# Branch and remote that releases come from.
main_branch=$2
remote=origin

# direct: "make release" pushes to the main branch and tags.
# pr: it pushes a release branch; run "make publish" after merging it.
release_mode=$3

# Command that writes the new version, \$DEVSTD_VERSION, to the project files.
# Example: npm version "\$DEVSTD_VERSION" --no-git-tag-version
version_command=

# Also run "make test" on every commit, not only in CI.
test_on_commit=false

# Files larger than this produce a warning.
max_file_size_mb=5

# Commit at which the project adopted the standard. Earlier ones are exempt.
adopted_at=$adopted

# Git repository that "devstd update" downloads from.
source=$source
CONFIG
}

install_template() { # TEMPLATE DESTINATION [MAIN_BRANCH]
  if [ -e "$2" ]; then
    info "keep the existing $2"
    case $1 in
      github.yml | bitbucket.yml) info "  add this command to it: .standard/bin/devstd ci (needs the full history)" ;;
    esac
    return 0
  fi
  plan "create $2" || return 0
  mkdir -p "$(dirname "$2")"
  sed "s|@MAIN@|${3:-}|g" "$DEVSTD_HOME/templates/$1" >"$2"
}

find_makefile() {
  local name
  # The order in which GNU Make looks for them. "find" compares the exact name,
  # also on case-insensitive disks.
  for name in GNUmakefile makefile Makefile; do
    if [ -n "$(find . -maxdepth 1 -name "$name")" ]; then
      printf '%s\n' "$name"
      return 0
    fi
  done
}

install_makefile() {
  local file target missing='' own=''
  file=$(find_makefile)
  if [ -n "$file" ]; then
    if grep -qF "$BLOCK_START" "$file"; then return 0; fi
    for target in check test; do
      make_has_target "$target" || missing="$missing $target"
    done
    for target in commit release publish; do
      if make_has_target "$target"; then
        warn "$file already defines '$target'; it was kept. Use 'make devstd-$target' instead"
      else
        own="$own $target"
      fi
    done
    plan "add the standard targets to $file" || return 0
    [ -z "$(tail -c 1 "$file")" ] || echo >>"$file"
    echo >>"$file"
  else
    file=Makefile missing=' check test' own=' commit release publish'
    plan "create Makefile" || return 0
  fi

  for target in $missing; do
    info "  define '$target' in $file: it fails until you do"
    printf '.PHONY: %s\n%s:\n\t@echo "Define the %s target in %s" >&2; exit 1\n\n' \
      "$target" "$target" "$target" "$file" >>"$file"
  done
  {
    echo "$BLOCK_START"
    echo "include .standard/standard.mk"
    echo ".PHONY: setup$own"
    # A prerequisite without a recipe extends "setup" if it already exists.
    for target in setup $own; do echo "$target: devstd-$target"; done
    echo "$BLOCK_END"
  } >>"$file"
}

is_source_repo() { [ -L .standard/STANDARD.md ]; }

cmd_update() {
  local from='' ref='' tmp
  while [ $# -gt 0 ]; do
    case $1 in
      --from) need_value "$@"; from=$2; shift 2 ;;
      --ref) need_value "$@"; ref=$2; shift 2 ;;
      *) die "unknown option: $1" ;;
    esac
  done
  [ ! -d "$from" ] || from=$(cd "$from" && pwd -P)
  require_project
  ! is_source_repo || die "this is the source repository of the tool"
  [ -z "$(git status --porcelain -- .standard)" ] || die "commit or discard your changes in .standard/ first"
  [ -n "$from" ] || from=$(config source)
  [ -n "$from" ] || die "set source in .standard/config, or use --from"

  if [ -z "$ref" ]; then
    ref=$(git ls-remote --tags --refs "$from" | sed 's|.*refs/tags/||' |
      { grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' || true; } | sed 's/^v//' |
      sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)
    [ -n "$ref" ] || die "$from has no releases; choose a branch with --ref"
    ref=v$ref
  fi
  tmp=$(mktemp -d)
  # Not clone --branch, which warns that an annotated tag "is not a commit".
  { git clone --quiet --depth 1 --no-checkout -- "$from" "$tmp/tool" &&
    git -C "$tmp/tool" fetch --quiet --depth 1 origin "$ref" &&
    git -C "$tmp/tool" checkout --quiet --detach FETCH_HEAD; } ||
    die "could not download $ref from $from"
  [ -x "$tmp/tool/.standard/bin/devstd" ] || die "$from does not contain the tool"
  # The new version installs itself, because it knows its own files.
  "$tmp/tool/.standard/bin/devstd" _sync
  rm -rf "${tmp:?}/tool"
  rmdir "$tmp"
}

cmd_sync() {
  local old
  require_project
  [ "$DEVSTD_HOME" != "$(pwd -P)/.standard" ] || die "_sync is internal; use update"
  if [ -e .standard.new ] || [ -e .standard.old ]; then
    die "an earlier update left .standard.new or .standard.old; review and remove them"
  fi
  old=$(cat .standard/VERSION)
  copy_tool .standard.new
  cp .standard/config .standard.new/config
  mv .standard .standard.old
  mv .standard.new .standard
  rm -rf ./.standard.old
  info "Updated from $old to $(cat .standard/VERSION)"
  report_update "$old"
  info "Review the changes with git diff"
}

# Tell what is new, and what "update" leaves to the project.
report_update() { # OLD_VERSION
  local changes lines
  changes=$(changes_since "$1")
  if [ -n "$changes" ]; then
    info ""
    info "$changes"
    info ""
  fi
  lines=$(new_config_lines)
  if [ -n "$lines" ]; then
    info "Your .standard/config was kept. The one of this version also has these lines:"
    info "$lines"
    info ""
  fi
  case $changes in
    *'### Breaking changes'*) warn "there are breaking changes; follow their notes above" ;;
  esac
}

# Print the changelog entries of the tool that are newer than a version.
changes_since() { # VERSION
  local line show=''
  if ! is_stable_version "$1" || [ ! -f "$DEVSTD_HOME/../CHANGELOG.md" ]; then return 0; fi
  while IFS= read -r line || [ -n "$line" ]; do
    if [[ $line =~ $HEADING_RE ]]; then
      show=''
      ! version_gt "${BASH_REMATCH[1]}" "$1" || show=yes
    fi
    [ -z "$show" ] || printf '%s\n' "$line"
  done <"$DEVSTD_HOME/../CHANGELOG.md" | git stripspace
}

# Print the settings and comments that .standard/config lacks. Values are the
# project's own, so they are not compared.
new_config_lines() {
  local line known
  known=$(sed 's/^\([a-z_]*=\).*/\1/' .standard/config)
  print_config strict main direct | while IFS= read -r line; do
    case $line in
      '') continue ;;
      '#'*) ;;
      *) line=${line%%=*}= ;;
    esac
    grep -qxF -e "$line" <<<"$known" || printf '  %s\n' "$line"
  done
}

cmd_uninstall() {
  local yes='' file dir hook output
  case ${1:-} in '') ;; --yes) yes=yes ;; *) die "unknown option: $1" ;; esac
  require_project
  ! is_source_repo || die "this is the source repository of the tool"
  [ -n "$yes" ] || confirm "Remove .standard/, its hooks and its Makefile block?" || die "cancelled"

  dir=$(git rev-parse --git-path hooks)
  for hook in $HOOKS; do
    if grep -qsF "$HOOK_MARK" "$dir/$hook"; then
      rm -f "${dir:?}/${hook:?}"
    fi
  done
  file=$(find_makefile)
  if [ -n "$file" ] && grep -qF "$BLOCK_START" "$file"; then
    output=$(mktemp)
    awk -v start="$BLOCK_START" -v end="$BLOCK_END" '
      $0 == start { skip = 1 }
      !skip { print }
      $0 == end { skip = 0 }' "$file" >"$output"
    cat "$output" >"$file"
    rm -f "${output:?}"
  fi
  rm -rf ./.standard
  info "Removed. The CI files, changelog and templates are yours; delete them if you want to"
}
