---
type: script
description: finds the change under review and freezes the tree the reviewers read it in
inputs:
  base: { type: string, default: "HEAD" }
  head: { type: string, default: "" }
  repo: { type: string, default: "", description: "where the change is, when not the working tree: a repository path review-resolve picked" }
script: review_scope.py
exit_codes: { 0: some, 10: none }
output_format: json
output_schema:
  type: object
  required: [output, dir, repo, base, head, change, untracked, reason]
  properties:
    output: { type: string }
    dir: { type: string }
    repo: { type: string }
    base: { type: string }
    head: { type: string }
    change: { type: string }
    untracked: { type: string }
    reason: { type: string }
limits: { timeout_min: 10 }
---
`review_scope.py`: the change is the working tree against `base` when `head`
is empty, else what `head` adds since its merge base with `base`, of the
repository `repo` names when set, else the one the run was launched in.
Either way it freezes a copy to review in: a fresh `keel-review-*` directory
under the system's temporary directory holding `code/` (the tree as the
change leaves it, no `.git`; the working tree without its caches, or the
files `head` names), `change.patch` (the diff against `base`, frozen when
the copy was made) and `untracked.txt` (the untracked files the change
includes) — a directory review-settle removes, so the repository and its
checkout are never touched. Prints `output`/`dir` (the copy), `repo` (the
repository the change is in, read-only), `base`, `head` ("" for the working
tree), `change`, `untracked`. Exit 10 `none` when there is no change; a git
failure (no repository, an unknown `base` or `head`, or a `repo` that is
not one) exits 2.
