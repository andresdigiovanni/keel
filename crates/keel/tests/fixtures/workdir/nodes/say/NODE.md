---
type: agent
inputs: {}
exits: [done]
output_schema:
  type: object
  required: [word]
  properties: { word: { type: string } }
---
Work in {{ run.workdir }}
