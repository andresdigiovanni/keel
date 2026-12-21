---
type: script
description: joins the iteration's checks and verdicts into feedback.md and decides whether to go again
inputs:
  iteration: { type: string, default: "0" }
script: settle.py
exit_codes: { 0: done, 10: again }
output_format: json
output_schema:
  type: object
  required: [ok, failing, blocking]
  properties:
    ok: { type: boolean }
    checks: { type: array, items: { type: string } }
    failing: { type: array, items: { type: string } }
    blocking: { type: integer }
    confirmed: { type: array }
    unproven: { type: array }
    notes: { type: array, items: { type: string } }
---
`settle.py`: every `checks/*.json`, the review verdicts of this
iteration and the PBT audit into `feedback.md`, which the implementer reads
on the next iteration. Exit 0 `done` when every check passes and nothing
blocks, 10 `again` otherwise.
