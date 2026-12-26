# shellcheck shell=bash
# Checks on the contents that commits add.

SECRET_PATTERN='-----BEGIN ([A-Z]+ )*PRIVATE KEY( BLOCK)?-----'
SECRET_PATTERN="$SECRET_PATTERN|(AKIA|ASIA)[0-9A-Z]{16}"
SECRET_PATTERN="$SECRET_PATTERN|gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{22}"
SECRET_PATTERN="$SECRET_PATTERN|glpat-[A-Za-z0-9_-]{20}|xox[abprs]-[A-Za-z0-9-]{10}"
SECRET_PATTERN="$SECRET_PATTERN|[sr]k_live_[A-Za-z0-9]{24}|sk-ant-[A-Za-z0-9_-]{20}"
SECRET_PATTERN="$SECRET_PATTERN|AIza[A-Za-z0-9_-]{35}"

DIFF_OPTIONS='-U0 --no-color --no-ext-diff --no-textconv --src-prefix=a/ --dst-prefix=b/'

# Turn a zero-context patch into "file<TAB>line<TAB>added text" lines.
added_lines() {
  LC_ALL=C awk '
    removed > 0 && /^-/ { removed--; next }
    added > 0 && /^\+/ { print file "\t" line "\t" substr($0, 2); line++; added--; next }
    /^\+\+\+ / { file = substr($0, 5); sub(/^b\//, "", file); sub(/\t$/, "", file); next }
    /^@@ / {
      split($2, old, ","); split($3, new, ",")
      removed = (old[2] == "") ? 1 : old[2] + 0
      added = (new[2] == "") ? 1 : new[2] + 0
      line = substr(new[1], 2) + 0
    }'
}

# Read a patch and report secrets and conflict markers. The matched text is not
# printed, so that secrets do not end up in CI logs.
check_patch() {
  local lines file line
  lines=$(mktemp)
  added_lines >"$lines"
  while IFS=$'\t' read -r file line _; do
    violation REPO-1 "possible secret in $file:$line (if it is not one, add devstd:allow-secret to that line)"
  done < <(LC_ALL=C grep -aE -e "$SECRET_PATTERN" "$lines" | grep -av 'devstd:allow-secret')
  while IFS=$'\t' read -r file line _; do
    violation REPO-2 "merge conflict marker in $file:$line"
  done < <(LC_ALL=C grep -aE $'^[^\t]*\t[0-9]+\t(<<<<<<<|>>>>>>>)( |$)' "$lines")
  rm -f "${lines:?}"
}

max_file_bytes() {
  local limit
  limit=$(config max_file_size_mb 5)
  case $limit in '' | *[!0-9]*) die "max_file_size_mb must be a whole number" ;; esac
  printf '%s\n' "$((limit * 1024 * 1024))"
}

report_size() { # FILE BYTES
  notice REPO-3 "$1 is $(($2 / 1024 / 1024)) MiB (limit: $(config max_file_size_mb 5) MiB)"
}

check_staged() {
  local file size limit
  limit=$(max_file_bytes)
  # shellcheck disable=SC2086
  check_patch < <(git -c core.quotePath=false diff --cached $DIFF_OPTIONS)
  while IFS= read -r -d '' file; do
    size=$(git cat-file -s ":$file" 2>/dev/null) || continue
    [ "$size" -le "$limit" ] || report_size "$file" "$size"
  done < <(git diff --cached --name-only -z --diff-filter=ACMR)
}

# Look at every commit, not just the final state: a secret that was added and
# then removed is still in the history.
check_contents() { # REVISION...
  local limit size file
  limit=$(max_file_bytes)
  # shellcheck disable=SC2086
  check_patch < <(git -c core.quotePath=false log -p --no-show-signature --no-merges --format= $DIFF_OPTIONS "$@" --)
  while read -r size file; do
    report_size "$file" "$size"
  done < <(git rev-list --objects "$@" -- |
    git cat-file --batch-check='%(objecttype) %(objectsize) %(rest)' |
    awk -v limit="$limit" '$1 == "blob" && $2 > limit { sub(/^blob /, ""); print }')
}
