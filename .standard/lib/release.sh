# shellcheck shell=bash
# Releases have two steps: "release" writes the changelog and "publish" tags the
# commit that contains it. They run together unless main needs a pull request.

HEADING_RE='^## v((0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)) - [0-9]{4}-[0-9]{2}-[0-9]{2}$'

# Set BUMP and NOTES from a list of revisions.
collect_notes() { # REVISION...
  local record hash entry line skipped=0
  local breaking='' features='' fixes='' perf='' reverts=''
  BUMP=none NOTES=''
  while IFS= read -r -d '' record; do
    hash=${record%%$'\n'*}
    if ! parse_message "${record#*$'\n'}"; then
      skipped=$((skipped + 1))
      continue
    fi
    entry="- ${C_SCOPE:+**$C_SCOPE:** }$C_DESC ($hash)"$'\n'
    case $C_BUMP in
      major)
        if [ -n "$C_NOTE" ]; then
          # Indented, so that every line belongs to the list item.
          while IFS= read -r line; do entry=$entry${line:+  $line}$'\n'; done <<<"$C_NOTE"
        fi
        breaking=$breaking$entry
        BUMP=major
        continue
        ;;
      minor) [ "$BUMP" = major ] || BUMP=minor ;;
      patch) [ "$BUMP" != none ] || BUMP=patch ;;
    esac
    case $C_TYPE in
      feat) features=$features$entry ;;
      fix) fixes=$fixes$entry ;;
      perf) perf=$perf$entry ;;
      revert) reverts=$reverts$entry ;;
    esac
  done < <(git log -z --no-show-signature --no-merges --format='%h%n%B' "$@" --)

  add_section "Breaking changes" "$breaking"
  add_section "Features" "$features"
  add_section "Fixes" "$fixes"
  add_section "Performance" "$perf"
  add_section "Reverts" "$reverts"
  NOTES=${NOTES%$'\n'}
  [ "$skipped" -eq 0 ] ||
    warn "$skipped commit(s) are not conventional and were left out of the notes"
}

add_section() { # TITLE ENTRIES
  [ -z "$2" ] || NOTES=$NOTES"### $1"$'\n\n'$2$'\n'
}

# Version of the newest changelog entry written by this tool.
changelog_version() {
  local line
  while IFS= read -r line; do
    if [[ $line =~ $HEADING_RE ]]; then
      printf '%s\n' "${BASH_REMATCH[1]}"
      return 0
    fi
  done < <(git show HEAD:CHANGELOG.md 2>/dev/null)
}

changelog_section() { # REVISION VERSION
  git show "$1:CHANGELOG.md" | awk -v heading="## v$2 - " '
    index($0, heading) == 1 { found = 1; next }
    found && /^##? / { found = 0 }
    found { print }' | git stripspace
}

# Put a section above the newest version, below any introduction.
insert_changelog() { # SECTION_FILE
  local output
  output=$(mktemp)
  [ -f CHANGELOG.md ] || printf '# Changelog\n' >CHANGELOG.md
  awk -v section="$1" '
    function insert(  text) { while ((getline text < section) > 0) print text; done = 1 }
    !done && /^##?#? *\[?v?[0-9]+\.[0-9]+\.[0-9]+/ { insert(); print "" }
    { print; blank = ($0 == "") }
    END { if (!done) { if (!blank) print ""; insert() } }' CHANGELOG.md >"$output"
  # Not mv, which would replace the file permissions with those of mktemp.
  cat "$output" >CHANGELOG.md
  rm -f "${output:?}"
}

# Print the entries of a hand-written "Unreleased" section.
unreleased_entries() {
  [ -f CHANGELOG.md ] || return 0
  LC_ALL=C awk '
    /^## / { found = (tolower($0) ~ /^## *\[?unreleased/); next }
    /^\[[^]]*\]: / { next }
    found && !/^#/ && /[^ \t\r]/ { print }' CHANGELOG.md
}

# RELEASE-8, without depending on the CI provider: CI has not seen a commit that
# was never pushed.
check_pushed() {
  local remote count
  has_remote || return 0
  remote=$(config remote origin)
  count=$(git rev-list --count HEAD --not --remotes="$remote")
  [ "$count" -eq 0 ] ||
    notice RELEASE-8 "$count commit(s) are not in $remote yet, so CI has not checked them"
}

edit_notes() { # FILE
  local editor
  editor=$(git var GIT_EDITOR) || die "no editor configured"
  sh -c "$editor \"\$1\"" editor "$1" || die "the editor failed; nothing was changed"
  grep -q '[^[:space:]]' "$1" || die "the notes are empty; nothing was changed"
}

require_clean() { # MESSAGE
  [ -z "$(git status --porcelain)" ] || die "$1"
}

has_remote() { git remote get-url "$(config remote origin)" >/dev/null 2>&1; }

