# shellcheck shell=bash
# Compliance report. It does not run "make check" or "make test".

pass() { printf '%s✓ %s%s %s\n' "$GREEN" "$1" "$RESET" "$2" >&2; }

cmd_doctor() {
  local target before file ci='' range hook missing=''
  require_project
  info "development-standard $(cat .standard/VERSION)"

  if [ -n "$(find_makefile)" ]; then
    pass MAKE-1 "Makefile found"
    for target in setup check test commit release publish; do
      if make_has_target "$target"; then
        pass MAKE-2 "make $target"
      else
        violation MAKE-2 "the target '$target' is missing"
      fi
    done
  else
    violation MAKE-1 "there is no Makefile"
  fi

  if [ -f CHANGELOG.md ]; then
    pass CHANGELOG-1 "CHANGELOG.md found"
  else
    violation CHANGELOG-1 "there is no CHANGELOG.md"
  fi

  check_version_files

  if resolve_commit HEAD >/dev/null; then
    if [ "$(git rev-parse --is-shallow-repository)" = true ]; then
      notice COMMIT-1 "commits and tags not checked: this is a shallow clone"
    else
      range="HEAD $(adoption_exclude)"
      before=$VIOLATIONS
      # shellcheck disable=SC2086
      check_commits $range
      [ "$VIOLATIONS" -gt "$before" ] || pass COMMIT-1 "commit messages since adoption"
      before=$VIOLATIONS
      check_tags
      [ "$VIOLATIONS" -gt "$before" ] || pass VERSION-2 "tags since adoption"
    fi
  fi

  for hook in $HOOKS; do
    grep -qs devstd "$(git rev-parse --git-path hooks)/$hook" || missing="$missing $hook"
  done
  if [ -z "$missing" ] || hooks_integrated; then
    pass ENFORCE-1 "Git hooks installed"
  else
    notice ENFORCE-1 "hooks not installed in this clone:$missing (run make setup)"
  fi

  for file in .github/workflows/*.yml .github/workflows/*.yaml bitbucket-pipelines.yml \
    .gitlab-ci.yml .circleci/config.yml azure-pipelines.yml Jenkinsfile .travis.yml \
    .woodpecker.yml .drone.yml; do
    if grep -qs 'devstd ci' "$file"; then ci=$file; fi
  done
  if [ -n "$ci" ]; then
    pass ENFORCE-2 "CI runs the checks ($ci)"
  else
    violation ENFORCE-2 "no known CI file runs: .standard/bin/devstd ci"
  fi

  if [ "$(config mode strict)" = strict ]; then
    pass ENFORCE-4 "strict mode"
  else
    violation ENFORCE-4 "full compliance needs mode=strict"
  fi

  if [ "$VIOLATIONS" -gt 0 ]; then
    info "$VIOLATIONS problem(s) found"
    return 1
  fi
  info "${GREEN}The project follows the standard${RESET}"
}
