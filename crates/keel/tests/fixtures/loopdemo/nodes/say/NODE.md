---
type: agent
inputs:
  ticket: { type: string }
exits: [done]
output_schema:
  type: object
  required: [word]
  properties: { word: { type: string } }
---
Say something about {{ inputs.ticket }} and submit.
