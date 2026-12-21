---
type: agent
description: turns the request into a spec — requirements quoted from it, tasks that serve them
inputs:
  errors: { type: string, default: "" }
tools: [read, grep, find, ls]
exits: [done, too_big, blocked]
output_schema:
  type: object
  required: [summary, requirements, surfaces, decisions, tasks, forecast_lines, dependencies, followups]
  additionalProperties: false
  properties:
    summary: { type: string }
    question: { type: string }
    requirements:
      type: array
      items:
        type: object
        required: [id, text, quote, cases]
        additionalProperties: false
        properties:
          id: { type: string }
          text: { type: string }
          quote: { type: string }
          cases:
            type: array
            items:
              type: object
              required: [case, expected]
              additionalProperties: false
              properties:
                case: { type: string }
                expected: { type: string }
    surfaces:
      type: array
      items:
        type: object
        required: [name, requirement]
        additionalProperties: false
        properties:
          name: { type: string }
          requirement: { type: string }
    decisions:
      type: array
      items:
        type: object
        required: [id, question, options, recommendation]
        additionalProperties: false
        properties:
          id: { type: string }
          question: { type: string }
          options: { type: array, items: { type: string } }
          recommendation: { type: string }
    tasks:
      type: array
      items:
        type: object
        required: [n, name, files, commit_subject, commit_why, requirements]
        additionalProperties: false
        properties:
          n: { type: integer }
          name: { type: string }
          files:
            type: array
            items:
              type: object
              required: [path, action]
              additionalProperties: false
              properties:
                path: { type: string }
                action: { type: string, enum: [create, modify, test, delete] }
          commit_subject: { type: string }
          commit_why: { type: string }
          requirements: { type: array, items: { type: string } }
    forecast_lines: { type: integer }
    dependencies:
      type: array
      items:
        type: object
        required: [name, decision]
        additionalProperties: false
        properties:
          name: { type: string }
          decision: { type: string }
    followups: { type: array, items: { type: string } }
limits: { timeout_min: 30, cost_usd: 6 }
---
{% if inputs.errors %}`spec-check` rejected the spec you submitted. Fix every error below, keep
what was right, and submit the whole spec again:

{{ inputs.errors }}

{% endif %}{% include "shared/rules.md" %}

Write the spec for one change to the repository in the current working
directory ({{ run.workdir }}), a fresh worktree of it. Do not modify
anything: you read, the implementer writes.

Read, in {{ run.artifacts }}:

- `request.md`: what is asked. It is the only source of requirements.
- `facts.json`: the repository's facts — test and lint commands, the
  `ref` of the request (empty when none was given) and `rules`: the
  repository's own instructions for agents and contributors (`AGENTS.md`,
  `CLAUDE.md`, `CONTRIBUTING.md`), which the change is held to; read each
  one listed.

Then read the code the request touches. Settle the facts; leave to the
person only what the request does not decide.

The spec, your output:

- `summary`: what the change is, in the request's terms.
- `requirements`: each thing the request asks for, `id` R1, R2…, `text` a
  sentence, `quote` the passage of `request.md` that asks for it, copied
  exactly, and `cases`: each situation the
  tests must cover with its `expected` observable result — the path that
  works, each way it fails, the boundaries. An expected result the request,
  the code or a convention of the repository does not fix is a decision,
  not a case you invent.
- `surfaces`: every public definition the change adds — a top-level
  function or class without a leading `_` — as `module.name` (the module is
  the path under `src/` or from the root, dotted: `pkg/util.py` →
  `pkg.util.name`), with the requirement it serves.
- `decisions`: what the request leaves open that a person must choose — id
  D1, D2…, the question, the options, your recommendation. None is fine.
  A risk you find in building the change as asked (it deletes or
  redeclares something it does not own, it breaks a caller, it fails on a
  state the code can be in) is a decision of its own, whose question names
  the risk and whose options differ on it — never a note inside another
  decision's recommendation.
- `tasks`: the work in order, each with `n`, `name`, `files` — every file
  it creates (`create`), changes (`modify`), tests (`test`; a new test
  file is `test` too) or removes (`delete`, a file that exists) — its
  `commit_subject`, `commit_why`, and the requirement ids it serves. List
  every file the change will touch, with one action across all the tasks
  that list it; every requirement is served by a task; each task that
  changes behavior lists the test file that proves it.
- `forecast_lines`: the changed lines you expect, tests included.
- `dependencies`: a new package the change needs, with the decision id
  that asks the person for it. None is the default.
- `followups`: related work you deliberately leave out.

Every commit subject is a Conventional Commit, and spec-check holds it:
`type(scope): claim` — a type of feat, fix, refactor, docs, test, chore,
build, ci, perf, style or revert, an optional lowercase `a-z0-9-` scope, an
optional `!` for a breaking change, and a lowercase claim of what is now
true; at most 100 characters, no period. Follow the repository's own scopes
and wording (read `git log`). `commit_why` says why the change is made; the
run appends the suite's counts and the `ref` itself.
Never write the words TBD, later, etc., appropriate or "handle edge cases": name the thing.

Which exit:

- `done` with no requirements and no tasks only when the request asks for
  no change at all — it describes the code as it is, or asks to keep it.
  The run then ends with nothing to build. Do not invent work.
- `blocked` when the request does ask for a change but it cannot be built
  as asked in this worktree: the files or code it names are not on this
  base, it contradicts the code, it needs access you do not have. Fill the
  spec as far as you got and put the reason, with the evidence, in
  `summary`. The run ends with that reason; never disguise this as a spec
  with no tasks.
- `too_big` when the change is more than one concern or more than 400
  changed lines: fill the spec as far as you got, put the reason in
  `summary`, and the split you recommend (each part a run of its own) in
  `followups`.
- `done` with the spec otherwise.
