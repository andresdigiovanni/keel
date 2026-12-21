---
type: script
description: whether the change touches Python outside the tests, and the copy mutmut runs in
inputs:
  base: { type: string, default: "HEAD" }
  head: { type: string, default: "" }
  repo: { type: string, default: "", description: "where the change is, when not the working tree: a repository path mutation-resolve picked" }
script: mutation_scope.py
exit_codes: { 0: some, 10: none }
output_format: json
output_schema:
  type: object
  required: [output, dir, repo, base, files, reason]
  properties:
    output: { type: string }
    dir: { type: string }
    repo: { type: string }
    base: { type: string }
    files: { type: array, items: { type: string } }
    reason: { type: string }
limits: { timeout_min: 10 }
---
`mutation_scope.py`: the `.py` files outside the tests that the change adds or alters
(the working tree against `base`, or `head` against its merge base with it).
None exits 10 `none`. Otherwise it copies the code to `code` in a fresh
`mutation-*` temporary directory (no `.git` or `.venv`), the run's
`output`, which mutation-settle removes. A git failure exits 2.
