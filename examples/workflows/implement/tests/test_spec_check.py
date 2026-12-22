"""Tests for spec_check.check and the spec-check node."""

from __future__ import annotations
import json
from pathlib import Path
from types import SimpleNamespace
import pytest
import spec_check


REQUEST = "add a retry to the upload client\nkeep it simple"


def a_spec() -> dict:
    """A spec that satisfies every rule against REQUEST and a repo with src/upload.py."""
    return {
        "summary": "add a retry to the upload client",
        "requirements": [
            {
                "id": "R1",
                "text": "the upload client retries a failed upload three times",
                "quote": "add a retry to the upload client",
                "cases": [
                    {"case": "the first upload fails", "expected": "a second attempt runs"}
                ],
            }
        ],
        "surfaces": [{"name": "upload.retry", "requirement": "R1"}],
        "decisions": [
            {
                "id": "D1",
                "question": "which backoff?",
                "options": ["fixed", "exponential"],
                "recommendation": "exponential",
            }
        ],
        "tasks": [
            {
                "n": 1,
                "name": "retry in the upload client",
                "files": [{"path": "src/upload.py", "action": "modify"}],
                "commit_subject": "feat: add a retry to the upload client",
                "commit_why": "the request asks for a retry",
                "requirements": ["R1"],
            }
        ],
        "forecast_lines": 30,
        "dependencies": [{"name": "tenacity", "decision": "D1"}],
        "followups": [],
    }




def a_repo(tmp_path: Path) -> Path:
    """A repository root holding the one file the reference spec modifies."""
    root = tmp_path / "repo"
    (root / "src").mkdir(parents=True)
    (root / "src" / "upload.py").write_text("def upload(): pass\n")
    return root


def an_empty_repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    root.mkdir(parents=True)
    return root


def test_a_quote_absent_from_the_request_is_an_error(tmp_path):
    value = a_spec()
    value["requirements"][0]["quote"] = "a passage the request never says"

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == ["requirements[0]: quote does not occur in the request"]


def test_a_quote_matching_the_request_modulo_whitespace_passes(tmp_path):
    request = "please\n\nadd a retry   to the upload client\nand keep it simple"

    errors = spec_check.check(a_spec(), request, a_repo(tmp_path))

    assert errors == []


def test_an_empty_quote_is_an_error(tmp_path):
    value = a_spec()
    value["requirements"][0]["quote"] = "   "

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == ["requirements[0]: quote is empty"]


def test_a_placeholder_inside_a_quote_is_not_an_error(tmp_path):
    request = "clean up the docs etc.\nadd a retry to the upload client"
    value = a_spec()
    value["requirements"][0]["quote"] = "clean up the docs etc."

    errors = spec_check.check(value, request, a_repo(tmp_path))

    assert errors == []


def test_a_requirement_served_by_no_task_is_an_error(tmp_path):
    value = a_spec()
    value["tasks"][0]["requirements"] = []

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == ['requirement "R1" is served by no task']


def test_a_task_citing_an_unknown_requirement_id_is_an_error(tmp_path):
    value = a_spec()
    value["tasks"][0]["requirements"] = ["R9"]

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == [
        'tasks[0]: cites unknown requirement "R9"',
        'requirement "R1" is served by no task',
    ]


def test_a_modify_path_that_does_not_exist_is_an_error(tmp_path):
    errors = spec_check.check(a_spec(), REQUEST, an_empty_repo(tmp_path))

    assert errors == [
        'tasks[0].files[0]: "src/upload.py" does not exist and its action is not create or test'
    ]


def a_second_task(path: str, action: str) -> dict:
    return {
        "n": 2,
        "name": "a second task",
        "files": [{"path": path, "action": action}],
        "commit_subject": "feat: a second task",
        "commit_why": "the request asks for it",
        "requirements": ["R1"],
    }


