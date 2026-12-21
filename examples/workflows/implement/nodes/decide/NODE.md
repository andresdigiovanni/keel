---
type: approval
description: the person answers a question the implementer cannot settle
inputs:
  question: { type: string }
exits: [done]
---
The implementer stopped on a decision only you can make:

{{ inputs.question }}

Answer it in the comment (`keel approve {{ run.id }} -m "<answer>"`): it goes
to `decisions.md` and the implementer continues with it. When it asks to exempt
the change from the red proof and you agree, answer `Test-Exempt: <reason>`:
only a person's answer exempts a change.
