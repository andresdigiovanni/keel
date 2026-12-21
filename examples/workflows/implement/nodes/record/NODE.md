---
type: script
description: appends approval answers and the implementer's decisions to decisions.md
inputs:
  steps: { type: string }
  iteration: { type: string, default: "0" }
script: record.py
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [recorded]
  properties:
    recorded: { type: integer }
---
`record.py`: for each step id in `steps` (space separated), at
`iteration`, appends an approval's `comment` and an agent's `decisions`
lines to `decisions.md` — where `verify` finds a `Test-Exempt: <reason>`
line and the implementer reads the approver's answers. A skipped step adds
nothing.
