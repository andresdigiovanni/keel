---
type: script
description: removes the run's worktree when the run ends without building
inputs:
  dir: { type: string }
  reason: { type: string }
script: discard.py
exit_codes: { 0: done, 10: kept }
output_format: json
output_schema:
  type: object
  required: [removed, dir, reason]
  properties:
    removed: { type: boolean }
    dir: { type: string }
    reason: { type: string }
    error: { type: string }
---
`discard.py`: `git worktree remove <dir>` from the repository in
`facts.json`, never `--force`. A worktree holding uncommitted or untracked
work is kept (exit 10 `kept`, git's reason in `error`) and parks the run.
`reason` says why the run ended: an empty request, a repository it cannot
build, the approver's rejection, a request that asks for no change,
cannot be built, or is too big for one run.
An empty `dir` ends a run that has no worktree yet: nothing is removed.
