#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.12"
# ///
"""The `spec-check` node: holds a spec to the request and the repository.

The spec arrives as the `spec` agent step's output, read from keel's run
store and written to `spec.json`. Its shape is the spec node's
`output_schema`, which keel holds the agent's output to; the spec's own rules
run here — every requirement quotes the request, every
requirement is served, every listed path exists unless it is created or is a
test, and keeps one action across the tasks, no
placeholder words, the forecast stays within one concern, and every commit
subject is a Conventional Commit, `type(scope): claim`.
"""

from __future__ import annotations

import json
import os
import re
import sys
from pathlib import Path
from typing import NoReturn


PREFIX = "KEEL_INPUT_"


def inputs() -> dict[str, str]:
    """Collect `KEEL_INPUT_<NAME>` variables as `{"<name>": value}` (lower-cased)."""
    return {
        name[len(PREFIX):].lower(): value
        for name, value in os.environ.items()
        if name.startswith(PREFIX) and len(name) > len(PREFIX)
    }


def artifacts() -> Path:
    """Return this run's `$KEEL_ARTIFACTS`, creating it if it is missing."""
    path = Path(os.environ["KEEL_ARTIFACTS"])
    path.mkdir(parents=True, exist_ok=True)
    return path


def io_iteration(text: str) -> int:
    """The loop iteration input as an int, 0 when absent or malformed. In a
    keel loop `loop.iteration` starts at 1 and the run store names the step's
    directory `steps/<id>.<n>`; outside a loop iteration 0 is the bare
    `steps/<id>`."""
    try:
        return int(text)
    except ValueError:
        return 0


def emit(obj: dict, code: int = 0) -> NoReturn:
    """Print `obj` as the command's single JSON output line, then exit with `code`."""
    print(json.dumps(obj))
    sys.exit(code)


def read_json(path: Path) -> dict:
    """Read a JSON object from `path`."""
    with open(path) as stream:
        return json.load(stream)


def write_json(path: Path, obj) -> None:
    """Write `obj` as JSON to `path`, creating parent directories."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as stream:
        json.dump(obj, stream, indent=2)
        stream.write("\n")


def step_output(step: str, iteration: int = 0, artifacts_dir: Path | None = None) -> dict | None:
    """Read a previous step's output from keel's run store.

    Iteration 0 addresses `steps/<step>`; a loop iteration `n` addresses
    `steps/<step>.<n>`. The store lives beside `$KEEL_ARTIFACTS`;
    `artifacts_dir` overrides it for the caller that already holds the path.
    Returns `None` when the step has no output yet.
    """
    if iteration:
        name = f"{step}.{iteration}"
    else:
        name = step
    root = artifacts_dir if artifacts_dir is not None else Path(os.environ["KEEL_ARTIFACTS"])
    path = root.parent / "steps" / name / "output.json"
    if not path.is_file():
        return None
    return read_json(path)


# Words a spec may not lean on instead of saying what it will do. They are
# searched case-insensitively, on word boundaries, in every describing field
# but the quotes, which must only repeat what the request says.
PLACEHOLDER_WORDS = ("TBD", "later", "etc.", "appropriate", "handle edge cases")


# One concern of at most 400 changed lines per run.
# verify/verify.py holds the change to the same limit
MAX_FORECAST = 400


# A Conventional Commit subject: a type, an optional scope, an optional `!`
# for a breaking change, then the claim; 100 characters in all, no period.
COMMIT_TYPES = (
    "feat", "fix", "refactor", "docs", "test", "chore", "build", "ci", "perf", "style", "revert",
)


CONVENTIONAL = re.compile(
    rf"^(?P<type>{'|'.join(COMMIT_TYPES)})(\([^()\s]+\))?!?: \S"
)


MAX_SUBJECT = 100


INVALID = 10


def _norm(text: str) -> str:
    """`text` with every run of whitespace collapsed to one space."""
    return " ".join(text.split())


def _quote_errors(spec: dict, request_text: str, errors: list[str]) -> None:
    """Every requirement's quote, whitespace-normalized, occurs in the request."""
    request = _norm(request_text)
    for index, requirement in enumerate(spec["requirements"]):
        quote = _norm(requirement.get("quote", ""))
        if not quote:
            errors.append(f"requirements[{index}]: quote is empty")
        elif quote not in request:
            errors.append(f"requirements[{index}]: quote does not occur in the request")


def _serving_errors(spec: dict, errors: list[str]) -> None:
    """Every task cites existing requirements and every requirement is served."""
    ids = {requirement["id"] for requirement in spec["requirements"]}
    served: set[str] = set()
    for index, task in enumerate(spec["tasks"]):
        for cited in task["requirements"]:
            if cited not in ids:
                errors.append(f'tasks[{index}]: cites unknown requirement "{cited}"')
            else:
                served.add(cited)
    for requirement in spec["requirements"]:
        if requirement["id"] not in served:
            errors.append(f'requirement "{requirement["id"]}" is served by no task')


def _path_errors(spec: dict, root: Path, errors: list[str]) -> None:
    """Every path to modify or delete exists; a `test` may be a new file."""
    for t_index, task in enumerate(spec["tasks"]):
        for f_index, entry in enumerate(task["files"]):
            path = entry["path"]
            if entry["action"] not in ("create", "test") and not (root / path).exists():
                errors.append(
                    f'tasks[{t_index}].files[{f_index}]: "{path}" does not exist'
                    " and its action is not create or test"
                )