push_note() { if has_remote; then printf ' and push it to %s' "$(config remote origin)"; fi; }

fetch_remote() {
  local remote
  has_remote || return 0
  remote=$(config remote origin)
  git fetch --quiet --tags "$remote" || die "could not fetch from $remote"
}

remote_main() {
  resolve_commit "refs/remotes/$(config remote origin)/$(config main_branch main)"
}

require_main() {
  local main remote_sha
  main=$(config main_branch main)
  [ "$(git symbolic-ref -q --short HEAD || true)" = "$main" ] || die "switch to $main first"
  if remote_sha=$(remote_main); then
    git merge-base --is-ancestor "$remote_sha" HEAD ||
      die "$main is behind its remote; run git pull first"
  fi
}

cmd_release() {
  local pre='' as='' dry_run='' yes='' last range current version prepared mode
  while [ $# -gt 0 ]; do
    case $1 in
      --pre) need_value "$@"; pre=$2; shift 2 ;;
      --as) need_value "$@"; as=${2#v}; shift 2 ;;
      --dry-run) dry_run=yes; shift ;;
      --yes) yes=yes; shift ;;
      *) die "unknown option: $1" ;;
    esac
  done
  case $pre in '' | alpha | beta | rc) ;; *) die "the prerelease must be alpha, beta or rc" ;; esac
  [ -z "$as" ] || is_stable_version "$as" || die "not a valid version: $as (expected X.Y.Z)"

  require_project
  mode=$(config release_mode direct)
  case $mode in direct | pr) ;; *) die "release_mode must be direct or pr" ;; esac
  require_full_history
  resolve_commit HEAD >/dev/null || die "there are no commits yet"
  fetch_remote
  if [ -z "$dry_run" ]; then
    require_clean "commit or stash your changes first"
    [ -n "$pre" ] || require_main
  fi

  last=$(last_stable_tag)
  current=${last#v}
  prepared=$(changelog_version)
  if [ -n "$prepared" ] && { [ -z "$current" ] || version_gt "$prepared" "$current"; }; then
    die "v$prepared is prepared but not tagged; run make publish first"
  fi

  range=HEAD
  [ -z "$last" ] || range="HEAD ^$(resolve_commit "refs/tags/$last")"
  # shellcheck disable=SC2086
  collect_notes $range
  if [ -n "$as" ]; then
    [ -z "$current" ] || version_gt "$as" "$current" || die "$as is not newer than $current"
    version=$as
  elif [ -z "$current" ]; then
    version=0.1.0
  elif [ "$BUMP" = none ]; then
    die "nothing to release since $last"
  else
    version=$(next_version "$current" "$BUMP")
  fi
  if [ -z "$NOTES" ]; then
    if [ -n "$current" ]; then NOTES='- Maintenance release'; else NOTES='- Initial release'; fi
  fi

  [ -z "$pre" ] || version=$(prerelease_version "$version" "$pre")
  ! git rev-parse -q --verify "refs/tags/v$version" >/dev/null || die "tag v$version already exists"

  info "Last release: ${last:-none}"
  info "New version:  v$version"
  info ""
  info "$NOTES"
  info ""
  if [ -z "$pre" ] && [ -n "$(unreleased_entries)" ]; then
    warn "the Unreleased section of CHANGELOG.md is not part of this release. To include it, cancel, remove it in a commit, and add its entries when the editor opens"
  fi
  [ -z "$dry_run" ] || return 0

  info "Running make check and make test"
  run_make check >&2 || die "make check failed"
  run_make test >&2 || die "make test failed"
  require_clean "make check or make test changed files; a release needs a clean tree"

  # In pr mode, CI checks the pull request of a stable release.
  if [ -n "$pre" ] || [ "$mode" = direct ]; then check_pushed; fi
  export DEVSTD_RELEASING=1
  if [ -n "$pre" ]; then
    release_prerelease "$version" "$yes"
  else
    release_stable "$version" "$mode" "$yes"
  fi
}

