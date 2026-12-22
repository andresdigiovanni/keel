---
type: script
description: commits the worktree's change with the spec's planned messages
script: commit.py
exit_codes: { 0: done, 10: hook_failed }
output_format: json
output_schema:
  type: object
  required: [ok, committed, subjects]
  properties:
    ok: { type: boolean }
    committed: { type: integer }
    subjects: { type: array, items: { type: string } }
    subject: { type: string }
    reason: { type: string }
    error: { type: string }
    hook_output: { type: string }
    left_out: { type: array, items: { type: string } }
---
`commit.py`, in the worktree: one commit per spec task with its
planned subject and why, the why wrapped at 100 characters and, for a feat
or fix, ended with `Verified: <counts>` from verify's suite, then a
`Refs: <ref>` trailer when the run has a ref; hooks run (never
`--no-verify`). In a repository with a `.pre-commit-config.yaml` every
message first passes its `commit-msg` hooks, so a refusal commits nothing.
A hook, that check or `git add` that refuses exits 10 `hook_failed` and
parks the run. Untracked files the run's own commands wrote
(`generated.json`: a coverage database, a report) are not committed;
`left_out` lists them.

After a successful commit the repository's pre-push hooks run over the
branch's commits; `checks/pre-push.json` records them for the report, and
they never fail the step.
