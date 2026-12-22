---
name: keel
description: Runs and operates keel, the local workflow engine for AI agents — starting runs with inputs, deciding parked approvals, answering agents' questions, resuming paused or interrupted runs, aborting, and inspecting runs, costs and transcripts, from a terminal or from another agent with --format json. Use when the user asks to run, resume, approve, reject, answer, abort, list or debug a keel workflow or run, mentions `keel run`/`keel resume`/`keel approve`/`keel answer`, or a run is waiting on a human. For writing or changing workflow.yaml and NODE.md files, use keel-workflows.
---

# Operating keel

keel runs a workflow — a DAG of steps in `workflow.yaml` whose nodes live in `nodes/<name>/NODE.md` — in the foreground. Agent nodes run on [pi](https://github.com/earendil-works/pi); between nodes, code routes on each step's exit. keel has no daemon: a run advances only while a `keel` command (`run`, `resume`, `approve`, `reject`, `answer`) is running.

## Before the first run

- `pi --version` must be ≥ 1.7.0, with credentials set up through `pi auth login`. keel never reads keys.
- keel finds workflows by name in `<project>/.keel/workflows/<name>/` (the first `.keel/` walking up from the current directory) and in `$KEEL_HOME/workflows/<name>/` (`~/.keel/` by default). A local workflow replaces a global one of the same name entirely.
- **The current directory is the run's working directory.** Every step runs where `keel run` was launched, and `keel resume` reuses that directory wherever it is called from. `cd` to the right repository first. keel creates no worktree or branch; a workflow that wants one makes it itself.

## Commands

| Command | Use it to |
|---|---|
| `keel workflows` | See which workflows a name can run from here, with their descriptions: `Global` (`$KEEL_HOME/workflows/`) then `Local` (the project's `.keel/workflows/`); a global one a local one replaces says `(shadowed by local)`, one keel cannot load says `(unreadable: <error>)` |
| `keel workflows <wf>` | See how to run one workflow: `Usage:` (`keel run <wf> -i <input>=<type>`, optional inputs in brackets), every input with its type, `required` or `default`, and its `description`, and an `Example:` |
| `keel init <wf>` | Create a small valid workflow (a script step, an agent step) in the project's `.keel/workflows/` to edit; refuses a name that exists |
| `keel validate [<wf>]` | Check one workflow, or every visible one: graph, node contracts, templates, exit literals, `workdir`, models against `pi --list-models`, and that called workflows exist, declare a result and form no cycle. Prints `ok`, or one `<file>:<field>: <message>` per issue and exits 1 |
| `keel graph <wf>` | See the steps by wave (steps sharing a number don't depend on each other), each with its kind, the needs and exits it enters on (`<- a=x \| b=y`), its own exits and its model |
| `keel run <wf> [-i key=value]…` | Validate, create the run, advance it in the foreground. Inputs go only as `-i key=value`: a `--key value` is refused. A required input left out is asked for on a TTY; with no TTY or `--format json` the run does not start and the error names every missing input, with the usage. stderr carries the header (`▶ <wf> · run <id> · budget <$usd>`, its step count, then the distinct agent models), a clocked line per step as it runs and the closing summary block (`✓ <status> · <dur> · <tokens> · <$cost> of <$limit>`, steps ok/retried/failed, slowest, costliest, what waits, how to continue, `report`/`artifacts`, `details`); stdout carries only the run's short result, and `--verbose` adds a line per tool an agent starts |
| `keel approve <run> [step] [--exit <e>] [-m <comment>]` | Decide a parked approval with `done`, or the declared exit `--exit` names, then keep advancing. `--verbose` adds a line per tool |
| `keel reject <run> [step] [-m <comment>]` | Same with `rejected` (the node must declare it, as the default exits do). `--verbose` adds a line per tool |
| `keel answer <run> [step] (-m <text> \| --option <n>)` | Answer a question an agent asked with `keel_ask`, then keep advancing. `--verbose` adds a line per tool |
| `keel resume <run> [--from <step>] [--cost-limit <usd>]` | Continue an interrupted or paused run; same header, progress and summary on stderr. `--verbose` adds a line per tool |
| `keel abort <run>` | Kill the run's live processes and mark it `aborted`, and abort its unfinished child runs |
| `keel runs [--all]` | List this folder's runs: id, workflow, status, started (local), duration, cost, total; `--all`: every run, with its launch dir |
| `keel runs-show <run>` | One run: header (workflow, started, duration, inputs, launch and run dir) and its steps drawn as `keel graph` draws them, with each step's exit, cost, tokens, duration and loop iterations / foreach items, plus what it waits for (an approval's message and the `keel approve` command, a question's text and options and the `keel answer` command) or why it stopped (a failed step's error tail and the `keel resume` command) |
| `keel runs-clean [--older-than <days>] [--all] [--yes]` | List this folder's runs that ended (`succeeded` or `aborted`) over 30 days ago; `--yes` deletes them with their outputs, artifacts and transcripts, for good. A run goes with its child runs, or not at all. Only add `--yes` when the person asked for the deletion |

`<run>` is the run's id, a unique start or end of it (4 characters or more), or `last`: the newest run launched from the current directory, child runs aside. From a script, pass the full id: another run may become `last`.

`approve`, `reject`, `answer` and `resume` on a child run (one a `workflow:`
step launched): when the child ends `succeeded`, its parent continues in the
same command and the command returns the outermost run's exit code; with
`--format json` the summary carries `parent`.

`[step]` is required only when more than one approval (or more than one
question) is parked. `-i` values stay strings for `type: string` inputs and are read as JSON for any other type (`-i n=5`, `-i flag=true`); each is checked against its input schema before the run is created, and an input the workflow does not declare is an error.

## Statuses and exit codes

`run`, `resume`, `approve`, `reject` and `answer` share exit codes:

| Code | Run status | Next move |
|---|---|---|
| `0` | `succeeded` | Read the outputs (*Inspecting a run*) |
| `2` | `waiting_input` | A person decides: `keel approve`/`keel reject` for an approval, `keel answer` for a question. It may be a child run that waits: an `awaiting[]` item with `kind: "workflow"` names it in `run_id` — decide or answer on that run, not the parent |
| `2` | `waiting_human` | A step left an exit nothing consumed, or the cost limit was crossed. The summary block's `stopped` line (`stopped` in JSON) says which, and `continue` the exact `keel resume`. Investigate first; for the cost limit, see *Resuming*. It may be a child run that waits: an `awaiting[]` item with `kind: "workflow"` names it in `run_id` — act on that run |
| `1` | `aborted`, or an error | Read stderr — the summary block names the failing step under `error` when a step failed; `keel: <error>` for a command error, validation issues listed first |

A run interrupted mid-flight (Ctrl-C, crash, closed terminal) is shown as `interrupted` by `runs` and `runs-show`; `keel resume <run>` continues it, first stopping any step process the interrupted keel left running. What an interrupted agent had spent counts in the run's cost from that resume (or abort) on.

## Approvals

- On a TTY, every command that continues the run (`run`, `resume`, `approve`, `reject`, `answer`) asks right away: `approve? [y/N] >` for the default exits, or a numbered list when the node declares its own. EOF parks the run.
- Without a TTY the approval parks the run at exit 2 and the summary block on stderr prints its message under `waiting` and, under `continue`, one command per exit the node declares; with `--format json` it parks and `awaiting[]` carries it.
- `--exit` must be one of the exits the node declares; otherwise keel fails before writing anything and lists the declared ones. `-m` lands in the step's output as `comment`, which later steps can read.

## Questions

An agent node with `ask: true` (or `defaults.ask: true`) gets `keel_ask`: it can ask the person running the workflow a question at any point of its task. Only the agent decides to ask; the workflow routes on nothing — the answer goes back to the agent and it continues its task in the same pi session.

- On a TTY, every command that continues the run — `keel run`, `resume`, `approve`, `reject` and `answer` — asks right away: the progress on stderr prints `<step> asks: <question>` with its options numbered, then the prompt writes only `answer > ` on stderr. A number picks that option; any other non-empty text is the answer; an empty line or an out-of-range number asks again; EOF parks the run.
- Without a TTY, the question parks the run at exit 2 and the summary block on stderr prints `continue    keel answer <run> [step] -m <text> | --option <n>`. With `--format json` the run parks the same way, and `awaiting[]` carries the question (`kind: "question"`, its `question` and `options`) instead of that line.
- `keel answer <run> [step] -m <text>` sends the text verbatim; `--option <n>` picks the n-th option the question offered (from 1), avoiding retyping it. Exactly one of the two. The step relaunches in the same pi session — it is not a retry attempt and does not use up a loop iteration — with `The person answered your question:` and the answer; the run then continues in the foreground like `resume`. Errors (nothing written): no questions waiting, several waiting without naming `step`, a `step` not asking, `--option` on a question without options, an out-of-range option.
- Asking is not an attempt: each relaunch gets its own `max_attempts` and `timeout_min`, and the cost of every segment (before and after a question) counts toward the step's and the run's `limits.cost_usd`.
- While a writer agent (`write`/`edit`) waits for an answer, no other writer starts — including loop or foreach steps whose body holds one — so the files it asked about do not change under it. Read-only steps keep running.
- Only one question per attempt: after `keel_ask`, every further tool call is blocked; the attempt ends on the question. If the agent submitted a valid result, that wins over the question. Not allowed inside a `foreach`.

## Resuming

- `keel resume <run>`: finished steps are not repeated. Script steps that were cut off restart from scratch; agent steps continue their pi session. A resume is not a retry attempt.
- `--from <step>` re-runs that step and everything downstream of it, reusing the saved outputs of the rest; its agents start new pi sessions. **Files are not rewound**: whatever the earlier attempt wrote in the working directory is still there.
- `waiting_human` on an unhandled exit needs `--from`: a plain `resume` re-evaluates the same state and parks again. Fix the cause first — edit the code under test, or raise the budget — then resume from the step that should run again.
- Cost limit hit: `keel resume <run> --cost-limit <usd>` advances the run under that higher limit (the run's own is `limits.cost_usd`, default 30 USD) and launches the steps the limit kept from starting. A step that itself ended `exhausted` against the limit stays finished: add `--from <step>` for it, or the run parks again.
- `--cost-limit` lasts for that one `resume`: it is not saved with the run. A later `approve`, `answer` or `resume` without it runs against `limits.cost_usd` again, and since the spend already exceeds it, the run launches nothing and parks in `waiting_human` again; continue it with `keel resume <run> --cost-limit <usd>` once more. `approve` and `answer` take no `--cost-limit`.
- Resume runs the **frozen copy** of the workflow saved at `run` time (`<run_dir>/workflow/`). Edits to the workflow folder after the run started do not apply to it; start a new run to use them.

## Driving keel from an agent or CI

Pass `--format json` to `run`, `resume`, `approve`, `reject`, `answer`, `runs`, `runs-show` and `workflows`:

- stdout carries exactly one JSON document; everything else, errors included, goes to stderr. Exit codes do not change.
- In text, the same split holds: the header, progress and summary block go to stderr; stdout carries only the run's short result — an agent that runs `keel run` in text reads the result on stdout and the status in the exit code.
- Approvals and questions never prompt; they park.
- Branch on the exit code, then on `status`; read `awaiting` to know which step waits: an approval (`kind: "approval"`) says which `exits` `--exit` accepts, a question (`kind: "question"`) carries its `question` and `options`.

```sh
keel run review-pr -i pr=123 --format json > run.json; code=$?
# code 2 and status waiting_input → show awaiting[].message to the person, then:
keel approve "$(jq -r .run_id run.json)" --exit rework -m "split the migration" --format json
# a question: show awaiting[].question (and .options), then:
keel answer "$(jq -r .run_id run.json)" --option 1 --format json
```

The object: `run_id`, `workflow`, `status`, `cost_usd`, `run_dir`, `artifacts`, `steps.<id>` (`exit`, `iteration`, `attempts`, `cost_usd`, `output` — a loop or foreach body step shows its last recorded iteration), and `awaiting[]` — approvals first, then questions: `{step, kind: "approval", message, exits}` and `{step, kind: "question", question, options}` (`options` is `[]` when the question offers none), then, while the run is parked (`waiting_input` or `waiting_human`), one `{step, kind: "workflow", run_id, status}` per open child run. A `workflow:` step's child is in `awaiting` whatever its state (`status` is `null` when it cannot be read; `interrupted` when no keel advances it); when the child is what waits, decide or answer on `awaiting[].run_id`, not on the parent. `runs --format json` prints this folder's runs (`--all`: every run) as `[{run_id, workflow, status, started_at, cost_usd, launch_dir, duration_ms}]`. `workflows --format json` prints `[{name, origin, description, path, shadowed}]`, local ones first (`origin`: `local` or `global`; `description` null when none; `error` added when keel cannot load it).

`stopped` is `null` unless a step of this run parked it in `waiting_human`: `{step, exit, cost_limit_usd}` — `exit` is `null` when the cost limit kept the step from starting, `cost_limit_usd` is `null` when the limit was not reached. `status` is `interrupted` for a run that was advancing when its keel died.

After a command run on a child run, the summary may carry `parent`: the parent's summary (itself with `parent`, when the chain goes further up), or `{run_id, error}` when the parent could not be continued. The exit code is that of the outermost run that advanced — 2 when the parent could not be continued — so on exit 2 with a top-level `status: succeeded`, the state to read is `parent.status` / `parent.error`.

Never answer an approval on the person's behalf: an approval exists to put a human decision in the loop. Relay `message` and the exits, and wait for their choice. A question is the agent asking the person: relay `question` and `options` and relay their answer back with `keel answer`.

## Inspecting a run

`keel runs-show <run>` draws the run. The run directory is `$KEEL_HOME/history/<run-id>/`:

| Path | Holds |
|---|---|
| `artifacts/` | Files steps wrote to `{{ run.artifacts }}` |
| `steps/<step>[.<n>]/output.json` | The step's validated output, or `{"error": …}` when it failed before launching. `.<n>` is the loop iteration or foreach item (from 1) |
| `steps/<step>[.<n>]/attempt-<k>.jsonl` | An agent attempt's pi event stream: the transcript |
| `steps/<step>[.<n>]/earlier-<e>-attempt-<k>.jsonl` | The transcripts of the step's earlier executions: interrupted, ended on a question, or replaced by `--from` |
| `steps/<step>[.<n>]/prompt.md` | The prompt of the agent's last attempt |
| `steps/<step>[.<n>]/attempt-<k>.out` / `.err` | A script attempt's stdout and stderr |
| `events.jsonl` | Append-only event log, the source of truth |
| `state.json` | State derived from the events |
| `workflow/` | The frozen copy `resume` runs |

These files are internal, not a contract: read them, never edit them. Use `--format json` for anything a program parses.

## Diagnosing

| Symptom | Look at |
|---|---|
| `keel run` exits 1 before starting | The validation issues printed above the error; `keel validate <wf>` shows the same list |
| A step `failed` without running | `steps/<id>/output.json` → `error`: a `with:` or prompt template that did not render with the real outputs, or a `workdir` that is empty or missing |
| An agent step `exhausted` | It ran out of `max_attempts` without a valid `keel_submit`, timed out (unless it had already submitted a valid result or, on an `ask: true` node, written a question), or crossed a cost limit. Read the last `attempt-<k>.jsonl` |
| A script step `failed` | Its exit code is not in `exit_codes`; read `attempt-<k>.err` |
| `waiting_human` | `stopped` in the summary block or `keel runs-show <run>`: the cost limit, or the step whose exit no later step consumed: its exit is neither `done` nor `skipped` and nothing downstream ran |
| `waiting_input` on a question | `keel runs-show <run>` prints the question (`waiting for an answer: <step>`); answer it with `keel answer <run> <step> -m "…"`, or `--option <n>` when it offered options |
| A step `skipped` unexpectedly | Its `when` was false, or, without `when`, some need did not exit `done` |
| `waiting on run <child>` | The run has a `workflow:` step whose child run is parked: `keel runs-show <child>` to see what it waits for, decide or answer it there. Its parent continues on its own when the child ends `succeeded` — nothing to do here; a child not waiting (`run <child> is <status>`) moves only when the parent is resumed |

## Practices

- Run `keel validate <wf>` and `keel graph <wf>` before the first `keel run` of a new or edited workflow: they are free, a run is not.
- Start from a clean working tree when the workflow edits files: `--from` does not rewind them, and a clean tree makes the run's changes reviewable with `git diff`.
- Keep `limits.cost_usd` close to what you expect a run to cost; raising it on resume is cheap, an overspend is not.
- Use `keel abort` instead of killing processes by hand: it also records the status.
- Several runs may advance at once in separate processes, each under its own lock. A second `resume`/`approve`/`reject`/`answer` on a run that is still advancing fails on that lock; wait for the first, or `keel abort` it.