@pytest.mark.parametrize(("first", "second"), [("delete", "modify"), ("modify", "test")])
def test_a_path_two_tasks_list_with_different_actions_is_an_error(tmp_path, first, second):
    value = a_spec()
    value["tasks"][0]["files"][0]["action"] = first
    value["tasks"].append(a_second_task("src/upload.py", second))

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == [f'tasks[1].files[0]: "src/upload.py" is listed as {first} and as {second}']


def test_a_path_two_tasks_list_with_the_same_action_is_ok(tmp_path):
    value = a_spec()
    value["tasks"].append(a_second_task("src/upload.py", "modify"))

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == []


def test_a_create_path_that_does_not_exist_is_ok(tmp_path):
    value = a_spec()
    value["tasks"][0]["files"][0]["action"] = "create"

    errors = spec_check.check(value, REQUEST, an_empty_repo(tmp_path))

    assert errors == []


def test_a_delete_path_that_exists_is_ok(tmp_path):
    value = a_spec()
    value["tasks"][0]["files"][0]["action"] = "delete"

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == []


def test_a_delete_path_that_does_not_exist_is_an_error(tmp_path):
    value = a_spec()
    value["tasks"][0]["files"][0]["action"] = "delete"

    errors = spec_check.check(value, REQUEST, an_empty_repo(tmp_path))

    assert errors == [
        'tasks[0].files[0]: "src/upload.py" does not exist and its action is not create or test'
    ]


@pytest.mark.parametrize("word", ["TBD", "later", "etc.", "appropriate", "handle edge cases"])
def test_a_placeholder_word_in_the_spec_is_an_error(tmp_path, word):
    value = a_spec()
    value["summary"] = f"add a retry to the upload client ({word})"

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == [f'spec.summary: placeholder word "{word}"']


def test_a_forecast_of_four_hundred_and_one_lines_is_an_error(tmp_path):
    value = a_spec()
    value["forecast_lines"] = 401

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == ["forecast_lines 401 is above the 400-line concern limit"]


@pytest.mark.parametrize("subject", [
    "feat: add a retry to the upload client",
    "fix(upload): a failed upload is retried three times",
    "refactor(api/v2)!: the client takes a session",
    "test(plan_a): the slow grid tests get 240 s",
])
def test_a_conventional_commit_subject_passes(tmp_path, subject):
    value = a_spec()
    value["tasks"][0]["commit_subject"] = subject

    assert spec_check.check(value, REQUEST, a_repo(tmp_path)) == []


@pytest.mark.parametrize("subject", [
    "add a retry to the upload client",
    "PROJ-5 feat(upload): a failed upload is retried",
    "feature: add a retry",
    "feat:add a retry",
    "feat( upload ): add a retry",
])
def test_a_subject_that_is_no_conventional_commit_is_an_error(tmp_path, subject):
    value = a_spec()
    value["tasks"][0]["commit_subject"] = subject

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert len(errors) == 1
    assert errors[0].startswith(f'tasks[0].commit_subject "{subject}" is not "type(scope): claim"')


def test_a_subject_over_100_characters_is_an_error(tmp_path):
    value = a_spec()
    subject = "feat(upload): " + "a" * 87
    value["tasks"][0]["commit_subject"] = subject

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == [f'tasks[0].commit_subject "{subject}": 101 characters, over 100']


def test_a_subject_of_exactly_100_characters_passes(tmp_path):
    value = a_spec()
    value["tasks"][0]["commit_subject"] = "feat(upload): " + "a" * 86

    assert spec_check.check(value, REQUEST, a_repo(tmp_path)) == []


def test_a_subject_ending_with_a_period_is_an_error(tmp_path):
    value = a_spec()
    value["tasks"][0]["commit_subject"] = "feat(upload): a failed upload is retried."

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == [
        'tasks[0].commit_subject "feat(upload): a failed upload is retried.": ends with a period'
    ]


