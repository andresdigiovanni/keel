---
name: keel-workflows
description: Writes and changes keel workflows — the workflow.yaml graph (steps, needs, when, loop, foreach, workdir) and the agent, script and approval nodes under nodes/<name>/NODE.md — with their exits, output schemas, templates and limits, then checks them with keel validate and keel graph. Use when the user asks to create, design, extend, fix or review a keel workflow or node, asks how keel routes between steps, or a workflow fails validation or parks on an unhandled exit. For running and operating workflows, use keel.
---

# Authoring keel workflows

A keel workflow is a folder: `workflow.yaml` holds the graph, `nodes/<name>/NODE.md` each node. Inside a node, its agent decides how to work; between nodes, **code** decides what runs next, from the node's exit — a closed enum — and its schema-validated output. An agent never declares the workflow finished: the graph does.

Full field reference: [references/syntax.md](references/syntax.md). Complete workflows for common shapes (gate loop, human routing, fan-out, worktree, a called workflow beside an MCP node): [references/patterns.md](references/patterns.md).

## Process

Copy this checklist and tick it off:

```
- [ ] 1. Sketch the checkpoints: steps, and the exits each can leave
- [ ] 2. Write each node: contract in the frontmatter, prompt or script in the body
- [ ] 3. Write workflow.yaml: steps, needs, when, loops
- [ ] 4. Route every exit that is not `done` (or accept that it parks the run)
- [ ] 5. keel validate <wf> — fix every issue, repeat until `ok`
- [ ] 6. keel graph <wf> — check waves and needs match the intent
- [ ] 7. Dry-run cheap: script nodes first, a cheap model, a low limits.cost_usd
```

### 1. Sketch

Name the checkpoints a person would want — "spec approved", "tests green", "review passed" — not the agent's internal steps. Each checkpoint is a step. For each, list its exits: the outcomes the rest of the workflow treats differently (`done`, `tests_failed`, `needs_decision`). An exit nobody routes on differently is not an exit; put the detail in the output instead.

Pick the node type:

| The step… | Type |
|---|---|
| needs judgement, reading or writing | `agent` — body is the prompt |
| is deterministic: tests, lint, git, an API call | `script` — `run.sh` beside `NODE.md` |
| needs a person's decision | `approval` — body is the message |

Gates are not built in: a verifiable check is a `script` node whose exit code decides, inside a `loop` with the agent that does the work (see *patterns*).

### `ask: true` or an `approval` node?

Both put a person in the loop; they answer different questions:

