---
type: script
description: the change against the suite, the red proof, lint, hooks and the spec's scope
script: verify.py
exit_codes: { 0: done, 10: failing }
output_format: json
output_schema:
  type: object
  required: [ok, problems]
  properties:
    ok: { type: boolean }
    problems: { type: array, items: { type: string } }
    detail: { type: object }
limits: { timeout_min: 30 }
---
`verify.py`, in the worktree: the diff is not empty, the suite holds
against `baseline.json`, the new tests fail at the base commit with an
assertion (unless `decisions.md` holds `Test-Exempt: <reason>`), lint and
`pre-commit run --files` pass, and the change stays inside `spec.json`'s
scope. Writes `checks/verify.json`. Exit 10 `failing` with the `problems`.
