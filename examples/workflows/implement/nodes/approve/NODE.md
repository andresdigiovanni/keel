---
type: approval
description: the person signs off the spec and answers its open decisions
inputs:
  summary: { type: string }
  decisions: { type: string }
exits: [done, rejected]
---
The spec for this run is ready: {{ run.artifacts }}/spec.json (the request
is {{ run.artifacts }}/request.md).

{{ inputs.summary }}

Open decisions:
{{ inputs.decisions }}

- `done` builds it. Answer every open decision in the comment, by id
  (`-m "D1: <answer>; D2: <answer>"`); a decision you leave unanswered takes
  its recommendation. The comment goes to `decisions.md`, which the
  implementer follows; `Test-Exempt: <reason>` on a line of its own exempts
  the change from the red proof.
- `rejected` ends the run and removes the worktree; say why with `-m`.
