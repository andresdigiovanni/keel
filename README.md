# keel

> **Workflows for AI agents that you define, and that the agent can't declare finished.**

keel runs multi-step work with AI agents on your machine. You write the
workflow — its checkpoints — as a folder of YAML and Markdown; each step's
agent decides *how* to do its part, using [pi](https://github.com/earendil-works/pi)
as the harness. *What runs next* is decided by your workflow, from a closed
set of exits and a validated structured output: an agent never marks its
own work as done, your tests and your approvals do.

## What it does

- **Chains agents, scripts and people.** A step is an agent (with the tools
  you allow it), a script (your tests, your linters) or an approval that
  waits for you.
- **Routes on facts, not on the agent's word.** Each step ends with one exit
  from a list you declare (`done`, `tests_failed`, `needs_decision`…) and an
  output checked against a JSON Schema; later steps run or skip on them.
- **Loops until it's right.** Implement → test → fix, up to a limit; run a
  sub-workflow once per item of a list; call one workflow from another.
- **Keeps you in the loop.** Approvals pause the run until you decide;
  agents can ask you a question mid-task. On a terminal you answer on the
  spot; otherwise the run waits and you answer later.
- **Survives interruptions.** Every run is recorded; `keel resume` picks it
  up where it stopped, agents included.
- **Watches the budget.** Cost is tracked per step and per run, and a run
  stops launching work when it crosses its limit.
- **Stays local.** No daemon, no server, no cloud: a run advances while a
  `keel` command runs. keel never touches your model keys.

## Install

Requirements: macOS or Linux (x86_64 or aarch64), and
[pi](https://github.com/earendil-works/pi) 1.7.0 or later on your `PATH`,
with your model credentials set up (`pi auth login …`).

```sh
curl -fsSL https://raw.githubusercontent.com/andresdigiovanni/keel/main/install.sh | bash
```

The script downloads the release for your platform, verifies it against the
release's checksums and installs `~/.local/bin/keel` (make sure
`~/.local/bin` is on your `PATH`). It offers to install the
[Agent Skills](#agent-skills) for Claude Code and pi, and warns if pi is
missing or too old.

Options go after `bash -s --`, for example
`curl -fsSL …/install.sh | bash -s -- --version v0.1.0 --skills claude`:

| Option | Effect |
|---|---|
| `--version vX.Y.Z` | Install that release instead of the latest |
| `--bin-dir <dir>` | Install the binary there instead of `~/.local/bin` |
| `--skills claude`, `--skills pi` | Install the Agent Skills for that agent without asking (repeatable) |
| `--no-skills` | Neither install nor update the Agent Skills |

### Upgrade

Run the install script again. It replaces the binary and updates the Agent
Skills it installed before. Your workflows and run history are kept.

### Uninstall

```sh
rm ~/.local/bin/keel
rm -rf ~/.claude/skills/keel ~/.claude/skills/keel-workflows       # if you installed the Skills
rm -rf ~/.pi/agent/skills/keel ~/.pi/agent/skills/keel-workflows   # likewise, for pi
rm -rf ~/.keel   # only if you also want to delete your global workflows and run history
```

## Quick start

`keel init <name>` writes a small workflow — a script step and an agent step —
that you can run at once and edit. The one below does more.

A workflow is a folder. This one runs your tests and, while they fail, lets
an agent fix the code — at most three rounds. Create these four files in
your project:

```
.keel/workflows/fix-tests/
  workflow.yaml
  nodes/
    run-tests/NODE.md
    run-tests/run.sh
    fix/NODE.md
```

`.keel/workflows/fix-tests/workflow.yaml`:

```yaml
description: Run the tests and let an agent fix them until they pass
defaults:
  model: anthropic/claude-sonnet-5-5    # any model pi --list-models shows
inputs:
  command: { type: string, description: the test command, default: "make test" }
steps:
  - id: tests
    loop:
      max_iterations: 3
      until: steps.run.exit == 'done'
      steps:
        - id: run
          uses: run-tests
          with: { command: "{{ inputs.command }}" }
        - id: fix
          uses: fix
          needs: [run]
          when: steps.run.exit == 'failing'
          session: continue              # the agent keeps its session across rounds
          with: { log: "{{ steps.run.output.stdout }}" }
```

`.keel/workflows/fix-tests/nodes/run-tests/NODE.md`:

```markdown
---
type: script
inputs:
  command: { type: string }
script: run.sh
exit_codes: { 0: done, 1: failing }
---
Runs the test command; any failure exits 1.
```

`.keel/workflows/fix-tests/nodes/run-tests/run.sh`:

```sh
#!/bin/sh
sh -c "$KEEL_INPUT_COMMAND" 2>&1 || exit 1
```

`.keel/workflows/fix-tests/nodes/fix/NODE.md`:

```markdown
---
type: agent
inputs:
  log: { type: string }
tools: [read, grep, find, ls, edit, write, bash]
output_schema:
  type: object
  required: [summary]
  properties: { summary: { type: string } }
---
The tests fail. Find the cause and fix the code, not the tests.

{{ inputs.log }}
```

Then, from the project:

```sh
keel validate fix-tests                   # checks the graph, the nodes and the model
keel graph fix-tests                      # shows the steps in the order they can run
keel run fix-tests -i command="cargo test"
```

keel prints the steps as they run and, at the end, a summary: status,
duration, tokens, cost, and what to do next if the run is waiting for you.

Ready-made workflows for Python repositories — code review, property-based
testing, mutation testing, and a full spec → build → review pipeline — are
in [`examples/`](examples/README.md).

## Where workflows live

```
<project>/.keel/workflows/<name>/   # for one project (found walking up from the current folder)
~/.keel/workflows/<name>/           # for every project; a project workflow of the same name wins
~/.keel/history/<run-id>/           # every run: its events, outputs, artifacts and transcripts
```

`keel workflows` lists what you can run from the current folder, and
`keel workflows <name>` shows how to run one: its inputs, their defaults and
an example. Set `KEEL_HOME` to keep everything somewhere other than
`~/.keel`.

Steps run in the folder you launched `keel run` from — `cd` into the right
repository first. keel creates no branches or worktrees: a workflow that
wants one creates it in a step and points `workdir:` at it.

## Writing workflows

### Steps

`workflow.yaml` lists the steps. A step runs when every step in its `needs`
has finished and its `when` holds; without a `when`, every need must have
exited `done`, so a failure or a skip stops what depends on it.

```yaml
inputs:
  ticket: { type: string, description: the ticket to implement }
defaults:
  model: anthropic/claude-sonnet-5-5
  thinking: medium
limits:
  cost_usd: 10          # the run's budget (default 30)
steps:
  - id: triage
    uses: triage                      # a node: nodes/triage/NODE.md
    with: { ticket: "{{ inputs.ticket }}" }
  - id: spec
    uses: write-spec
    needs: [triage]
    when: steps.triage.exit == 'needs_spec'
    with: { ticket: "{{ inputs.ticket }}", out: "{{ run.artifacts }}/spec.md" }
  - id: approve
    uses: approve-spec
    needs: [spec]
    with: { spec: "{{ run.artifacts }}/spec.md" }
  - id: build
    uses: implement
    needs: [triage, approve]
    when: steps.triage.exit == 'trivial' or steps.approve.exit == 'done'
    model: anthropic/claude-opus-4-5  # per-step model and thinking
    thinking: high
```

Templates (`{{ … }}`) can read `inputs`, earlier steps' `exit` and `output`
(`steps.spec.output.path`), and `run.artifacts`, a folder per run for the
files steps hand to each other.

### Agent nodes

The frontmatter is the contract; the body is the prompt.

```markdown
---
type: agent
inputs:
  spec: { type: string }
tools: [read, grep, find, ls, edit, write, bash]   # default: read-only
exits: [done, needs_decision]                      # default: [done]
output_schema:
  type: object
  required: [summary]
  properties: { summary: { type: string } }
ask: true                                          # may ask you a question mid-task
mcp:                                               # pi's MCP servers, and the tools allowed on each
  tracker: [getIssue, "list*"]
limits: { timeout_min: 30, max_attempts: 2, cost_usd: 2 }
---
Implement the spec at `{{ inputs.spec }}`.
{% include "shared/rules.md" %}
```

The agent finishes by submitting one of its exits and an output that
matches the schema; anything else is a failed attempt, retried in the same
session up to `max_attempts`. A tool outside `tools:` or `mcp:` is blocked.
`{% include %}` pulls in a file from the workflow folder.

### Script nodes

```markdown
---
type: script
script: run.sh                       # a file next to NODE.md
exit_codes: { 0: done, 101: tests_failed }
output_format: json                  # optional: stdout parsed as the output
output_schema: { type: object }
---
```

Inputs arrive as environment variables (`KEEL_INPUT_<NAME>`), never pasted
into the shell, along with `KEEL_RUN_ID`, `KEEL_ARTIFACTS` and
`KEEL_WORKDIR`. For a large text (over 128 KiB on Linux), write a file under
`run.artifacts` and pass its path. An exit code not in `exit_codes` is `failed`.

### Approval nodes

```markdown
---
type: approval
inputs:
  spec: { type: string }
exits: [done, rework, out_of_scope]   # default: [done, rejected]
---
Review the spec at {{ inputs.spec }} before implementation starts.
```

The body is the message you see; the exit you pick routes the workflow like
any other.

### Loops, fan-out and sub-workflows

```yaml
  - id: build                          # repeat a sub-graph until a condition holds
    loop:
      max_iterations: 3
      until: steps.verify.exit == 'done'
      steps:
        - id: implement
          uses: implement
          session: continue
        - id: verify
          uses: run-tests
          needs: [implement]

  - id: tasks                          # one copy of a sub-graph per item of a list
    needs: [plan]
    foreach:
      items: steps.plan.output.tasks
      concurrency: 2
      steps:
        - id: do-task                  # step ids are unique across the whole workflow
          uses: implement
          with: { task: "{{ foreach.item }}" }

  - id: review                         # call another workflow as a run of its own
    workflow: review
    needs: [build]
    with: { branch: "{{ steps.implement.output.branch }}" }   # the loop's last round
```

A called workflow names the step whose exit and output it returns with
`result: <step>` in its `workflow.yaml`. Agents that write files never run at
the same time; read-only steps run in parallel.

The [`keel-workflows` Skill](skills/keel-workflows/SKILL.md) and its
[syntax reference](skills/keel-workflows/references/syntax.md) document
every key.

## Running workflows

| Command | What it does |
|---|---|
| `keel workflows [<name>]` | List the workflows you can run here, or show one's inputs and an example |
| `keel init <name>` | Create a small workflow to start from, in this project |
| `keel validate [<name>]` | Check a workflow (or all) before running it |
| `keel graph <name>` | Show the steps in the order they can run |
| `keel run <name> [-i key=value]…` | Run a workflow in the foreground; one `-i` per input |
| `keel approve <run> [step] [--exit <exit>] [-m <comment>]` | Approve a waiting step (or pick one of its exits) and continue |
| `keel reject <run> [step] [-m <comment>]` | Reject a waiting step and continue |
| `keel answer <run> [step] (-m <text> \| --option <n>)` | Answer an agent's question and continue |
| `keel resume <run> [--from <step>] [--cost-limit <usd>]` | Continue an interrupted or paused run; `--from` re-runs a step and what depends on it |
| `keel abort <run>` | Stop a run and its live processes |
| `keel runs [--all]` | List the runs started from this folder (`--all`: every run) |
| `keel runs-show <run>` | One run in detail: each step's exit, cost and duration, and what it waits for |
| `keel runs-clean [--older-than <days>] [--all] [--yes]` | List the runs that ended over 30 days ago; `--yes` deletes them |

`<run>` is a run's id, the start or end of it (`keel resume c506`), or `last`:
the newest run started from this folder.

**Inputs** go only as `-i key=value`. A required input you leave out is
asked for on a terminal.

**Waiting for you.** When a run reaches an approval or a question, keel asks
on the terminal right away. Without a terminal — or if you close the prompt —
the run pauses, exits with code 2 and prints the command that continues it
(`keel approve …`, `keel answer …`).

**Output.** Progress and the summary go to stderr; stdout carries only the
run's short result, so `keel run … > result.txt` saves just that.
`--verbose` adds a line for each tool an agent uses.

**Exit codes** of `run`, `resume`, `approve`, `reject` and `answer`: `0`
succeeded, `2` waiting for a person, `1` aborted or error.

### From scripts and other agents

`run`, `resume`, `approve`, `reject`, `answer`, `runs`, `runs-show` and
`workflows` take `--format json`: stdout is then a single JSON document,
and approvals and questions pause the run instead of prompting.

```json
{
  "run_id": "demo-20261210-101500-ab12",
  "workflow": "demo",
  "status": "waiting_input",
  "cost_usd": 0.42,
  "artifacts": "/Users/x/.keel/history/demo-20261210-101500-ab12/artifacts",
  "steps": {
    "triage": { "exit": "needs_spec", "iteration": 0, "attempts": 1, "cost_usd": 0.01, "output": { "summary": "…" } }
  },
  "awaiting": [
    { "step": "approve", "kind": "approval", "message": "Review the spec at …/spec.md before implementation starts.", "exits": ["done", "rejected"] }
  ]
}
```

## Agent Skills

keel ships two [Agent Skills](https://agentskills.io) that teach your coding
agent to work with it:

| Skill | Teaches |
|---|---|
| [`keel`](skills/keel/SKILL.md) | Running and operating workflows: commands, statuses, approvals, questions, resuming, inspecting runs |
| [`keel-workflows`](skills/keel-workflows/SKILL.md) | Writing workflows and nodes: routing, templates, common mistakes and tested patterns |

`install.sh --skills claude` (or `--skills pi`) installs them, and running
the script again keeps them up to date. You can also copy the two folders
into your agent's skills directory yourself.

## Development

This project follows the
[development standard](https://github.com/andresdigiovanni/development-standard):
conventional commits, and versions and a changelog generated from them. Run
`make setup` once after cloning to install the Git hooks, and `make help` to
list every task.

`make release` updates the version and the changelog, and pushes the commit
and its tag. The tag starts the workflow that publishes the binaries.

## License

[MIT](LICENSE)
