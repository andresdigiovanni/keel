---
type: script
description: the committed branch against the target as it is now — behind, conflicts, the suite on the merge
script: freshness.py
exit_codes: { 0: done, 10: stale }
output_format: json
output_schema:
  type: object
  required: [ok, behind, conflicts, problems]
  properties:
    ok: { type: boolean }
    behind: { type: integer }
    conflicts: { type: array, items: { type: string } }
    problems: { type: array, items: { type: string } }
    detail: { type: object }
limits: { timeout_min: 30 }
---
`freshness.py`, in the worktree after `commit`: fetches
`origin/<default>` (or reads the local `<default>` without an origin),
counts the commits the branch lacks, and asks `git
merge-tree` whether merging conflicts. Behind and clean, the setup and test
commands run on the merge in a throwaway detached worktree; a red test
outside `baseline.json` is a problem. The branch is never touched. Writes
`checks/freshness.json`, which the report lists. Exit 10 `stale` with the
`problems`; the report runs either way.
