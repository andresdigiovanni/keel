---
type: script
description: the request to request.md, and the repository's facts, commands and branch to facts.json
inputs:
  request: { type: string }
  ref: { type: string, default: "" }
  branch: { type: string, default: "" }
  test_cmd: { type: string, default: "" }
  lint_cmd: { type: string, default: "" }
  setup_cmd: { type: string, default: "" }
script: prepare.py
exit_codes: { 0: done, 12: unsupported }
output_format: json
output_schema:
  type: object
  properties:
    root: { type: string }
    default_branch: { type: string }
    ref: { type: string }
    branch: { type: string }
    test_cmd: { type: string }
    lint_cmd: { type: string }
    setup_cmd: { type: string }
    reason: { type: string }
---
`prepare.py`: writes `request.md` — the `request` input, or the file it
names — and `facts.json`: the repository root, its default branch, the
`ref`, the branch (`branch`, else `keel/<slug of the ref and the request's
first line>`) and the test, lint and setup commands (each input that is set,
else detected for a uv project: `pytest`, `ruff` when the project uses it).
Exit 12 `unsupported`, with `reason`, for an empty request or a repository
without `pyproject.toml`.