prerelease_version() { # VERSION IDENTIFIER
  local tag suffix id number highest=0
  for tag in $(git tag --points-at HEAD); do
    case $tag in "v$1-$2."*) die "this commit is already tagged as $tag" ;; esac
  done
  for tag in $(git tag --list "v$1-*"); do
    is_valid_tag "$tag" || continue
    suffix=${tag#"v$1-"}
    id=${suffix%%.*}
    number=${suffix#*.}
    # alpha < beta < rc is also their alphabetical order.
    if [[ $id > $2 ]]; then die "$tag already exists, and v$1-$2.N would be older"; fi
    if [ "$id" = "$2" ] && [ "$number" -gt "$highest" ]; then highest=$number; fi
  done
  printf '%s-%s.%s\n' "$1" "$2" "$((highest + 1))"
}

release_prerelease() { # VERSION YES
  local file
  if [ -z "$2" ]; then
    file=$(mktemp)
    printf '%s\n' "$NOTES" >"$file"
    edit_notes "$file"
    NOTES=$(cat "$file")
    rm -f "${file:?}"
    confirm "Tag this commit as v$1$(push_note)?" || die "cancelled"
  fi
  create_tag "v$1" HEAD "$NOTES"
  if has_remote; then push_tag "v$1"; fi
  info "${GREEN}Released v$1${RESET}"
}

create_tag() { # TAG REVISION NOTES
  printf '%s\n\n%s\n' "$1" "$3" | git tag -a "$1" --cleanup=whitespace -F - "$2"
}

push_tag() { # TAG [BRANCH]
  git push --atomic "$(config remote origin)" "refs/tags/$1" ${2:+"$2"} && return 0
  # A tag that was never pushed must not look published.
  git tag -d "$1" >/dev/null
  [ -z "${2:-}" ] ||
    die "the push failed, so $1 was not tagged. The release commit is still in your local $2: run make publish to retry. If $2 is protected, set release_mode=pr and merge that commit through a pull request first"
  die "the push failed, so $1 was not created"
}

release_stable() { # VERSION MODE YES
  local version=$1 mode=$2 yes=$3 file main branch command question
  main=$(config main_branch main)
  branch=release/v$version
  if [ "$mode" = pr ]; then
    has_remote || die "release_mode=pr needs a remote"
    ! git rev-parse -q --verify "refs/heads/$branch" >/dev/null || die "branch $branch already exists"
  fi

  file=$(mktemp)
  printf '%s\n' "$NOTES" >"$file"
  if [ -z "$yes" ]; then
    edit_notes "$file"
    question="Commit and tag v$version$(push_note)?"
    [ "$mode" != pr ] || question="Commit v$version and push the branch $branch?"
    confirm "$question" || die "cancelled; nothing was changed"
  fi

  [ "$mode" != pr ] || git switch --quiet -c "$branch"
  NOTES=$(cat "$file")
  printf '## v%s - %s\n\n%s\n' "$version" "$(date +%Y-%m-%d)" "$NOTES" >"$file"
  insert_changelog "$file"
  rm -f "${file:?}"

  command=$(config version_command)
  if [ -n "$command" ]; then
    DEVSTD_VERSION=$version bash -c "$command" >&2 ||
      die "version_command failed; the changes are not committed (see git status)"
  fi
  # The tree was clean, so every change belongs to the release.
  git add -A
  git commit --quiet -m "chore(release): v$version" ||
    die "the release commit failed; the changes are staged (see git status)"

  if [ "$mode" = pr ]; then
    git push --quiet -u "$(config remote origin)" "$branch" ||
      die "could not push $branch; push it yourself and open a pull request"
    git switch --quiet "$main"
    info "${GREEN}Pushed $branch${RESET}"
    info "Open a pull request to $main. Once it is merged: git pull && make publish"
  else
    publish_version "$version" yes
  fi
}

cmd_publish() {
  local yes='' version last
  while [ $# -gt 0 ]; do
    case $1 in
      --yes) yes=yes; shift ;;
      *) die "unknown option: $1" ;;
    esac
  done
  require_project
  require_full_history
  fetch_remote
  require_main
  version=$(changelog_version)
  [ -n "$version" ] || die "no release is prepared; run make release first"
  if git rev-parse -q --verify "refs/tags/v$version" >/dev/null; then
    info "v$version is already published"
    return 0
  fi
  last=$(last_stable_tag)
  [ -z "$last" ] || version_gt "$version" "${last#v}" ||
    die "the changelog has v$version, which is not newer than $last"
  export DEVSTD_RELEASING=1
  publish_version "$version" "$yes"
}

publish_version() { # VERSION YES
  local version=$1 commit remote_sha branch='' main
  main=$(config main_branch main)
  # Other commits can land after the release commit, so HEAD may be too new.
  commit=$(git log --first-parent -m --no-show-signature --format=%H -S"## v$version - " -- CHANGELOG.md | tail -n 1)
  [ -n "$commit" ] || die "no commit adds v$version to CHANGELOG.md"

  if has_remote; then
    if ! remote_sha=$(remote_main) || ! git merge-base --is-ancestor "$commit" "$remote_sha"; then
      [ "$(config release_mode direct)" = direct ] ||
        die "the release commit is not in the remote $main yet; merge its pull request first"
      branch=$main
    fi
  fi
  [ -n "$2" ] || confirm "Tag $(git rev-parse --short "$commit") as v$version$(push_note)?" || die "cancelled"
  create_tag "v$version" "$commit" "$(changelog_section "$commit" "$version")"
  if has_remote; then push_tag "v$version" "$branch"; fi
  info "${GREEN}Released v$version${RESET}"
}
