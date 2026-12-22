# Example workflows

Four workflows that put keel to real work on Python repositories. Each one is
a self-contained folder. None of them uses an issue tracker, a code forge or
an MCP server: work comes in as text, and changes are read with git.

| Workflow | What it does |
|---|---|
| [`review`](workflows/review/) | Reviews a change through four lenses: intent, correctness, tests and design. Every finding is refuted or graded, and the verdicts are settled. |
| [`pbt`](workflows/pbt/) | Runs a property-based audit, with Hypothesis, of the Python functions a change adds or alters. Every finding is refuted or graded. |
| [`mutation`](workflows/mutation/) | Runs mutmut on the Python files a change touches. Each surviving mutant is judged a missing test or an equivalent mutant. |
| [`implement`](workflows/implement/) | Turns a change request into a reviewed local branch with a report: spec, human approval, a test-first build loop, then `review`, `pbt` and `mutation` as gates, commits and a freshness check. The advanced example. |

`implement` calls the other three, so install all four to use it.

## Requirements

- keel and [pi](https://github.com/earendil-works/pi), with Anthropic
  credentials (`pi auth login anthropic`).
- `git`, and [`uv`](https://docs.astral.sh/uv/), which runs every script node
  and builds the repository's environment.
- A Python repository with a `pyproject.toml`. `pbt` and `mutation` install
  Hypothesis, pytest and mutmut into a throwaway copy, never into your
  checkout.
- Optional: [`pre-commit`](https://pre-commit.com/). When the repository has
  a `.pre-commit-config.yaml`, `implement` holds the change to its hooks, its
  `commit-msg` hooks and its `pre-push` hooks.

## Install

Copy or link the folders where keel looks for workflows: globally in
`~/.keel/workflows/`, or for one project in `<project>/.keel/workflows/`.

```sh
mkdir -p ~/.keel/workflows
for w in review pbt mutation implement; do
  ln -s "$PWD/examples/workflows/$w" ~/.keel/workflows/$w
done
keel validate
```

## Use

### Which change: `target`

`review`, `pbt` and `mutation` read the change from `target`, written as
`[<location>][#<range>]`:

| `target` | The change |
|---|---|
| empty (the default) | The working tree's uncommitted change, compared with `base` (default `HEAD`), or `head` compared with its merge base with `base` |
| `../other-repo` | That repository's uncommitted change |
| `main..feature` | What `feature` adds since its merge base with `main`, in the launch repository |
| `../other-repo#main..feature` | The same, in that repository |
| `https://host/org/repo.git#main..feature` | The same, in a read-only clone (every push refused); branches are read as `origin/<branch>` |
| `../other-repo#all`, or a URL alone | The whole repository (`review` only) |

Pull requests are not read through any forge's API. To review one, fetch its
branch first and pass the refs:

```sh
git fetch origin pull/123/head:pr-123        # GitHub; GitLab: merge-requests/123/head
keel run review -i target=main..pr-123 -i request="$(gh pr view 123 --json body -q .body)"
```

### Examples

```sh
keel run review                                         # the uncommitted change
keel run review -i target=main..feature -i request="Retry failed uploads"
keel run pbt -i target=main..feature
keel run mutation -i max_minutes=10

keel run implement -i request="Retry a failed upload three times before giving up"
keel run implement -i request=docs/issues/42.md -i ref="#42"
keel run implement -i request="…" -i test_cmd='uv run pytest -m "not integration" -q'
```

In `implement`, `request` is the text of the request or the path to a file
that holds it. `ref` (optional) names the request in the branch
(`keel/<ref>-<words>`), in a `Refs:` trailer on each commit and in the
report. `test_cmd`, `lint_cmd` and `setup_cmd` replace the commands it would
otherwise detect. `test_cmd` must be a pytest command that takes test files as
extra arguments (`uv run pytest -q`, not `make test`): the run adds the change's
test files to it to prove they fail without the change. Commit subjects are Conventional Commits. The repository's
own `AGENTS.md`, `CLAUDE.md` and `CONTRIBUTING.md` are the rules the spec and
the implementation follow.

To pull a request in from a tracker, add a node in front: an agent node with
your tracker's MCP server that writes the issue to a file, whose path becomes
`request`.

## Models

Every agent step names an Anthropic model and an effort level (`thinking`).
They were chosen with the [Artificial Analysis](https://artificialanalysis.ai/providers/anthropic)
Intelligence Index, read on 2026-12-21, by its score per cost per task:

| Model (effort) | Index | Cost per task | On the cost frontier? |
|---|---:|---:|---|
| Fable 5.2 (high) | 58 | $11.00 | yes: +4 points for 2.4× the cost of medium |
| **Fable 5.2 (medium)** | 54 | $4.61 | yes: the knee of the curve |
| **Fable 5.2 (low)** | 51 | $3.74 | yes |
| Opus 5.5 (high) | 48 | $4.17 | no: Fable low scores more for less |
| **Opus 5.5 (medium)** | 45 | $2.91 | yes |
| **Sonnet 5.5 (high)** | 38 | $1.98 | yes |
| Haiku 5.5 (high) | 26 | $0.84 | yes, but too weak for these nodes |

Opus 5.5 above medium, Sonnet 5.5 above high and every max effort are
dominated: some other option scores the same or more for less money.

| Step | Model | Effort | Why |
|---|---|---|---|
| `implement` › `spec` | Fable 5.2 | medium | Everything downstream builds on it; it runs once or a few times |
| `implement` › `implement` | Fable 5.2 | low | Agentic coding in up to four iterations. A stronger implementer saves iterations, and each one triggers review, pbt and mutation |
| `review` › `review-correctness` | Fable 5.2 | low | The bugs that block the change: recall matters |
| `review` › `review-intent` | Opus 5.5 | medium | Reads the request against the diff: comprehension more than search |
| `review` › `review-design` | Opus 5.5 | medium | Judgement over a bounded diff |
| `review` › `review-tests` | Sonnet 5.5 | high | A narrower check: what the tests cover and how |
| `review` › `review-verify` | Fable 5.2 | medium | Refutes or reproduces every finding. Its precision decides what goes back to the fix loop |
| `pbt` › `pbt` | Opus 5.5 | medium | Writes properties and runs them; `pbt-verify` filters what it finds |
| `pbt` › `pbt-verify` | Fable 5.2 | medium | Reproduces each finding independently: precision |
| `mutation` › `mutation-judge` | Sonnet 5.5 | high | One narrow call per survivor (up to 25): missing test or equivalent |
| any other agent step | Opus 5.5 | medium | The workflows' `defaults` |

To use other models, change `model` and `thinking` in each `workflow.yaml`
(any model pi knows), and the `limits.cost_usd` that go with them. The cost
caps are estimates for these models: adjust them after your first runs.

## Tests

Every script node has tests, and `test_examples.py` checks that each
workflow is self-contained and needs no MCP server:

```sh
make -j test-examples            # all of them, from the repository's root
make test-example-review         # one workflow's
```

They need [uv](https://docs.astral.sh/uv/). To run pytest by hand, set
`LC_ALL=C`: some tests match git's English error messages.
