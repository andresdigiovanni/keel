---
type: agent
inputs:
  ticket: { type: string }
exits: [done, needs_decision]
output_schema:
  type: object
  properties: { word: { type: string } }
---
Say something about {{ inputs.ticket }} and submit.