- **`approval` is the author's checkpoint.** You know before running that a person must decide there, the graph routes on the decision, and the message is written in the node's body. Use it for sign-offs ("review the spec before implementation starts") — a point you want every run to stop at, whatever the agent thinks.
- **`ask: true` is the agent's escape hatch.** The agent asks only when its task turns out to need something only the person knows; the answer goes back to the same agent, which continues in its session, and the graph routes on nothing. Opt in per node (`ask: true` in the agent's frontmatter) or for the whole workflow (`defaults.ask: true`; the node's own `ask` wins).

Prefer `approval` when the decision changes **what runs next**; prefer `ask` when the agent just needs a missing fact or a choice to keep going. A workflow parked on a question waits in `waiting_input` until `keel answer`; while a writer agent (`write`/`edit`) waits, no other writer starts. An agent that may ask cannot run inside a `foreach`.

### 2–3. Write

```
.keel/workflows/<wf>/          # project-local; ~/.keel/workflows/<wf>/ for global
  workflow.yaml
  nodes/<node>/NODE.md         # the folder name is the node name; uses: <node>
  nodes/<node>/run.sh          # a script node's script
```

Minimal shape:

```yaml
# workflow.yaml
inputs:
  ticket: { type: string }
defaults:
  model: anthropic/claude-sonnet-4-5
steps:
  - id: implement
    uses: implement
    with: { ticket: "{{ inputs.ticket }}" }
  - id: test
    uses: cargo-test
    needs: [implement]
  - id: fix-report
    uses: report
    needs: [test]
    when: steps.test.exit == 'tests_failed'
    with: { log: "{{ steps.test.output.stdout }}" }
```

```markdown
---
type: agent
inputs:
  ticket: { type: string }
tools: [read, grep, find, ls, edit, write, bash]
exits: [done, needs_decision]
output_schema:
  type: object
  required: [summary]
  properties: { summary: { type: string } }
---
Implement {{ inputs.ticket }}. Submit `needs_decision` when the ticket leaves a choice only its author can make.
```

### 5–6. Check

`keel validate <wf>` reports `<file>:<field>: <message>` for every issue: unknown nodes, cycles, missing or unknown inputs, template references that the output schemas do not provide, exit literals a node does not declare, bad `workdir`, unknown models. Fix and rerun until it prints `ok`. Then `keel graph <wf>` and confirm what runs in parallel is meant to.

## Routing: the rules that decide what runs

1. A step becomes eligible when **all** its `needs` have finished.
2. With a `when`, it runs if the expression is true. **Without a `when`, it runs only if every need exited `done`.** Otherwise it is `skipped`, which in turn skips its own dependents that have no `when`.
3. An exit other than `done` or `skipped` that no dependent consumed — no dependent ran — is **unhandled**. Once nothing is running, an unhandled exit parks the run in `waiting_human`.
4. Inside a loop, exits of steps named in `until` count as handled.
5. Exits: whatever the node declares, plus the runtime's `failed`, `exhausted` and `skipped`, which any step can leave. An agent's default is `[done]`; a script's comes from `exit_codes` (default `{0: done}`, any other code `failed`); an approval's is `[done, rejected]` unless it declares its own.

So: for every non-`done` exit decide on purpose — route it with a `when` on some step, or let it park the run for a person. Parking is a fine outcome for "this needs a human"; it is a bug for "tests failed, retry".

To run a step after a branch whichever way it went, name both outcomes: `when: steps.spec.exit == 'done' or steps.triage.exit == 'trivial'`.

## Templates and expressions

minijinja, strict mode, with **no filters and no tests**: `| default`, `| tojson`, `| length`, `| upper`, `is defined` all fail validation. Available: attribute and index access, `==` `!=` `<` `>`, `and` `or` `not`, `in`, `~` (concatenation), literals, and in templates `{% if %}` / `{% for %}`.

| Where | Kind | Sees |
|---|---|---|
| `with:` values | template `"{{ … }}"` | `inputs` (workflow), `run`, `steps`, `loop`, `foreach` |
| `when:`, `loop.until`, `foreach.items` | bare expression, no braces | same; `run.workdir` is the launch directory |
| workflow `workdir:` | template | `inputs`, `run`, `steps` of top-level steps |
| step `workdir:` | template | same as `with:` |
| agent/approval body | template | the node's own `inputs`, `run`, `loop`, `foreach` — **not** `steps`, **not** workflow inputs |
| script | none | env vars `KEEL_INPUT_<NAME>`, `KEEL_RUN_ID`, `KEEL_ARTIFACTS`, `KEEL_WORKDIR` |

- Agent and approval bodies may `{% include "path/file.md" %}`: the name
  resolves against the workflow folder (the one holding `workflow.yaml`) and
  cannot leave it — a segment starting with `.` is refused. The included
  file renders with the body's own context. `with:`, `when:`, `until:` and
  `foreach.items` take no includes.

- Step ids with `-` need brackets: `steps['approve-spec'].exit`.
- Reading a field that does not exist is an error, never an empty string. Any output field another step reads must be in the producer's `output_schema.properties` (validate checks against them) **and** in `required` (otherwise a run where the agent omits it fails the reading step).
- A templated `with:` value always arrives as a **string**; a list or object renders as JSON-like text. Declare such node inputs `type: string`. Non-string YAML literals (`retries: 3`) keep their type.
- Values from agents reach scripts as environment variables, never as shell text: that is why scripts take no templates. Quote them in the script: `"$KEEL_INPUT_BRANCH"`.

## Gotchas

- **`model` and `thinking` live only in `workflow.yaml`: step > workflow `defaults`.** A `NODE.md` that sets them fails to load (unknown field). Every agent step needs a model from its step or `defaults`, so one node can run with different models in different steps. A `model`/`thinking` on a script or approval step is a validation error. Limits go the other way: a field the node's frontmatter sets wins over the step's `limits`, which win over `defaults` — so a step's `limits` can neither raise nor lower a limit its node fixes; leave that field off the node when steps need different values.
- **`loop.previous` is empty on iteration 1, and a skipped step's output is null.** Reading `loop.previous.verify.output.stdout` when there was no previous iteration, or when `verify` was skipped, fails the step at run time — validate does not catch it. Guard on the exit that produces the field: `{% if loop.iteration > 1 and loop.previous.verify.exit == 'tests_failed' %}{{ loop.previous.verify.output.stdout }}{% endif %}`.
- **`session: continue`** is valid only on agent steps directly inside a `loop`. From iteration 2 the agent keeps its pi session and receives the newly rendered body as its next message; write the body so it reads well as a follow-up (feedback first).
- **No nested loops:** a `loop` cannot contain another `loop` or a `foreach`.
- **`ask: true` is for facts and choices only the person knows.** The agent asks with `keel_ask` and continues in its session; the graph routes on nothing, so it is not a checkpoint — a decision that changes what runs next is an `approval` node (see above). Inside a `foreach` it is a validation error; asking is not a retry attempt, so keep `ask` off unattended workflows.
- **`foreach`** cannot contain a `loop`, another `foreach`, an approval, an agent that may ask (`ask: true`), or `session: continue`, and cannot sit inside a loop. Its body steps are invisible outside it: read them through `steps.<foreach>.output[i].steps.<id>`. Optional `concurrency: <n>` (at least 1) caps how many items run at once — a sliding window over the list in order, within `limits.concurrency`.
- **A step has exactly one of `uses`, `loop`, `foreach` or `workflow`.** Loop and foreach steps have no node of their own.
- **Split a workflow when a whole sub-flow is reused or self-contained, and call it with a `workflow:` step** — never with a script that launches `keel run` (keel cannot validate, cost or resume across that seam). The callee lives in its own folder, declares `result: <step>` (without it, it cannot be called), and runs as a linked run of its own: the caller's step takes the result step's exit and output, the call is validated for existence, `result` and cycles, and a parked child parks the parent and is continued with it. Inside a `foreach`, a `workflow:` step cannot wait on a person: `keel validate` rejects calling there a workflow with approvals or `ask: true` agents, and a child that still does not finish fails the step — split elsewhere or drop the wait. See the syntax reference's *workflow* section.
- **Agents with `write` or `edit` never run concurrently**, wherever the graph would allow it; read-only agents and scripts do (`bash` does not count as a writer). Up to `limits.concurrency` (default 4) steps run at once.
- **Tools are an allowlist, not a sandbox — and a gate on every call.** Default `[read, grep, find, ls]`; `[]` leaves only `keel_submit` (classify, route, summarise), plus `keel_ask` with `ask: true`, and with `mcp:` the server tools it allowlists plus `codemode`/`tool_search`. Never list `keel_submit`. `bash` can do anything the user can. Every tool call is checked against the node's allowlist at call time — MCP calls made from codemode scripts included — and one outside it is blocked with `keel: tool '<name>' is not allowed in this node`.
- **`mcp:` names pi's servers and lists their allowed tools.** Each key is a server of pi's user config (`$PI_CODING_AGENT_DIR/mcp.json` when that variable is set and non-empty, else `~/.pi/agent/mcp.json`, a key of its `mcpServers`), each value the tool patterns the node may call on it (`getIssue`; `*` matches any run of characters). `keel validate` reports a server the config lacks and a server listing no tools. Nodes with `mcp:` also get pi's `tool_search` and `codemode`: the agent finds a server's tools with `tool_search` and calls them as `mcp__<server>__<tool>`, directly or from a `codemode` script. In that name, and when matching the patterns, every character other than ASCII letters, digits and `_` becomes `_`, so a blocked call reads `keel: tool 'mcp__<server>__<tool>' is not allowed in this node`. Nodes without `mcp:` get no MCP tools, `tool_search` or `codemode`.
- **Agents start with a clean context**: only the node's `tools`, `skills` (relative to `NODE.md`, or `~/`-prefixed against `$HOME`, or absolute), `mcp` servers (pi's own, named and allowlisted per node) and, unless `context_files: false`, the working directory's `AGENTS.md`/`CLAUDE.md`. Everything else the agent needs goes in the prompt through `inputs`.
- **Artifacts go to `{{ run.artifacts }}`**, outside the working tree, so they don't pollute the diff. Pass the path on with `with:`.
- **A step can set its own `workdir:`** (steps with `uses` or `workflow`; for a `workflow:` step it is the child run's launch directory), rendered like `with:` and resolved against the launch directory; it replaces the workflow `workdir` for that step, which then need not depend on the workflow `workdir`'s producers. Rendered empty or a missing directory fails the step at run time.
- **keel does not touch git.** A workflow that wants a worktree creates it in a script step and points `workdir:` at its output (see *patterns*).
- **Reserved names:** a node may not declare the exits `failed`, `exhausted` or `skipped`. Only folders under `nodes/` holding a file named exactly `NODE.md` are nodes; anything else is ignored.
- A run uses a **frozen copy** of the workflow; editing the folder does not change runs already started.

## Writing good nodes

- **One responsibility per node**, so its exit means one thing. Split "implement and review" into two nodes: a producer never grades its own work.
- **Exits are decisions, outputs are data.** Exit `changes_requested` routes; `output.feedback` carries the details to whoever fixes them.
- **Prompt for the exit.** Tell the agent, in the body, when to submit each exit and what goes in each output field; it ends by calling `keel_submit({exit, output})`.
- **Smallest `tools` that do the job**, cheapest `model` that does it well: triage and classification with `tools: []` and a small model; implementation with the full set.
- **Set `limits`** on expensive nodes (`timeout_min`, `max_attempts`, `cost_usd`), and `limits.cost_usd` on the workflow for the whole run (default 30).
- **Script nodes fail loudly**: `set -eu`, map each meaningful exit code in `exit_codes`, emit JSON on stdout with `output_format: json` when later steps need fields rather than text.
