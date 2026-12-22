# keel workflow syntax reference

Every key keel accepts. Unknown keys are errors everywhere except inside JSON Schemas.

## Contents

- [Locations](#locations)
- [workflow.yaml](#workflowyaml)
- [Steps](#steps)
- [Inputs](#inputs)
- [Agent node](#agent-node)
- [Script node](#script-node)
- [Approval node](#approval-node)
- [Template context](#template-context)
- [foreach output](#foreach-output)
- [workflow](#workflow)
- [Validation messages](#validation-messages)

## Locations

| Path | Scope |
|---|---|
| `<project>/.keel/workflows/<wf>/` | Local; `<project>` is the first directory walking up from the current one that holds `.keel/` |
| `$KEEL_HOME/workflows/<wf>/` (default `~/.keel/workflows/<wf>/`) | Global; a local workflow of the same name replaces it wholesale |
| `<wf>/workflow.yaml` | The graph |
| `<wf>/nodes/<node>/NODE.md` | A node; the folder name is the node name. `uses:` resolves only inside its own workflow's `nodes/` |
| `<wf>/nodes/<node>/<file>` | Files the node uses: a script, skills |

## workflow.yaml

```yaml
description: Ticket → spec → verified implementation   # optional
inputs:                                  # optional; see Inputs. Passed with keel run -i name=value
  ticket: { type: string }
defaults:                                # optional; for steps that leave these unset
  model: anthropic/claude-sonnet-4-5     # pi model pattern
  thinking: medium                       # off|minimal|low|medium|high|xhigh|max
  ask: true                              # agents may ask the person (keel_ask); a node's own `ask` wins
  limits: { timeout_min: 30, max_attempts: 2, cost_usd: 5 }
limits:                                  # optional; for the whole run
  cost_usd: 30                           # default 30; crossing it launches nothing more: what is running ends, then the run parks
  concurrency: 4                         # default 4; steps running at once
workdir: "{{ steps.workspace.output.dir }}"   # optional; see below
result: settle                           # optional; the step a `workflow:` caller takes its exit
                                         #   and output from — see the workflow section. Without it,
                                         #   the workflow cannot be called
steps: [ … ]                             # required
```

**`workdir`**: a template over top-level steps' outputs. The steps it names, and the steps they depend on, run in the launch directory; every other step runs in the rendered directory (a relative path resolves from the launch directory) and must depend, directly or transitively, on the steps it names. Rendered empty or not an existing directory: the step exits `failed`, with no fallback. A loop among the named steps takes its body with it.

## Steps

A step has exactly one of `uses`, `loop`, `foreach` or `workflow`.

```yaml
- id: implement                  # required; letters, digits, `-` and `_` only; unique across the whole workflow, bodies included
  uses: implement                # node name, i.e. folder under nodes/
  needs: [spec]                  # optional; ids in the same scope (top level, or the same body)
  when: steps.spec.exit == 'done'   # optional expression; default: every need exited done
  with:                          # inputs of the node; keys must be node inputs
    spec_path: "{{ steps.spec.output.path }}"
    retries: 3                   # non-string literals keep their type
    paths: ["{{ steps.spec.output.path }}"]   # strings inside lists and objects are templates too
  session: continue              # optional; agent steps directly inside a loop only
  model: anthropic/claude-opus-4-5   # optional override; agent steps only
  thinking: high                 # optional override; agent steps only
  workdir: "{{ steps.copy.output.dir }}"   # optional; steps with uses or workflow — see below
  limits: { timeout_min: 60 }    # optional; a field the node's frontmatter sets wins over it
```

`model` and `thinking` live only in `workflow.yaml`: step > workflow `defaults`. Each `limits` field: node frontmatter > step `limits` > workflow `defaults` > built-in default (`timeout_min: 30`, `max_attempts: 2`, no per-node cost cap). A step's `limits` therefore can neither raise nor lower a field its node sets; leave the field off the node when steps need different values.

**`workdir`**: a step with `uses` or `workflow` may set its own directory. The template renders like `with:` (same context), is trimmed and resolved against the launch directory, and must name an existing directory — otherwise the step exits `failed` (`… rendered empty`, `… directory <d> does not exist`), like the workflow `workdir`. It replaces the workflow `workdir` for that step, which is also exempt from the rule that it must depend on the workflow `workdir`'s producers. Loop and foreach steps cannot set it: `steps.<id>.workdir: workdir is only valid on steps with uses or workflow`.

A `when` that fails to evaluate at run time (for example, it reads a field of a skipped step's `output`, which is null) fails the step: exit `failed`, with `output.error` naming `steps.<id>.when`, not a silent skip. While a step it reads has not ended yet, the step waits for it instead, and is skipped if nothing else can run first.

### loop

```yaml
- id: build
  needs: [spec]
  loop:
    max_iterations: 3            # default 3; at least 1
    until: steps.verify.exit == 'done'   # expression, evaluated after each iteration
    steps:                       # an acyclic sub-graph, run once per iteration
      - id: implement
        uses: implement
        session: continue
      - id: verify
        uses: cargo-test
        needs: [implement]
```

- Exits `done` when `until` holds, `exhausted` after `max_iterations`, and `failed`, with `output.error` naming `steps.<id>.loop.until`, when `until` fails to evaluate.
- Unhandled exits in the body are checked after each iteration, before `until`; exits of steps named in `until`, or consumed by a step of the body, count as handled. An unhandled exit, or an approval or a question waiting in the body, parks the run.
- A loop cannot hold another loop or a foreach.
- Body steps see `loop.iteration` (from 1) and `loop.previous.<id>.exit` / `.output` (the previous iteration; empty on iteration 1). `steps.<id>` of a body step is the current iteration inside the body and the last iteration outside it.

### foreach

```yaml
- id: tasks
  needs: [plan]
  foreach:
    items: steps.plan.output.tasks   # expression; must evaluate to a list
    concurrency: 2                   # optional sliding window over the list
    steps:                       # one copy of this sub-graph per element
      - id: implement
        uses: implement
        with: { task: "{{ foreach.item }}" }
```

- `items` is evaluated when the foreach starts. Not a list, or not evaluable: the foreach exits `failed` with `output.error` and runs nothing.
- Items run in parallel within `limits.concurrency`; writer agents still run one at a time. Optional `concurrency: <n>` (at least 1; `0` fails validation) is a sliding window over the list, in order: an item starts only while fewer than `n` earlier items are still unsettled.
- Body steps see `foreach.item` (the element as is) and `foreach.index` (from 0); `steps.<id>` of a body step is the same item's.
- Exit: `exhausted` if the budget stopped it with steps left; `failed` if some item left an unhandled exit; else `done` (an empty list included).
- Forbidden: a `loop`, `foreach`, approval, an agent that may ask (`ask: true`) or `session: continue` in the body; a foreach inside a loop; reading a body step from outside other than through `steps.<foreach>.output`.

### workflow

A step with `workflow:` runs another workflow as a linked run of its own. A parent/child example:

```yaml
# parent
steps:
  - id: review
    workflow: review              # another workflow's name; the project's
                                   #   .keel/workflows/ beats $KEEL_HOME/workflows/
    needs: [build]
    with: { branch: "{{ steps.build.output.branch }}" }   # the child's inputs
    workdir: "{{ steps.ws.output.dir }}"                   # optional: the child's launch directory
  - id: fix
    uses: fix
    needs: [review]
    when: steps.review.exit == 'changes'                   # exits of the child's result step
    with: { findings: "{{ steps.review.output.findings }}" }

# child: review/workflow.yaml
inputs:
  branch: { type: string }
result: settle                    # a top-level step, with uses or workflow
steps:
  - id: settle
    uses: settle                  # exits [done, changes], output_schema { findings: … }
```

- A workflow resolves by its **exact folder name** — `workflow: top` (or `keel run top`) with a folder named `Top` is `not found`, also on case-insensitive filesystems. A called name may use only letters, digits, `-` and `_`.
- `steps[].workflow: <string>` — the step key, exclusive with `uses`, `loop` and `foreach`. It admits `id`, `needs`, `when`, `with` and `workdir`. It does not admit `uses`, `loop`, `foreach`, `model`, `thinking`, `session` or `limits`.
- `result: <string>` — a new optional root key. It names a top-level step with `uses` or `workflow`; a workflow without `result` cannot be called.
- The child runs as a run of its own — its own `history/<run>/`, its own frozen copy, its own artifacts, launched in the step's directory — with id `<name>-<YYYYMMDD-HHMMSS>-<4 hex>`. `with:` renders the child's inputs plus its `default`s; a text value for a non-`string` input is read as JSON (the `-i` rule). `keel run` freezes the transitive closure of called workflows in `history/<run>/workflows/<name>/` and creates the child from that copy.
- Cost: while the parent advances it, the child runs with `min(its limits.cost_usd, what the parent has left)`; a command run on the child itself uses the child's own `limits.cost_usd`. The child's total cost is charged to the parent step when the step finishes. The child uses its own `limits.concurrency`. A `workflow:` step counts as a writer when the workflow it calls, or anything that one calls, has an agent with `write` or `edit`; only such a step holds the parent's writer turn while the child advances.
- A parked child parks the parent; `approve`/`reject`/`answer`/`resume` on a child that ends `succeeded` continues the parent in the same command, and the command returns the outermost run's exit code (`--format json`: the summary carries `parent`). A re-run step resumes the child it already has; only a step without one, or invalidated by `resume --from`, creates a new child.
- Inside a `foreach`, a `workflow:` step cannot wait on a person: `keel validate` rejects calling there a workflow with approvals or `ask: true` agents, and a child that still does not finish fails the step.

What the parent sees in `steps.<id>`:

| Child's final state | Step `exit` | Step `output` |
|---|---|---|
| `succeeded` and the `result` step finished | that step's exit, as is (`failed` and `exhausted` too, if the child handled them) | that step's output |
| `succeeded` and the `result` step exited `skipped` or did not run | `failed` | `{ "error": "run <id>: result step '<step>' did not run", "run_id": "<id>" }` |
| `aborted` | `failed` | `{ "error": "run <id> ended aborted", "run_id": "<id>" }` |
| `waiting_input` or `waiting_human` | no exit: the step waits (and parks the parent). In a `foreach`: `failed` with `{ "error": "run <id> stopped in <state>; a workflow step inside a foreach cannot wait", "run_id": "<id>" }` | — |
| Inputs do not match the child's schema at launch | `failed` | `{ "error": "<the child's input message>" }` |

For `keel validate`, a `workflow:` step's declared exits are those of the child's `result` step's node, and its sample output that node's. If the child's `result` is itself a `workflow:` step, the chain is followed.

## Inputs

Workflow and node `inputs` map a name to a JSON Schema plus an optional `default`:

```yaml
inputs:
  spec_path: { type: string }                 # required: no default
  feedback: { type: string, default: "" }     # optional
  options: { type: object, properties: { dry: { type: boolean } } }
  ticket: { type: string, description: the ticket to implement }
```

- A workflow input's `description` (a JSON Schema keyword) is what `keel workflows <name>` shows beside it: write there what a comment above the input would say.
- Workflow inputs must declare `type`: `string`, `integer`, `number`, `boolean`, `object` or `array`. `-i` values arrive as strings, so prefer `string` for anything passed on the command line.
- Every node input without a `default` must appear in the step's `with:`; every `with:` key must be a node input.
- A `with:` value must satisfy the input's schema: `keel validate` checks literals, and what a template gives is checked when the step starts (exit `failed`, `output.error` naming `steps.<id>.with.<input>`). Text for an input that is not `string` is read as JSON; a lone `"{{ expression }}"` passes the value itself.
- `with:`, `workdir:` and `foreach.items` may read only steps that have ended by then: those the step's `needs` lead to, directly or not, or those of the loop or foreach around it.
- A node body sees the node's own inputs only: the `with:` values plus the defaults of the missing ones.

## Agent node

```markdown
---
type: agent
description: Implements the spec             # optional
inputs:
  spec_path: { type: string }
ask: true                                # optional; the agent gets keel_ask (defaults.ask when unset)
tools: [read, grep, find, ls, edit, write, bash]   # default [read, grep, find, ls]; [] = keel_submit only (plus keel_ask with ask; the mcp: tools, codemode and tool_search with mcp)
skills: [skills/rust]                        # optional; relative to NODE.md, ~/ against $HOME, or absolute
mcp:                                         # optional; pi's servers by name, with allowed tools
  tracker: [getIssue, listIssueComments]
  codegraph: ["*"]                           # * matches any run of characters
context_files: true                          # default true: load AGENTS.md/CLAUDE.md of the working directory
exits: [done, needs_decision]                # default [done]
output_schema:                               # default { type: object }
  type: object
  required: [summary]
  properties: { summary: { type: string } }
limits: { timeout_min: 30, max_attempts: 2, cost_usd: 5 }
---
Prompt body: a template over inputs, run, loop, foreach. `{% include "file" %}` loads
`<workflow folder>/file` and renders it with the body's own context; the name
cannot leave the workflow folder.
```

- The agent ends by calling `keel_submit({ exit, output })`; pi validates it against `exits` and `output_schema` and lets the model correct itself, and keel validates again.
- Ending without a valid submit is a failed attempt: keel continues the same session with the error. Out of `max_attempts` or a crossed cost limit: `exhausted`. A timeout also ends `exhausted` — unless the agent had already submitted a valid result (that result is the outcome) or, on a node with `ask: true`, had written a question (the step waits for the answer).
- With `ask: true` (or `defaults.ask: true`), the agent also gets `keel_ask({ question, options? })`: it asks the person a question at any point of its task. The attempt ends on the question — a second `keel_ask` in the same attempt is not sent, and every further tool call is blocked — and the answer relaunches the step in the same pi session (`The person answered your question: …`), not as a retry attempt and not using up a loop iteration. On a TTY the question is asked in the moment; without one the run parks in `waiting_input` until `keel answer`. The cost of every segment (before and after a question) counts toward the node's and the run's `limits.cost_usd`; while a writer agent (`write`/`edit`) waits for an answer, no other writer starts. A valid `keel_submit` wins over a question. An agent that may ask cannot run inside a `foreach`.
- `mcp:` names a server of pi's user config (`$PI_CODING_AGENT_DIR/mcp.json` when that variable is set and non-empty, else `~/.pi/agent/mcp.json`; a key of its `mcpServers`) and lists the tools the node may call on it, as patterns the server names its tools (`getIssue`; `*` matches any run of characters, nothing else is special). `keel validate` reports a server the config lacks and a server listing no tools. The list is enforced on **every** tool call — MCP calls made from codemode scripts included — so a call outside it is blocked with `keel: tool '<name>' is not allowed in this node`. Nodes with `mcp:` also get pi's `tool_search` and `codemode` (both join the gate's allowlist): the agent finds a server's tools with `tool_search` and calls them as `mcp__<server>__<tool>`, directly or from a `codemode` script. In that name, and when matching the patterns, every character other than ASCII letters, digits and `_` becomes `_`, so a blocked call reads `keel: tool 'mcp__<server>__<tool>' is not allowed in this node`. Nodes without `mcp:` get no MCP tools, `tool_search` or `codemode`, behind the same gate. `keel_submit` is always present; do not list it.

## Script node

```markdown
---
type: script
description: Runs the workspace tests        # optional
inputs:
  package: { type: string, default: "" }
script: run.sh                               # required; a file inside this folder
exit_codes: { 0: done, 101: tests_failed }   # default { 0: done }; unmapped codes → failed
output_format: text                          # text (default) → { stdout, stderr }; json → stdout parsed
output_schema: { type: object }              # required when output_format: json
limits: { timeout_min: 10 }
---
Free documentation; keel ignores the body.
```

- Runs with its shebang, or with `sh` without one, in the step's working directory.
- Environment: `KEEL_INPUT_<NAME>` per input (name uppercased, every non-alphanumeric character turned into `_`; non-string values as JSON; two inputs that map to the same variable are a validation error), plus `KEEL_RUN_ID`, `KEEL_ARTIFACTS`, `KEEL_WORKDIR`.
- An input too big for an environment variable (over 128 KiB on Linux) fails the step, with `output.error` naming it: write the text to a file under `run.artifacts` and pass its path. An agent's prompt has no such limit.
- `script` takes no templates and no path outside the node folder.

## Approval node

```markdown
---
type: approval
description: Spec sign-off                   # optional
inputs:
  spec_path: { type: string }
exits: [done, rework, out_of_scope]          # default [done, rejected]
---
Review the spec at {{ inputs.spec_path }} before implementation starts.
```

- The body is the message the person sees. Output: `{ comment: string | null }` from `-m`.
- The body may `{% include "file" %}`: `<workflow folder>/file`, rendered
  with the body's own context, never outside the workflow folder.
- Not allowed inside a foreach; no `model`, `thinking` or `limits`.

## Template context

| Name | Value |
|---|---|
| `inputs.<name>` | Workflow inputs in `with`/`when`/`until`/`items`/`workdir`; the node's inputs in a node body |
| `run.id`, `run.artifacts` | Run id; the run's artifacts directory, outside the working tree |
| `run.workdir` | In `with:` and node bodies, the step's directory; in `when`, `until`, `workdir`, the launch directory |
| `steps.<id>.exit` | A finished step's exit |
| `steps.<id>.output.<field>` | Its output; a script with `output_format: text` has `stdout`, `stderr`; an approval has `comment` |
| `loop.iteration`, `loop.previous.<id>` | Inside a loop |
| `foreach.item`, `foreach.index` | Inside a foreach |

Hyphenated ids: `steps['approve-spec'].exit`. No filters or tests are registered. Agent and
approval bodies may `{% include %}` (see above); `with:`, `when:`, `until:`, `foreach.items`
and `workdir:` may not.

## foreach output

`steps.<foreach>.output` is a list in item order:

```json
[ { "item": "add login", "steps": { "implement": { "exit": "done", "output": { "summary": "…" } },
                                     "check": { "exit": "tests_failed", "output": { "stdout": "…", "stderr": "" } } } } ]
```

Skipped body steps carry `output: null`.

## Validation messages

Common `keel validate` issues and their fix:

| Message | Fix |
|---|---|
| `uses references unknown node '<n>'` | Create `nodes/<n>/NODE.md`, or fix the name |
| `step '<id>' must have exactly one of uses, loop, foreach or workflow` | Keep one |
| `workflow name '<n>' must use only letters, digits, '-' and '_'` | The name becomes a folder path; rename it |
| `workflow '<n>' not found` | Create the workflow folder, or fix the name (exact folder name; `top` does not find `Top`) |
| `workflow '<n>' failed to load: <error>` | Fix the issue the loader names in that workflow |
| `workflow call cycle: '<a>' -> '<b>' -> '<a>'` (a self-call: `'<a>' -> '<a>'`) | Break the cycle: a workflow cannot call itself, directly or through others |
| `workflow '<n>' declares no result step; it cannot be called` | Add `result: <step>` to its `workflow.yaml` |
| `workflow '<n>' may wait on a person (approval or ask: true); it cannot run inside a foreach` | Move the `workflow:` step out of the foreach, or the approval/`ask: true` out of the callee |
| `model override '<m>' has no effect on a workflow step` / `thinking override has no effect on a workflow step` / `limits have no effect on a workflow step` | Remove the override — the child's own settings apply |
| `unknown input '<k>' for workflow <n>` / `missing input '<k>' for workflow <n>` | Align the step's `with:` with the callee's `inputs` |
| `result references unknown step '<id>'` | `result` names a top-level step of the same workflow |
| `result must name a top-level step; '<id>' is inside a loop or foreach` | Point `result` at a top-level step |
| `result must name a step with uses or workflow; '<id>' is a loop or foreach` | Point `result` at a `uses` or `workflow` step |
| `cycle in needs: …` / `needs references unknown step '<s>'` | `needs` only names steps of the same scope, without cycles |
| `missing input '<i>' for node <n>` / `unknown input '<i>' for node <n>` | Align `with:` with the node's `inputs` |
| `step '<a>' may not have ended when '<b>' starts: add '<a>' to the needs of '<b>'` | Add it: without the dependency both may run at once |
| `invalid JSON Schema …` / `the default does not match the schema: …` | Fix the `output_schema` or the input's declaration |
| `… (input '<i>' of node <n>)` | The literal in `with:` does not match the input's schema |
| `unknown tool '<t>' (…)` | Use pi's built-in tool names; MCP tools go under `mcp:`, questions under `ask: true` |
| `skill not found: …` / `skill '<s>' is outside the workflow folder; …` | Fix `skills:`: a run works on a copy of the workflow folder |
| `exits must not be empty` / `duplicate exit '<e>'` | Declare at least one exit, each once |
| `must be at least 1` / `must be 0 or more` | Fix the value under `limits:` |
| `… undefined value …` / `unknown filter` / `unknown test` | The template reads a field no schema declares, or uses a filter or test (none exist) |
| `step '<b>' runs inside foreach '<f>': read it through steps.<f>.output` | Read body steps through the foreach's output |
| `agents that may ask (ask: true) cannot run inside a foreach` | Take `ask: true` off the node, or move the step out of the foreach |
| `session: continue is only valid inside a loop` / `… on agent steps` | Remove it, or move the step |
| `loop cannot be nested inside another loop` / `foreach cannot be nested inside a loop or another foreach` | Flatten: run the inner loop as a top-level loop that `needs` the outer one, or fold its steps into the outer body |
| `model override '<m>' has no effect on a script step` | Remove the override |
| `'<e>' is reserved by the runtime` | Rename the exit |
| `keel_submit is always included; remove it from tools` | Remove it |
| `output_format: json requires output_schema` | Add the schema |
| `script file not found: …` / `script must be a file inside the node folder` | Fix `script:` |
| `step '<s>' can start before '<p>', which sets workdir: …` | Add `<p>` to its `needs`, directly or transitively |
| `workdir is only valid on steps with uses or workflow` | Move `workdir:` off the loop/foreach step, or set it on the workflow |
| `unknown model '<m>' (not in pi --list-models)` | Use a model `pi --list-models` lists |