@pytest.fixture()
def run_env(tmp_path, monkeypatch):
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    repo = a_repo(tmp_path)
    monkeypatch.setenv("KEEL_WORKDIR", str(repo))
    (artifacts / "request.md").write_text(REQUEST)
    spec_check.write_json(artifacts / "facts.json", {"ref": "", "root": str(repo)})
    return SimpleNamespace(artifacts=artifacts, steps=tmp_path / "run" / "steps", repo=repo)


def test_spec_check_reads_the_spec_step_output_and_writes_spec_json(run_env, capsys):
    spec_check.write_json(run_env.steps / "spec" / "output.json", a_spec())

    with pytest.raises(SystemExit) as caught:
        spec_check.main()

    assert caught.value.code == 0
    emitted = json.loads(capsys.readouterr().out)
    assert emitted == {"errors": [], "tasks": 1}
    assert (run_env.artifacts / "spec.json").is_file()
    assert spec_check.read_json(run_env.artifacts / "spec.json")["summary"] == "add a retry to the upload client"


def test_spec_check_prints_its_json_and_exits_ten_when_the_spec_is_invalid(run_env, capsys):
    spec_check.write_json(run_env.steps / "spec" / "output.json", a_spec() | {"forecast_lines": 401})

    with pytest.raises(SystemExit) as caught:
        spec_check.main()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["errors"] == ["forecast_lines 401 is above the 400-line concern limit"]


def test_spec_check_reads_the_iteration_one_output_of_the_spec_step(run_env, capsys, monkeypatch):
    spec_check.write_json(run_env.steps / "spec" / "output.json", a_spec() | {"forecast_lines": 401})
    spec_check.write_json(run_env.steps / "spec.1" / "output.json", a_spec())
    monkeypatch.setenv("KEEL_INPUT_ITERATION", "1")

    with pytest.raises(SystemExit) as caught:
        spec_check.main()

    assert caught.value.code == 0
    assert json.loads(capsys.readouterr().out)["errors"] == []


def test_spec_check_without_the_spec_steps_output_reports_and_exits_ten(run_env, capsys):
    spec_check.write_json(run_env.artifacts / "spec.json", a_spec())

    with pytest.raises(SystemExit) as caught:
        spec_check.main()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["errors"] == ["no spec: the spec step left no output"]


def test_the_cli_dispatches_spec_check_to_the_spec_module(run_env, capsys, monkeypatch):
    spec_check.write_json(run_env.steps / "spec" / "output.json", a_spec())

    with pytest.raises(SystemExit) as caught:
        spec_check.cli()

    assert caught.value.code == 0
    assert json.loads(capsys.readouterr().out)["errors"] == []


def test_the_path_rule_uses_keel_workdir_first_even_when_facts_root_differs(
    tmp_path, monkeypatch, capsys
):
    other_root = a_repo(tmp_path)
    empty_root = an_empty_repo(tmp_path / "elsewhere")
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    monkeypatch.setenv("KEEL_WORKDIR", str(empty_root))
    (artifacts / "request.md").write_text(REQUEST)
    spec_check.write_json(artifacts / "facts.json", {"ref": "", "root": str(other_root)})
    spec_check.write_json(tmp_path / "run" / "steps" / "spec" / "output.json", a_spec())

    with pytest.raises(SystemExit) as caught:
        spec_check.main()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["errors"] == [
        'tasks[0].files[0]: "src/upload.py" does not exist and its action is not create or test'
    ]


def test_a_word_that_merely_contains_a_placeholder_word_is_not_an_error(tmp_path):
    value = a_spec()
    value["followups"] = ["reject inappropriate file names"]

    errors = spec_check.check(value, REQUEST, a_repo(tmp_path))

    assert errors == []


def test_a_new_test_file_listed_as_a_test_is_ok(tmp_path):
    value = a_spec()
    value["tasks"].append(a_second_task("tests/test_brand_new.py", "test"))

    assert spec_check.check(value, REQUEST, a_repo(tmp_path)) == []
