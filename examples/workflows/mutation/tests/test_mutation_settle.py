"""Tests for the mutation-settle script: the run, the judged survivors and their tests in one result."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

import mutation_settle as settle

SURVIVOR = {"name": "calc.core.x_clamp__mutmut_1", "file": "src/calc/core.py", "diff": "-    if x < lo:\n+    if x <= lo:"}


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
    copy = temp / "mutation-abc123" / "code"
    (copy / "tests").mkdir(parents=True)
    return copy


def scoped(steps: Path, copy: Path) -> None:
    the_step(steps, "mutation-scope", {"output": str(copy.parent), "dir": str(copy), "repo": "/r",
                                       "base": "b" * 40, "files": ["src/calc/core.py"], "reason": ""})


def a_run(**override) -> dict:
    return {"state": "done", "reason": "", "configured": True, "score": 50, "files": ["src/calc/core.py"],
            "mutants": {"killed": 1, "survived": 1}, "survivors": [SURVIVOR], "unjudged": 0, "notes": [],
            **override}


def test_a_judged_run_with_its_proving_test_is_the_result_and_the_copy_goes(steps, temp):
    copy = a_copy(temp)
    (copy / "tests" / "test_mut_1.py").write_text("def test_lo():\n    assert clamp(0, 0, 9) == 0\n")
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run())
    verdict = {"mutant": SURVIVOR["name"], "verdict": "missing_test", "reason": "x == lo is never tested",
               "test": "tests/test_mut_1.py"}
    the_step(steps, "mutation-judge", {"verdicts": [verdict]})

    assert settle.settle() == {
        "state": "done", "reason": "", "configured": True, "score": 50, "threshold": 80,
        "files": ["src/calc/core.py"], "mutants": {"killed": 1, "survived": 1}, "survivors": [SURVIVOR],
        "unjudged": 0, "verdicts": [verdict],
        "tests": [{"path": "tests/test_mut_1.py", "content": "def test_lo():\n    assert clamp(0, 0, 9) == 0\n"}],
        "notes": [],
    }
    assert not copy.parent.exists()


def test_an_equivalent_verdict_carries_no_test(steps, temp):
    copy = a_copy(temp)
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run())
    verdict = {"mutant": SURVIVOR["name"], "verdict": "equivalent", "reason": "x <= lo returns lo either way",
               "test": ""}
    the_step(steps, "mutation-judge", {"verdicts": [verdict]})

    result = settle.settle()

    assert (result["verdicts"], result["tests"], result["notes"]) == ([verdict], [], [])


def test_nothing_in_scope_is_skipped_with_the_scope_s_reason(steps):
    the_step(steps, "mutation-scope", {"output": "", "dir": "", "repo": "/r", "base": "", "files": [],
                                       "reason": "the change touches no Python file outside the tests"})

    result = settle.settle()

    assert (result["state"], result["reason"]) == ("skipped", "the change touches no Python file outside the tests")
    assert (result["verdicts"], result["tests"], result["score"]) == ([], [], None)


def test_a_blocked_resolve_is_not_run_with_its_reason(steps):
    the_step(steps, "mutation-resolve", {"repo": "", "base": "", "head": "",
                                         "reason": "give me a change: a pull request, a path, or refs"})

    result = settle.settle()

    assert (result["state"], result["reason"]) == (
        "not_run", "the target could not be resolved: give me a change: a pull request, a path, or refs")
    assert (result["verdicts"], result["tests"], result["survivors"]) == ([], [], [])


def test_a_run_that_left_no_output_is_not_run_and_the_copy_still_goes(steps, temp):
    copy = a_copy(temp)
    scoped(steps, copy)

    result = settle.settle()

    assert result["state"] == "not_run"
    assert not copy.parent.exists()


def test_a_proving_test_outside_the_copy_is_a_note(steps, temp, tmp_path):
    copy = a_copy(temp)
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run())
    outside = tmp_path / "elsewhere.py"
    outside.write_text("x = 1\n")
    the_step(steps, "mutation-judge", {"verdicts": [
        {"mutant": SURVIVOR["name"], "verdict": "missing_test", "reason": "r", "test": str(outside)}]})

    result = settle.settle()

    assert result["tests"] == []
    assert result["notes"] == [f"mutation-judge: test {outside} is outside the copy"]


def test_a_directory_mutation_scope_did_not_make_is_never_removed(steps, tmp_path):
    elsewhere = tmp_path / "repo-copy"
    (elsewhere / "code").mkdir(parents=True)
    the_step(steps, "mutation-scope", {"output": str(elsewhere), "dir": str(elsewhere / "code"), "repo": "/r",
                                       "base": "b" * 40, "files": ["src/a.py"], "reason": ""})
    the_step(steps, "mutation-run", a_run())

    settle.settle()

    assert elsewhere.is_dir()


def test_a_relative_test_path_that_climbs_out_of_the_copy_is_a_note(steps, temp):
    copy = a_copy(temp)
    (temp / "outside.py").write_text("x = 1\n")
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run())
    the_step(steps, "mutation-judge", {"verdicts": [
        {"mutant": SURVIVOR["name"], "verdict": "missing_test", "reason": "r", "test": "../../outside.py"}]})

    result = settle.settle()

    assert result["tests"] == []
    assert result["notes"] == ["mutation-judge: test ../../outside.py is outside the copy"]


def test_the_run_s_notes_a_missing_test_and_a_malformed_output_are_notes(steps, temp):
    copy = a_copy(temp)
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run(notes=["5 more surviving mutants are not judged"]))
    (steps / "mutation-judge").mkdir(parents=True)
    (steps / "mutation-judge" / "output.json").write_text("{not json")

    result = settle.settle()

    assert result["notes"] == ["mutation-judge: malformed output file",
                               "5 more surviving mutants are not judged"]


def test_a_verdict_naming_a_test_that_is_not_there_is_a_note(steps, temp):
    copy = a_copy(temp)
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run())
    the_step(steps, "mutation-judge", {"verdicts": [
        {"mutant": SURVIVOR["name"], "verdict": "missing_test", "reason": "r", "test": "tests/test_mut_9.py"}]})

    assert settle.settle()["notes"] == ["mutation-judge: test tests/test_mut_9.py was not found"]


def test_survivors_the_judge_left_without_verdicts_are_not_run(steps, temp):
    copy = a_copy(temp)
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run())

    result = settle.settle()

    assert (result["state"], result["reason"]) == ("not_run", "the judge left no verdicts for the surviving mutants")
    assert result["survivors"] == [SURVIVOR]
    assert not copy.parent.exists()


def test_the_unjudged_count_passes_through(steps, temp):
    copy = a_copy(temp)
    scoped(steps, copy)
    the_step(steps, "mutation-run", a_run(unjudged=7))
    the_step(steps, "mutation-judge", {"verdicts": []})

    assert settle.settle()["unjudged"] == 7