def _action_errors(spec: dict, errors: list[str]) -> None:
    """Every path keeps one action across the tasks that list it."""
    actions: dict[str, str] = {}
    for t_index, task in enumerate(spec["tasks"]):
        for f_index, entry in enumerate(task["files"]):
            first = actions.setdefault(entry["path"], entry["action"])
            if first != entry["action"]:
                errors.append(
                    f'tasks[{t_index}].files[{f_index}]: "{entry["path"]}"'
                    f' is listed as {first} and as {entry["action"]}'
                )


def _describing_fields(spec: dict) -> list[tuple[str, str]]:
    """Every `(field path, text)` that describes the work, quotes excluded."""
    fields = [("spec.summary", spec["summary"])]
    for r_index, requirement in enumerate(spec["requirements"]):
        fields.append((f"requirements[{r_index}].text", requirement["text"]))
        for c_index, case in enumerate(requirement["cases"]):
            fields.append((f"requirements[{r_index}].cases[{c_index}].case", case["case"]))
            fields.append(
                (f"requirements[{r_index}].cases[{c_index}].expected", case["expected"])
            )
    for d_index, decision in enumerate(spec["decisions"]):
        fields.append((f"decisions[{d_index}].question", decision["question"]))
        fields.append((f"decisions[{d_index}].recommendation", decision["recommendation"]))
        for o_index, option in enumerate(decision["options"]):
            fields.append((f"decisions[{d_index}].options[{o_index}]", option))
    for t_index, task in enumerate(spec["tasks"]):
        fields.append((f"tasks[{t_index}].name", task["name"]))
        fields.append((f"tasks[{t_index}].commit_subject", task["commit_subject"]))
        fields.append((f"tasks[{t_index}].commit_why", task["commit_why"]))
    for d_index, dependency in enumerate(spec["dependencies"]):
        fields.append((f"dependencies[{d_index}].name", dependency["name"]))
    for f_index, followup in enumerate(spec["followups"]):
        fields.append((f"followups[{f_index}]", followup))
    return fields


def _placeholder_errors(spec: dict, errors: list[str]) -> None:
    """No describing field of the spec leans on a placeholder word, matched
    case-insensitively on word boundaries (`appropriate` but not the one
    inside `inappropriate`)."""
    for field, text in _describing_fields(spec):
        for word in PLACEHOLDER_WORDS:
            pattern = rf"(?<!\w){re.escape(word)}(?!\w)"
            if re.search(pattern, text, re.IGNORECASE):
                errors.append(f'{field}: placeholder word "{word}"')


def _forecast_error(spec: dict, errors: list[str]) -> None:
    """`forecast_lines` stays within the one-concern limit."""
    if spec["forecast_lines"] > MAX_FORECAST:
        errors.append(
            f"forecast_lines {spec['forecast_lines']}"
            f" is above the {MAX_FORECAST}-line concern limit"
        )


def _subject_errors(index: int, subject: str) -> list[str]:
    """One subject against Conventional Commits: `type(scope): claim`, at
    most 100 characters, no trailing period."""
    label = f'tasks[{index}].commit_subject "{subject}"'
    errors = []
    if not CONVENTIONAL.match(subject):
        errors.append(
            f'{label} is not "type(scope): claim" — a type of'
            f" {', '.join(COMMIT_TYPES)}; an optional scope in parentheses; an optional !;"
            " a colon, a space and the claim"
        )
    if len(subject) > MAX_SUBJECT:
        errors.append(f"{label}: {len(subject)} characters, over {MAX_SUBJECT}")
    if subject.endswith("."):
        errors.append(f"{label}: ends with a period")
    return errors


def _commit_errors(spec: dict, errors: list[str]) -> None:
    """Every task's commit subject is a Conventional Commit."""
    for index, task in enumerate(spec["tasks"]):
        errors.extend(_subject_errors(index, task["commit_subject"]))


def check(spec: dict, request_text: str, root: Path) -> list[str]:
    """Every rule violation of `spec`: quotes, serving, paths, placeholders,
    forecast and the commit subjects."""
    errors: list[str] = []
    _quote_errors(spec, request_text, errors)
    _serving_errors(spec, errors)
    _path_errors(spec, Path(root), errors)
    _action_errors(spec, errors)
    _placeholder_errors(spec, errors)
    _forecast_error(spec, errors)
    _commit_errors(spec, errors)
    return errors


def _load_spec(out: Path, iteration: int) -> dict | None:
    """The spec step's output of `iteration`, written to `spec.json`; None
    when the step left none."""
    value = step_output("spec", iteration)
    if value is not None:
        write_json(out / "spec.json", value)
    return value


def main(inp: dict[str, str] | None = None) -> None:
    """The `spec-check` command."""
    inp = inputs() if inp is None else inp
    out = artifacts()
    spec = _load_spec(out, io_iteration(inp.get("iteration", "0")))
    if spec is None:
        emit(
            {
                "errors": [
                    "no spec: the spec step left no output"
                ],
                "tasks": 0,
            },
            INVALID,
        )
    request = (out / "request.md").read_text() if (out / "request.md").is_file() else ""
    facts = read_json(out / "facts.json") if (out / "facts.json").is_file() else {}
    root = Path(os.environ.get("KEEL_WORKDIR") or facts.get("root") or os.getcwd())
    errors = check(spec, request, root)
    emit(
        {
            "errors": errors,
            "tasks": len(spec["tasks"]),
        },
        INVALID if errors else 0,
    )


def cli() -> None:
    """Run main(); an uncaught failure is still one JSON object on stdout,
    exit 2 (undeclared, so keel fails the step and parks the run)."""
    try:
        main()
    except Exception as error:
        print(f"spec-check: {type(error).__name__}: {error}", file=sys.stderr)
        print(json.dumps({"ok": False, "error": f"spec-check: {type(error).__name__}: {error}"}))
        sys.exit(2)


if __name__ == "__main__":
    cli()
