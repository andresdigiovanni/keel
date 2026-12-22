---
type: script
description: writes spec.json from the spec step's output and holds it to the request and the repository
inputs:
  iteration: { type: string, default: "0" }
script: spec_check.py
exit_codes: { 0: done, 10: invalid }
output_format: json
output_schema:
  type: object
  required: [errors, tasks]
  properties:
    errors: { type: array, items: { type: string } }
    tasks: { type: integer }
---
`spec_check.py`: reads `spec` at `iteration` from the run store, writes
`spec.json`, and checks it: schema, every quote in `request.md`, every
requirement served by a task, every listed path present unless created or a test, no
placeholder words, `forecast_lines` ≤ 400, every commit subject a
Conventional Commit (`type(scope): claim`). Exit 10 `invalid` with the `errors`.
