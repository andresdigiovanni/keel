# shellcheck shell=bash
# Semantic Versioning and tags.

NUMBER='(0|[1-9][0-9]*)'
STABLE_RE="^$NUMBER\\.$NUMBER\\.$NUMBER\$"
TAG_RE="^v$NUMBER\\.$NUMBER\\.$NUMBER(-(alpha|beta|rc)\\.[1-9][0-9]*)?\$"

is_stable_version() { [[ $1 =~ $STABLE_RE ]]; }
is_valid_tag() { [[ $1 =~ $TAG_RE ]]; }

version_gt() { # A B
  local a1 a2 a3 b1 b2 b3
  IFS=. read -r a1 a2 a3 <<<"$1"
  IFS=. read -r b1 b2 b3 <<<"$2"
  if [ "$a1" -ne "$b1" ]; then [ "$a1" -gt "$b1" ]; return; fi
  if [ "$a2" -ne "$b2" ]; then [ "$a2" -gt "$b2" ]; return; fi
  [ "$a3" -gt "$b3" ]
}

# Latest stable tag in the history of HEAD. The "v" is optional here because
# tags that predate adoption may not have it.
last_stable_tag() {
  resolve_commit HEAD >/dev/null || return 0
  git tag --merged HEAD |
    { grep -E '^v?(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' || true; } |
    awk '{ version = $0; sub(/^v/, "", version); print version, $0 }' |
    sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1 | cut -d' ' -f2
}

# Print the known manifests that contain a version.
version_files() {
  local file pattern
  while IFS= read -r -d '' file; do
    case /$file in
      */test/* | */tests/* | */fixtures/* | */examples/* | */vendor/* | */node_modules/*) continue ;;
      */package.json) pattern='^[[:space:]]*"version"[[:space:]]*:' ;;
      */Cargo.toml | */pyproject.toml) pattern='^version[[:space:]]*=' ;;
      *) continue ;;
    esac
    ! grep -qsE "$pattern" "$file" || printf '%s\n' "$file"
  done < <(git ls-files -z --cached --others --exclude-standard)
}

check_version_files() {
  local files
  [ -z "$(config version_command)" ] || return 0
  files=$(version_files)
  [ -n "$files" ] || return 0
  notice VERSION-7 "make release will not update the version in these files:"
  printf '%s\n' "$files" | sed 's/^/    /' >&2
  info "    Set version_command in .standard/config, or set it to true if this is intended"
}

next_version() { # CURRENT BUMP
  local major minor patch bump=$2
  IFS=. read -r major minor patch <<<"$1"
  [ "$major" -gt 0 ] || [ "$bump" != major ] || bump=minor
  case $bump in
    major) printf '%s.0.0\n' "$((major + 1))" ;;
    minor) printf '%s.%s.0\n' "$major" "$((minor + 1))" ;;
    patch) printf '%s.%s.%s\n' "$major" "$minor" "$((patch + 1))" ;;
  esac
}

check_tag() { # TAG
  if ! is_valid_tag "$1"; then
    violation VERSION-2 "tag $1 is not valid; expected vX.Y.Z or vX.Y.Z-rc.N (also alpha, beta)"
  elif [ "$(git cat-file -t "refs/tags/$1" 2>/dev/null)" != tag ]; then
    violation VERSION-2 "tag $1 is not annotated; create tags with make release"
  fi
}

# Check the tags created since adoption.
check_tags() {
  local tag exclude count=0
  exclude=$(adoption_exclude)
  while IFS= read -r tag; do
    count=$((count + 1))
    check_tag "$tag"
  done < <(git tag --merged HEAD ${exclude:+--no-merged "${exclude#^}"})
  info "Checked $count tag(s)"
}
