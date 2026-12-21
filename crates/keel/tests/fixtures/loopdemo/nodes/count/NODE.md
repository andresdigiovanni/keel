---
type: script
script: run.sh
description: count echo
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [n]
  properties: { n: { type: integer } }
---
