---
type: script
description: writes the pull request's description and report.md, the run's proof
script: report.py
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [report]
  properties:
    report: { type: string }
---
`report.py` first writes `description.md` — the first commit's subject
as the title, then Why, What changed, Deliberately left out (the spec's
follow-ups), How verified (each command with its result, the suite's
`N passed`), Refs (the run's `ref`, when given), Provenance (the run and the branch's commits) and Review
rounds (one line per build iteration). Then `report.md`: each requirement with the
tests the implement agent mapped
to it (`requirement_tests`; `tests: not mapped by the implementer` and the
change's tests listed once without one), every
check with its command and result, decisions and follow-ups, the branch
and the worktree. Prints `{report}`.
