---
type: agent
description: implements the spec in the worktree, test first, and leaves the change uncommitted
tools: [read, grep, find, ls, bash, edit, write]
ask: true
inputs:
  question: { type: string, default: "" }
  answer: { type: string, default: "" }
exits: [done, needs_decision, blocked]
output_schema:
  type: object
  required: [summary, decisions, question, requirement_tests]
  properties:
    summary: { type: string }
    decisions: { type: array, items: { type: string } }
    question: { type: string }
    requirement_tests:
      type: object
      additionalProperties: { type: array, items: { type: string } }
limits: { timeout_min: 60, cost_usd: 12 }
---
{% if inputs.question %}You stopped on this question:

{{ inputs.question }}

The person answered (it is also recorded in {{ run.artifacts }}/decisions.md):

{{ inputs.answer }}

Continue the work with that answer, then submit as described below.

{% elif loop.iteration > 1 %}Iteration {{ loop.iteration }}. The last iteration did not pass. Before
anything else read {{ run.artifacts }}/feedback.md — every check that failed
(a `mutation` check names each surviving mutant a test must kill, with the
test that kills it), and every confirmed review or property-based (`pbt`)
finding, with where it is and what fixes it. Fix exactly what it names, then submit again as
described below. A confirmed bug gets a regression test that fails without
the fix; for a `pbt` finding that test is an example-based one, with the
finding's input, written in this worktree (the audit's own Hypothesis tests
stayed in its copy and are not part of the change).

{% endif %}{% include "shared/rules.md" %}

Implement the spec in {{ run.artifacts }}/spec.json in the current working
directory ({{ run.workdir }}), a git worktree on this run's branch.

Read first, in {{ run.artifacts }}: `spec.json` (requirements, cases, tasks,
surfaces), `request.md` (what was asked), `decisions.md` when it exists (a
person's answers to the spec's decisions; they override its
recommendations), `facts.json` (`test_cmd`, `lint_cmd`, and `rules`: the
repository's own instructions for agents and contributors the change is
held to — read each one before writing code).

How to work:

- Follow the testing rules below, with one exception: a test already red before the change (the
  run's baseline) may stay red. The run reruns your changed test files at the base commit and
  needs one to fail by an assertion, or to fail importing a name of the spec's `surfaces` the
  base lacks.
- Do the spec's tasks in order and touch only the files they list: no
  public function or class beyond the spec's `surfaces`, no existing test
  deleted, skipped or loosened, and no more lines than `forecast_lines`
  by far.
- Run the lint command of `facts.json` before you submit; it must pass.
- Do not commit, stage, stash, reset, switch branches or push: leave the
  change uncommitted in the worktree. The run commits it after its checks.
- Write nothing under {{ run.artifacts }}.

`decisions`: one line per choice you made that the spec did not settle,
and one per question you asked with `keel_ask` with the person's answer;
they go to the report.

When the spec leaves a choice only the requester can make and the work
cannot go on without it, ask it with `keel_ask`: the question with your
recommendation, the choices as `options`. The answer arrives as your next
message; continue the work with it.

{% include "shared/testing.md" %}

Only a person can exempt the change from the red proof. When a requirement
cannot be proven by a test that fails at the base (documentation,
configuration, a timeout mark), submit `needs_decision` asking for the
exemption: say why no failing test is possible. A person who agrees answers
`Test-Exempt: <reason>`; a `Test-Exempt:` line in your own `decisions` is
dropped.

`requirement_tests`: for every requirement id of the spec, the ids of the
tests that prove it (`tests/test_upload.py::test_retries_the_failed_upload`),
e.g.
`{"R1": ["tests/test_x.py::test_a"], "R2": []}`. List only the tests that
prove that requirement, never every test of the change; `[]` for a
requirement no test proves. The report prints this mapping per
requirement; give it on every submit, `{}` when nothing is built yet.

Submit:

- `done` when every task is implemented and its tests pass: `summary` says
  what changed for each requirement and which test proves it; `question`
  is "".
- `needs_decision` only to ask for the exemption from the red proof
  described above: `question` asks it and says why no failing test is
  possible. Leave what you built in place.
- `blocked` when the work cannot be done here (the spec contradicts the
  code, a tool or service is missing): `summary` says why; `question` is "".
