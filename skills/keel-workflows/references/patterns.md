# keel workflow patterns

Complete, validating workflows for the shapes most workflows are built from. Each file is shown under its path, relative to the workflow folder. Copy one and adapt it.

## Contents

- [Gate loop: implement until verified](#gate-loop-implement-until-verified)
- [Human routing: approval with its own exits](#human-routing-approval-with-its-own-exits)
- [Fan-out: one sub-graph per planned task](#fan-out-one-sub-graph-per-planned-task)
- [Isolated worktree with workdir](#isolated-worktree-with-workdir)
- [Called workflow beside an MCP node](#called-workflow-beside-an-mcp-node)

## Gate loop: implement until verified

The agent never grades its own work: a script checks it, a separate reviewer judges it, and the failure goes back to the implementer as input on the next iteration.

**`workflow.yaml`**

```yaml
description: Implement a ticket until the tests pass and a reviewer accepts it
inputs:
  ticket: { type: string }
defaults:
  model: anthropic/claude-sonnet-4-5
limits:
  cost_usd: 10
steps:
  - id: build
    loop:
      max_iterations: 3
      until: steps.verify.exit == 'done' and steps.review.exit == 'done'
      steps:
        - id: implement
          uses: implement
          session: continue
          with:
            ticket: "{{ inputs.ticket }}"
            feedback: >-
              {% if loop.iteration > 1 %}{% if loop.previous.verify.exit == 'tests_failed' %}{{ loop.previous.verify.output.stdout }}{% elif loop.previous.review.exit == 'changes_requested' %}{{ loop.previous.review.output.feedback }}{% endif %}{% endif %}
        - id: verify
          uses: cargo-test
          needs: [implement]
        - id: review
          uses: review
          needs: [verify]
          with: { ticket: "{{ inputs.ticket }}" }
```

**`nodes/implement/NODE.md`**

```markdown
---
type: agent
inputs:
  ticket: { type: string }
  feedback: { type: string, default: "" }
tools: [read, grep, find, ls, edit, write, bash]
exits: [done]
output_schema:
  type: object
  required: [summary]
  properties: { summary: { type: string } }
limits: { timeout_min: 45 }
---
{% if inputs.feedback %}The last attempt did not pass. Fix this, then submit again:

{{ inputs.feedback }}
{% else %}Implement this ticket in the current repository:

{{ inputs.ticket }}

Run the tests yourself before submitting. Submit `done` with a short summary of what changed.
{% endif %}
```

**`nodes/cargo-test/NODE.md`**

```markdown
---
type: script
script: run.sh
exit_codes: { 0: done, 101: tests_failed }
---
Runs the workspace tests; 101 is cargo's exit code for failing tests.
```

**`nodes/cargo-test/run.sh`**

```sh
#!/bin/sh
cargo test --workspace 2>&1
```

**`nodes/review/NODE.md`**

```markdown
---
type: agent
tools: [read, grep, find, ls, bash]
inputs:
  ticket: { type: string }
exits: [done, changes_requested]
output_schema:
  type: object
  required: [feedback]
  properties: { feedback: { type: string } }
---
Review the uncommitted changes (`git diff`) against this ticket:

{{ inputs.ticket }}

Submit `done` if they implement it correctly and nothing must change. Otherwise submit `changes_requested` with `feedback` listing each required change, one per line, with file and line. Put an empty string in `feedback` when you submit `done`.
```

Why it routes correctly: `verify` and `review` are named in `until`, so their non-`done` exits count as handled and the loop iterates. `review` has no `when`, so it runs only when `verify` exited `done`. After 3 iterations without both passing, `build` exits `exhausted`, which nothing consumes: the run parks for a person. `review` gets `bash` for `git diff` but no `edit` or `write`: it is told to judge, not fix, and it doesn't count as a writer for scheduling.

## Human routing: approval with its own exits

A person picks one of three exits, and the graph routes on each: implement, revise the spec first, or close the ticket.

**`workflow.yaml`**

```yaml
description: Triage a ticket, write a spec a person signs off, then implement it
inputs:
  ticket: { type: string }
defaults:
  model: anthropic/claude-sonnet-4-5
steps:
  - id: triage
    uses: triage
    model: anthropic/claude-haiku-4-5
    with: { ticket: "{{ inputs.ticket }}" }
  - id: spec
    uses: write-spec
    needs: [triage]
    when: steps.triage.exit == 'needs_spec'
    with: { ticket: "{{ inputs.ticket }}", out: "{{ run.artifacts }}/spec.md" }
  - id: gate
    uses: approve-spec
    needs: [spec]
    with: { spec_path: "{{ run.artifacts }}/spec.md" }
  - id: revise
    uses: write-spec
    needs: [gate]
    when: steps.gate.exit == 'rework'
    with:
      ticket: "{{ inputs.ticket }}"
      out: "{{ run.artifacts }}/spec.md"
      feedback: "{{ steps.gate.output.comment }}"
  - id: implement
    uses: implement
    needs: [triage, gate, revise]
    when: steps.triage.exit == 'trivial' or steps.gate.exit == 'done' or steps.revise.exit == 'done'
    with: { ticket: "{{ inputs.ticket }}" }
  - id: close
    uses: close
    needs: [gate]
    when: steps.gate.exit == 'out_of_scope'
    with: { reason: "{{ steps.gate.output.comment }}" }
```

**`nodes/triage/NODE.md`**

```markdown
---
type: agent
inputs:
  ticket: { type: string }
tools: []
exits: [trivial, needs_spec]
---
Classify this ticket. Submit `trivial` when a single, obvious code change resolves it; submit `needs_spec` when it involves a design choice, several components, or unclear requirements.

{{ inputs.ticket }}
```

**`nodes/write-spec/NODE.md`**

```markdown
---
type: agent
inputs:
  ticket: { type: string }
  out: { type: string }
  feedback: { type: string, default: "" }
tools: [read, grep, find, ls, write]
exits: [done]
---
{% if inputs.feedback %}The reviewer asked for changes to the spec at {{ inputs.out }}:

{{ inputs.feedback }}
{% else %}Write a spec for this ticket to {{ inputs.out }}: goal, behavior, edge cases, out of scope.

{{ inputs.ticket }}
{% endif %}
```

**`nodes/approve-spec/NODE.md`**

```markdown
---
type: approval
inputs:
  spec_path: { type: string }
exits: [done, rework, out_of_scope]
---
Review the spec at {{ inputs.spec_path }}.
done: implement it · rework: say what to change with -m · out_of_scope: say why with -m
```

**`nodes/implement/NODE.md`**

```markdown
---
type: agent
inputs:
  ticket: { type: string }
tools: [read, grep, find, ls, edit, write, bash]
---
Implement this ticket. When a spec was written, it is in the run's artifacts directory, {{ run.artifacts }}/spec.md.

{{ inputs.ticket }}
```

**`nodes/close/NODE.md`**

```markdown
---
type: script
script: run.sh
inputs:
  reason: { type: string }
---
Records why the ticket was closed.
```

**`nodes/close/run.sh`**

```sh
#!/bin/sh
set -eu
printf '%s\n' "$KEEL_INPUT_REASON" > "$KEEL_ARTIFACTS/closed.txt"
```

Why it routes correctly: every exit has a consumer. `trivial` and `needs_spec` are consumed by `implement` and `spec`; `done`, `rework` and `out_of_scope` by `implement`, `revise` and `close`. `gate` has no `when`, so it runs only when `spec` exited `done`; on the `trivial` path it is `skipped`, and so are `revise` and `close`. `implement` needs all three branches finished before it decides, and `or` stops at the first true operand. The same node, `write-spec`, backs two steps with different inputs.

Decide it with `keel approve <run> --exit rework -m "add the error cases"`. The comment reaches `revise` as `feedback`; without `-m` it is null, so ask for one in the approval message.

## Fan-out: one sub-graph per planned task

A planner splits the work; each task gets its own implement-and-check; a report step runs whatever happened.

**`workflow.yaml`**

```yaml
description: Plan a change into tasks, implement each, report the results
inputs:
  goal: { type: string }
defaults:
  model: anthropic/claude-sonnet-4-5
steps:
  - id: plan
    uses: plan
    with: { goal: "{{ inputs.goal }}" }
  - id: tasks
    needs: [plan]
    foreach:
      items: steps.plan.output.tasks
      steps:
        - id: implement
          uses: implement
          with: { task: "{{ foreach.item }}" }
        - id: check
          uses: check
          needs: [implement]
  - id: report
    uses: report
    needs: [tasks]
    when: steps.tasks.exit == 'done' or steps.tasks.exit == 'failed'
    with: { results: "{{ steps.tasks.output }}" }
```

**`nodes/plan/NODE.md`**

```markdown
---
type: agent
inputs:
  goal: { type: string }
output_schema:
  type: object
  required: [tasks]
  properties:
    tasks: { type: array, items: { type: string } }
---
Split this goal into independent tasks, each one sentence a developer can implement and test alone. Do not edit anything.

{{ inputs.goal }}
```

**`nodes/implement/NODE.md`**

```markdown
---
type: agent
inputs:
  task: { type: string }
tools: [read, grep, find, ls, edit, write, bash]
---
Implement this task, and only this task: {{ inputs.task }}
```

**`nodes/check/NODE.md`**

```markdown
---
type: script
script: run.sh
exit_codes: { 0: done, 1: check_failed }
---
Runs the project's checks.
```

**`nodes/check/run.sh`**

```sh
#!/bin/sh
make check
```

**`nodes/report/NODE.md`**

```markdown
---
type: agent
inputs:
  results: { type: string }
tools: []
output_schema:
  type: object
  required: [report]
  properties: { report: { type: string } }
---
Each entry below is one task with the exit and output of its steps. Write a short report: what was done, what failed and why.

{{ inputs.results }}
```

Why it routes correctly: a `check_failed` in one item is unhandled inside that item, so `tasks` exits `failed` instead of parking — and `report` consumes `failed`. The `implement` agents write, so they run one at a time even though items are parallel; the checks of finished items run alongside. `results` reaches `report` as JSON-like text, hence `type: string`.

## Isolated worktree with workdir

keel does not touch git. A script creates the worktree; `workdir` points every later step at it.

**`workflow.yaml`**

```yaml
description: Work on a branch in its own worktree
inputs:
  branch: { type: string }
  task: { type: string }
defaults:
  model: anthropic/claude-sonnet-4-5
workdir: "{{ steps.workspace.output.dir }}"
steps:
  - id: workspace
    uses: worktree
    with: { branch: "{{ inputs.branch }}" }
  - id: implement
    uses: implement
    needs: [workspace]
    with: { task: "{{ inputs.task }}" }
```

**`nodes/worktree/NODE.md`**

```markdown
---
type: script
script: run.sh
inputs:
  branch: { type: string }
output_format: json
output_schema:
  type: object
  required: [dir]
  properties: { dir: { type: string } }
---
Creates a git worktree for the branch next to the repository and prints its path.
```

**`nodes/worktree/run.sh`**

```sh
#!/bin/sh
set -eu
dir="$(git rev-parse --show-toplevel)/../wt-$KEEL_INPUT_BRANCH"
git worktree add -q -b "$KEEL_INPUT_BRANCH" "$dir" >&2
printf '{"dir":"%s"}\n' "$(cd "$dir" && pwd -P)"
```

**`nodes/implement/NODE.md`**

```markdown
---
type: agent
inputs:
  task: { type: string }
tools: [read, grep, find, ls, edit, write, bash]
---
You are in {{ run.workdir }}. {{ inputs.task }}
```

Why it works: `workspace` is named by `workdir`, so it runs in the launch directory; `implement` depends on it, so it runs in the worktree. A step that could start before `workspace` finishes fails validation. Removing the worktree is the workflow's job too: add a script step at the end if you want it gone. On `json` scripts, keep stdout for the JSON alone and send git's chatter to stderr.

## Called workflow beside an MCP node

An agent reads the issue through pi's `tracker` MCP server (your issue tracker's server, under whatever name pi's config gives it); the implementer loops until a separate, reusable `review-change` workflow accepts the change. Two workflows, so paths here are relative to `.keel/workflows/`. The `tracker` server must be a key of `mcpServers` in pi's `mcp.json`, or `keel validate` reports it.

**`implement-issue/workflow.yaml`**

```yaml
description: Read an issue, implement it, and loop until review-change accepts it
inputs:
  issue: { type: string }            # the tracker's key, e.g. PROJ-123
defaults:
  model: anthropic/claude-sonnet-4-5
limits:
  cost_usd: 15
steps:
  - id: read
    uses: read-issue
    model: anthropic/claude-haiku-4-5
    with: { issue: "{{ inputs.issue }}" }
  - id: build
    needs: [read]
    loop:
      max_iterations: 3
      until: steps.review.exit == 'done'
      steps:
        - id: implement
          uses: implement
          session: continue
          with:
            spec: "{{ steps.read.output.spec }}"
            feedback: >-
              {% if loop.iteration > 1 and loop.previous.review.exit == 'changes_requested' %}{{ loop.previous.review.output.feedback }}{% endif %}
        - id: review
          workflow: review-change
          needs: [implement]
          with: { spec: "{{ steps.read.output.spec }}" }
```

**`implement-issue/nodes/read-issue/NODE.md`**

```markdown
---
type: agent
inputs:
  issue: { type: string }
tools: []
mcp:
  tracker: [getIssue, listIssueComments]
exits: [done, unclear]
output_schema:
  type: object
  required: [spec]
  properties: { spec: { type: string } }
---
Read issue {{ inputs.issue }} and its comments with the tracker's tools (find them with `tool_search`). Submit `done` with `spec`: the goal, the expected behavior and the acceptance criteria, in your own words. Submit `unclear` when the issue does not say what should change, with `spec` naming what is missing.
```

**`implement-issue/nodes/implement/NODE.md`**

```markdown
---
type: agent
inputs:
  spec: { type: string }
  feedback: { type: string, default: "" }
tools: [read, grep, find, ls, edit, write, bash]
---
{% if inputs.feedback %}The review did not accept the change. Fix this, then submit again:

{{ inputs.feedback }}
{% else %}Implement this in the current repository:

{{ inputs.spec }}
{% endif %}
```

**`review-change/workflow.yaml`**

```yaml
description: Run the tests, then judge the uncommitted change against a spec
inputs:
  spec: { type: string }
defaults:
  model: anthropic/claude-sonnet-4-5
result: verdict
steps:
  - id: test
    uses: cargo-test
  - id: verdict
    uses: judge
    needs: [test]
    when: steps.test.exit == 'done' or steps.test.exit == 'tests_failed'
    with:
      spec: "{{ inputs.spec }}"
      tests: "{{ steps.test.output.stdout }}"
```

**`review-change/nodes/cargo-test/NODE.md`**

```markdown
---
type: script
script: run.sh
exit_codes: { 0: done, 101: tests_failed }
---
Runs the workspace tests; 101 is cargo's exit code for failing tests.
```

**`review-change/nodes/cargo-test/run.sh`**

```sh
#!/bin/sh
cargo test --workspace 2>&1
```

**`review-change/nodes/judge/NODE.md`**

```markdown
---
type: agent
inputs:
  spec: { type: string }
  tests: { type: string }
tools: [read, grep, find, ls, bash]
exits: [done, changes_requested]
output_schema:
  type: object
  required: [feedback]
  properties: { feedback: { type: string } }
---
Judge the uncommitted changes (`git diff`) against this spec:

{{ inputs.spec }}

The test run printed:

{{ inputs.tests }}

Submit `changes_requested` when a test failed or the change misses the spec, with `feedback` listing each required change, one per line, with file and line. Otherwise submit `done` with an empty `feedback`.
```

Why it routes correctly: `review` takes the exit and output of `review-change`'s `result` step, `verdict`, so the parent routes on `done` and `changes_requested` as if `judge` ran in place; both are handled because `review` is named in `until`. `review-change` has no `ask: true` and no approvals, so it can also be called from a `foreach`. The child runs as a run of its own, listed by `keel runs`; when its tests exit something other than `done` or `tests_failed`, `verdict` is skipped, the unhandled `failed` parks the child, and the child parks the parent — continue with `keel runs-show <child>` and `keel resume <child> --from test`. `read-issue` may call only the two tracker tools it lists, plus `tool_search` and `codemode`: the agent can still discover the server's other tools, but any other `mcp__tracker__…` call is blocked when made. With `tools: []` it cannot touch the files, and `unclear`, which nothing consumes, parks the run for a person. `review-change` has no agent with `write` or `edit`, so `review` does not hold the writer turn while it runs.
