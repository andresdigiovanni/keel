# shellcheck shell=bash
# Conventional Commits parsing and validation.

COMMIT_TYPES='feat fix perf refactor docs test build ci style chore revert'

# Set C_TYPE, C_SCOPE, C_DESC, C_BREAKING, C_NOTE and C_BUMP from a message.
# Return 1 if the first line is not a conventional commit.
parse_message() { # MESSAGE
  local message=$1 subject line in_note=''
  local footer='^[A-Za-z][A-Za-z0-9-]*(: | #)[^[:space:]]'
  local re='^([a-z]+)(\(([^()]+)\))?(!)?: ([^[:space:]].*)$'
  C_TYPE='' C_SCOPE='' C_DESC='' C_BREAKING='' C_NOTE='' C_BUMP=none
  subject=${message%%$'\n'*}

  if is_default_revert "$message"; then
    C_TYPE=revert C_DESC=$subject C_BUMP=patch
    return 0
  fi

  [[ $subject =~ $re ]] || return 1
  C_TYPE=${BASH_REMATCH[1]}
  C_SCOPE=${BASH_REMATCH[3]:-}
  C_BREAKING=${BASH_REMATCH[4]:-}
  C_DESC=${BASH_REMATCH[5]}
  case " $COMMIT_TYPES " in *" $C_TYPE "*) ;; *) return 1 ;; esac

  while IFS= read -r line; do
    case $line in
      'BREAKING CHANGE: '* | 'BREAKING-CHANGE: '*)
        C_BREAKING='!' in_note=yes
        C_NOTE=${C_NOTE:+$C_NOTE$'\n'}${line#*: }
        ;;
      *)
        # A note can have several lines and paragraphs. The next footer ends it.
        if [[ $line =~ $footer ]]; then in_note=''; fi
        [ -z "$in_note" ] || C_NOTE=$C_NOTE$'\n'$line
        ;;
    esac
  done <<<"$message"
  while [ "${C_NOTE%$'\n'}" != "$C_NOTE" ]; do C_NOTE=${C_NOTE%$'\n'}; done

  if [ -n "$C_BREAKING" ]; then
    C_BUMP=major
  else
    case $C_TYPE in
      feat) C_BUMP=minor ;;
      fix | perf | revert) C_BUMP=patch ;;
    esac
  fi
}

is_default_revert() { # MESSAGE
  case ${1%%$'\n'*} in
    'Revert "'*'"' | 'Reapply "'*'"') ;;
    *) return 1 ;;
  esac
  case $1 in *'This reverts commit '*) return 0 ;; *) return 1 ;; esac
}

check_message() { # MESSAGE LABEL [allow-fixup]
  local message=$1 label=$2 subject rest second
  subject=${message%%$'\n'*}

  case $subject in
    'fixup! '* | 'squash! '* | 'amend! '*)
      [ "${3:-}" = allow-fixup ] ||
        violation COMMIT-6 "$label must be squashed before merging: $subject"
      return 0
      ;;
  esac

  if ! parse_message "$message"; then
    violation COMMIT-1 "$label is not a conventional commit: ${subject:-(empty)}"
    info "    Expected: <type>[(scope)][!]: <description>"
    info "    Example:  feat(auth): add password recovery"
    info "    Types:    $COMMIT_TYPES"
    return 0
  fi
  ! is_default_revert "$message" || return 0

  case $subject in *.) violation COMMIT-4 "$label must not end its first line with a period: $subject" ;; esac
  [ ${#subject} -le 72 ] || notice COMMIT-4 "$label has a first line of ${#subject} characters (72 recommended)"

  if [ "$message" != "$subject" ]; then
    rest=${message#*$'\n'}
    second=${rest%%$'\n'*}
    [ -z "$second" ] || violation COMMIT-1 "$label needs a blank line after the first line"
  fi
}

# Print the revisions that a CI run has to validate, as git-log arguments.
ci_range() { # [BASE]
  local base='' main tag
  if [ -n "${1:-}" ]; then
    # A new branch has an all-zero base, and a force push can have a lost one.
    base=$(resolve_commit "$1") || base=''
  fi
  if [ -z "$base" ]; then
    main=$(resolve_commit "refs/remotes/$(config remote origin)/$(config main_branch main)") || main=''
    if [ -n "$main" ] && ! git merge-base --is-ancestor HEAD "$main"; then
      base=$main
    else
      tag=$(last_stable_tag)
      [ -z "$tag" ] || base=$(resolve_commit "$tag")
    fi
  fi
  printf 'HEAD %s %s\n' "${base:+^$base}" "$(adoption_exclude)"
}

check_commits() { # REVISION...
  local record count=0
  while IFS= read -r -d '' record; do
    count=$((count + 1))
    check_message "${record#*$'\n'}" "commit ${record%%$'\n'*}"
  done < <(git log -z --no-show-signature --no-merges --format='%h%n%B' "$@" --)
  info "Checked $count commit message(s)"
}

cmd_commit() {
  local type scope description breaking body message file line number=0 name
  require_project
  ! git diff --cached --quiet || die "nothing is staged; run git add first"

  info "Type of change:"
  for name in $COMMIT_TYPES; do
    number=$((number + 1))
    info "  $number) $name"
  done
  while :; do
    printf 'Type (number or name): ' >&2
    IFS= read -r type || die "cancelled"
    number=0
    for name in $COMMIT_TYPES; do
      number=$((number + 1))
      if [ "$type" = "$number" ] || [ "$type" = "$name" ]; then
        type=$name
        break 2
      fi
    done
  done

  printf 'Scope (optional): ' >&2
  IFS= read -r scope || die "cancelled"
  description=''
  while [ -z "$description" ]; do
    printf 'Description: ' >&2
    IFS= read -r description || die "cancelled"
  done
  printf 'Breaking change, described (empty if none): ' >&2
  IFS= read -r breaking || die "cancelled"
  info "Body (optional, finish with an empty line):"
  body=''
  while IFS= read -r line && [ -n "$line" ]; do body=$body$line$'\n'; done

  message="$type${scope:+($scope)}${breaking:+!}: $description"
  [ -z "$body" ] || message=$message$'\n\n'${body%$'\n'}
  [ -z "$breaking" ] || message=$message$'\n\n'"BREAKING CHANGE: $breaking"

  file=$(mktemp)
  printf '%s\n' "$message" >"$file"
  if git commit -F "$file"; then
    rm -f "${file:?}"
  else
    die "the commit failed; your message is saved in $file"
  fi
}
