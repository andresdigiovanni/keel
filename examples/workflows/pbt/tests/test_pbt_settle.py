"""Tests for the pbt-settle script: the audit, its verdicts and its tests in one result."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

import pbt_settle as settle

LISTS = ("covered", "not_covered", "weak_properties", "open_questions")
FINDING = {"id": "pbt-1", "lens": "pbt", "title": "the round trip loses the header",
           "where": "src/a.py:3", "trigger": "parse('')", "outcome": "crash", "fix": "guard"}
VERDICT = {"id": "pbt-1", "verdict": "confirmed", "evidence": "reproduced — …", "severity": "important"}


@pytest.fixture()
def steps(tmp_path, monkeypatch) -> Path:
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    return tmp_path / "run" / "steps"


def the_step(steps: Path, step: str, output) -> None:
    (steps / step).mkdir(parents=True, exist_ok=True)
    (steps / step / "output.json").write_text(json.dumps(output))


def a_copy(temp: Path) -> Path:
    """The working directory pbt-scope makes: `pbt-*/code` under the temporary directory."""
    copy = temp / "pbt-abc123" / "code"
    (copy / "tests").mkdir(parents=True)
    return copy


def scoped(steps: Path, copy: Path) -> None:
    the_step(steps, "pbt-scope", {"output": str(copy.parent), "dir": str(copy), "repo": "/r",
                                  "base": "b" * 40, "files": ["src/a.py"], "reason": ""})


def an_audit(**override) -> dict:
    return {"state": "ran", "reason": "", **{key: [] for key in LISTS}, "findings": [], "tests": [], **override}


def test_an_audit_with_its_verdicts_and_tests_is_the_result(steps, temp):
    copy = a_copy(temp)
    (copy / "tests" / "test_pbt_a.py").write_text("from hypothesis import given\n")
    scoped(steps, copy)
    the_step(steps, "pbt", an_audit(
        covered=["src/a.py::parse: round trip"], findings=[FINDING],
        tests=[str(copy / "tests" / "test_pbt_a.py")],
    ))
    the_step(steps, "pbt-verify", {"verdicts": [VERDICT]})

    assert settle.settle() == {
        "state": "ran", "reason": "", "covered": ["src/a.py::parse: round trip"], "not_covered": [],
        "weak_properties": [], "open_questions": [], "findings": [FINDING], "verdicts": [VERDICT],
        "tests": [{"path": "tests/test_pbt_a.py", "content": "from hypothesis import given\n"}],
        "notes": [],
    }


def test_a_relative_test_path_is_read_from_the_copy(steps, temp):
    copy = a_copy(temp)
    (copy / "tests" / "test_pbt_a.py").write_text("x = 1\n")
    scoped(steps, copy)
    the_step(steps, "pbt", an_audit(tests=["tests/test_pbt_a.py"]))
    result = settle.settle()
    assert (result["tests"], result["notes"]) == ([{"path": "tests/test_pbt_a.py", "content": "x = 1\n"}], [])


def test_the_temporary_directory_is_removed_once_its_tests_are_kept(steps, temp):
    copy = a_copy(temp)
    scoped(steps, copy)
    the_step(steps, "pbt", an_audit())
    settle.settle()
    assert list(temp.iterdir()) == []


def test_a_test_path_outside_the_working_directory_is_a_note_not_read(steps, temp, tmp_path):
    copy = a_copy(temp)
    secret = tmp_path / "elsewhere.py"
    secret.write_text("not the audit's\n")
    scoped(steps, copy)
    the_step(steps, "pbt", an_audit(tests=[str(secret), str(copy / "tests" / "gone.py")]))

    result = settle.settle()

    assert result["tests"] == []
    assert result["notes"] == [f"pbt: test {secret} is outside the audit's working directory",
                               f"pbt: test {copy / 'tests' / 'gone.py'} was not found"]


def test_a_directory_not_made_by_pbt_scope_is_never_removed(steps, tmp_path):
    elsewhere = tmp_path / "pbt-elsewhere" / "code"
    elsewhere.mkdir(parents=True)
    scoped(steps, elsewhere)
    the_step(steps, "pbt", an_audit())
    settle.settle()
    assert elsewhere.is_dir()


def test_nothing_to_audit_is_a_skipped_audit(steps):
    the_step(steps, "pbt-scope", {"output": "", "dir": "", "repo": "/r", "base": "", "files": [],
                                  "reason": "the change touches no Python file outside the tests"})
    result = settle.settle()
    assert (result["state"], result["reason"]) == ("skipped", "the change touches no Python file outside the tests")
    assert result["findings"] == result["verdicts"] == result["tests"] == []
def test_a_blocked_resolve_is_not_run_with_its_reason(steps):
    the_step(steps, "pbt-resolve", {"repo": "", "base": "", "head": "",
                                    "reason": "give me a change: a pull request, a path, or refs"})
    result = settle.settle()
    assert (result["state"], result["reason"]) == ("not_run", "the target could not be resolved: give me a change: "
                                                          "a pull request, a path, or refs")
    assert result["findings"] == result["verdicts"] == result["tests"] == []


def test_an_audit_that_left_no_output_did_not_run(steps, temp):
    scoped(steps, a_copy(temp))
    result = settle.settle()
    assert (result["state"], result["reason"]) == ("not_run", "the change was in scope, but the audit left no output")


def test_unusable_outputs_are_noted_and_read_as_empty(steps):
    (steps / "pbt").mkdir(parents=True)
    (steps / "pbt" / "output.json").write_text("{not json")
    the_step(steps, "pbt-verify", {"verdict": []})
    result = settle.settle()
    assert result["findings"] == [] and result["verdicts"] == []
    assert "pbt: malformed output file" in result["notes"]
    assert "pbt-verify: output has no verdicts list" in result["notes"]


def test_the_script_prints_one_json_object_and_exits_zero(steps, capsys):
    with pytest.raises(SystemExit) as caught:
        settle.main()
    assert caught.value.code == 0
    assert json.loads(capsys.readouterr().out)["state"] == "not_run"
