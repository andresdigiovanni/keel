---
type: script
script: run.sh
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [dir]
  properties: { dir: { type: string } }
---
