"""Tests for settle.run and the settle node.

`settle` joins the iteration's checks, the review verdicts and the PBT
verdicts into `feedback.md`: ok (`done`, exit 0) when every present check
passes and nothing blocks, `again` (exit 10) otherwise.
"""

from __future__ import annotations
import json
from types import SimpleNamespace
import pytest
from samples import a_finding, a_verdict
import settle


def a_check(ok: bool = True, problems: list[str] | None = None) -> dict:
    """A checks/<name>.json record."""
    return {"ok": ok, "problems": problems or []}


@pytest.fixture()
def settle_env(tmp_path, monkeypatch):
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    return SimpleNamespace(artifacts=artifacts, steps=tmp_path / "run" / "steps")


def the_step(env, step: str, output: dict, iteration: int = 0) -> None:
    """Write a step output into the run store beside the artifacts."""
    name = f"{step}.{iteration}" if iteration else step
    settle.write_json(env.steps / name / "output.json", output)


def an_audit(**override) -> dict:
    """The `pbt` workflow's result, as the build loop's `pbt` step output."""
    result = {
        "state": "ran",
        "reason": "",
        "covered": [],
        "not_covered": [],
        "weak_properties": [],
        "open_questions": [],
        "findings": [],
        "verdicts": [],
        "notes": [],
    }
    result.update(override)
    return result


def run_settle(iteration: str, monkeypatch, capsys):
    """Run `settle` at `iteration`; return its exit code and JSON."""
    with pytest.raises(SystemExit) as caught:
        settle.main({"iteration": iteration})
    return caught.value.code, json.loads(capsys.readouterr().out)


def the_review(artifacts, findings: list[dict], verdicts: list[dict]) -> None:
    settle.write_json(artifacts / "review" / "findings.json", {"findings": findings})
    settle.write_json(artifacts / "review" / "verdicts.json", {"verdicts": verdicts})


def test_every_present_check_ok_and_nothing_blocks_is_done(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    settle.write_json(settle_env.artifacts / "checks" / "mutation.json", a_check())

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 0
    assert emitted["ok"] is True
    assert emitted["checks"] == ["mutation", "verify"]
    assert emitted["failing"] == []
    assert emitted["blocking"] == 0
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "Iteration 1" in feedback
    assert "no finding blocks" in feedback


def test_a_failing_check_fails_the_iteration_and_lists_its_detail(
    settle_env, monkeypatch, capsys
):
    settle.write_json(
        settle_env.artifacts / "checks" / "verify.json",
        a_check(
            ok=False,
            problems=[
                "suite: tests/test_upload.py::test_retries is not in the baseline",
                "scope: src/other.py is not a task file of the spec",
            ],
        ),
    )

    code, emitted = run_settle("2", monkeypatch, capsys)

    assert code == 10
    assert emitted["failing"] == ["verify"]
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "Failing checks" in feedback
    assert "suite: tests/test_upload.py::test_retries is not in the baseline" in feedback
    assert "scope: src/other.py is not a task file of the spec" in feedback


def test_a_malformed_check_file_fails_as_a_check(settle_env, monkeypatch, capsys):
    (settle_env.artifacts / "checks").mkdir(parents=True)
    (settle_env.artifacts / "checks" / "gate.json").write_text("{not json")

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 10
    assert emitted["failing"] == ["gate"]
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "unreadable" in feedback


def test_a_blocking_review_verdict_fails_the_iteration_with_the_finding_detail(
    settle_env, monkeypatch, capsys
):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_review(settle_env.artifacts, [a_finding()], [a_verdict(severity="critical")])

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 10
    assert emitted["blocking"] == 1
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "Blocking findings" in feedback
    for part in (
        "the retry count is not clamped",
        "src/upload.py:12",
        "retry with a negative count",
        "the loop never ends",
    ):
        assert part in feedback


def test_a_refuted_finding_never_fails_the_iteration(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_review(settle_env.artifacts, [a_finding()], [a_verdict(verdict="refuted", severity="critical")])

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 0
    assert emitted["blocking"] == 0
    assert "Blocking findings" not in (settle_env.artifacts / "feedback.md").read_text()


def test_an_unproven_finding_is_listed_in_feedback_but_does_not_fail(
    settle_env, monkeypatch, capsys
):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_review(settle_env.artifacts, [a_finding(id="F5")], [])

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 0
    assert emitted["blocking"] == 0
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "Unproven findings" in feedback
    assert "the retry count is not clamped" in feedback


def test_a_confirmed_minor_finding_is_listed_but_does_not_fail(
    settle_env, monkeypatch, capsys
):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_review(settle_env.artifacts, [a_finding()], [a_verdict(severity="minor")])

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 0
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "Confirmed minor findings" in feedback
    assert "the retry count is not clamped" in feedback


def test_settle_writes_the_pbt_files_from_the_audit_and_counts_them(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_step(
        settle_env,
        "pbt",
        an_audit(
            findings=[a_finding(id="P1", lens="pbt", title="the round trip loses the header")],
            verdicts=[a_verdict(id="P1", severity="important")],
        ),
        iteration=3,
    )

    code, emitted = run_settle("3", monkeypatch, capsys)

    assert code == 10
    assert emitted["blocking"] == 1
    assert (
        settle.read_json(settle_env.artifacts / "pbt" / "findings.json")["findings"][0]["id"]
        == "P1"
    )
    assert (
        settle.read_json(settle_env.artifacts / "pbt" / "verdicts.json")["verdicts"][0]["id"]
        == "P1"
    )
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "the round trip loses the header" in feedback


def test_a_missing_pbt_run_is_noted_and_does_not_fail(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 0
    assert "pbt: no audit this iteration" in emitted["notes"]


def test_a_pbt_run_that_crashed_is_no_audit(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    # keel's output for a `workflow:` step whose result step did not run
    the_step(settle_env, "pbt", {"error": "run pbt-1: result step 'pbt-settle' did not run",
                                 "run_id": "pbt-1"}, iteration=1)

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 0
    assert "pbt: no audit this iteration" in emitted["notes"]
    assert settle.read_json(settle_env.artifacts / "pbt" / "audit.json")["state"] == "not_run"


def test_pbt_files_from_an_earlier_iteration_are_rewritten_empty(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    # what iteration 1 left behind
    settle.write_json(
        settle_env.artifacts / "pbt" / "findings.json",
        {"findings": [a_finding(id="P1", lens="pbt")]},
    )
    settle.write_json(
        settle_env.artifacts / "pbt" / "verdicts.json",
        {"verdicts": [a_verdict(id="P1", severity="critical")]},
    )
    # iteration 2: the pbt steps have no output

    code, emitted = run_settle("2", monkeypatch, capsys)

    assert code == 0
    assert emitted["blocking"] == 0
    assert settle.read_json(settle_env.artifacts / "pbt" / "findings.json") == {
        "findings": [],
        "iteration": 2,
    }
    assert settle.read_json(settle_env.artifacts / "pbt" / "verdicts.json") == {
        "verdicts": [],
        "iteration": 2,
    }


def test_the_iterations_review_result_is_written_to_the_review_files_and_settled(
    settle_env, monkeypatch, capsys
):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    findings = [a_finding(id="F1"), a_finding(id="F2")]
    verdicts = [a_verdict(id="F1", severity="critical"), a_verdict(id="F2", verdict="refuted")]
    the_step(
        settle_env,
        "review",
        {"confirmed": [], "unproven": [], "accepted": [], "blocking": 1,
         "findings": findings, "verdicts": verdicts, "notes": []},
        iteration=2,
    )

    code, emitted = run_settle("2", monkeypatch, capsys)

    assert (code, emitted["blocking"]) == (10, 1)
    assert settle.read_json(settle_env.artifacts / "review" / "findings.json") == {
        "findings": findings, "iteration": 2}
    assert settle.read_json(settle_env.artifacts / "review" / "verdicts.json") == {
        "verdicts": verdicts, "iteration": 2}


def test_a_review_run_that_crashed_writes_no_review_files(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_step(settle_env, "review", {"error": "result step 'review-settle' did not run",
                                    "run_id": "review-1"}, iteration=1)

    code, emitted = run_settle("1", monkeypatch, capsys)

    assert code == 0
    assert not (settle_env.artifacts / "review").exists()
    assert "review: no review files this iteration" in emitted["notes"]


def test_review_verdicts_from_an_earlier_iteration_are_not_trusted(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    settle.write_json(
        settle_env.artifacts / "review" / "findings.json",
        {"findings": [a_finding(id="F1")], "iteration": 1},
    )
    settle.write_json(
        settle_env.artifacts / "review" / "verdicts.json",
        {"verdicts": [a_verdict(id="F1", severity="critical")], "iteration": 1},
    )

    code, emitted = run_settle("2", monkeypatch, capsys)

    assert code == 0
    assert emitted["blocking"] == 0
    assert "review: review files are from iteration 1, not 2" in emitted["notes"]


def test_the_cli_dispatches_settle(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    monkeypatch.setenv("KEEL_INPUT_ITERATION", "1")

    with pytest.raises(SystemExit) as caught:
        settle.cli()

    assert caught.value.code == 0
    assert json.loads(capsys.readouterr().out)["ok"] is True


def test_a_check_written_by_an_earlier_iteration_is_left_out(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    settle.write_json(
        settle_env.artifacts / "checks" / "mutation.json",
        {**a_check(False, ["30.0 % killed"]), "iteration": 1},
    )

    code, emitted = run_settle("2", monkeypatch, capsys)

    assert code == 0
    assert emitted["checks"] == ["verify"]
    assert any("mutation" in note and "iteration 1" in note for note in emitted["notes"])


def test_a_check_of_this_iteration_counts(settle_env, monkeypatch, capsys):
    settle.write_json(
        settle_env.artifacts / "checks" / "gate.json",
        {**a_check(False, ["G1 no ticket"]), "iteration": 2},
    )

    code, emitted = run_settle("2", monkeypatch, capsys)

    assert code == settle.AGAIN
    assert emitted["failing"] == ["gate"]
    assert "G1 no ticket" in (settle_env.artifacts / "feedback.md").read_text()


def test_settle_saves_the_pbt_audit_coverage_for_the_iteration(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_step(
        settle_env,
        "pbt",
        an_audit(
            covered=["src/a.py::parse: round trip"],
            not_covered=["src/a.py::load: writes to disk"],
            weak_properties=["src/a.py::parse: no crash"],
            open_questions=["src/a.py::norm: idempotence rests on the name only"],
        ),
        iteration=2,
    )

    run_settle("2", monkeypatch, capsys)

    assert settle.read_json(settle_env.artifacts / "pbt" / "audit.json") == {
        "state": "ran",
        "reason": "",
        "covered": ["src/a.py::parse: round trip"],
        "not_covered": ["src/a.py::load: writes to disk"],
        "weak_properties": ["src/a.py::parse: no crash"],
        "open_questions": ["src/a.py::norm: idempotence rests on the name only"],
        "iteration": 2,
    }


def test_a_skipped_audit_is_saved_as_skipped(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    the_step(settle_env, "pbt", an_audit(state="skipped", reason="no changed function takes a parameter"),
             iteration=1)

    run_settle("1", monkeypatch, capsys)

    audit = settle.read_json(settle_env.artifacts / "pbt" / "audit.json")
    assert (audit["state"], audit["reason"]) == ("skipped", "no changed function takes a parameter")


def test_an_audit_file_from_another_iteration_is_rewritten_as_an_audit_that_did_not_run(settle_env, monkeypatch, capsys):
    settle.write_json(settle_env.artifacts / "checks" / "verify.json", a_check())
    settle.write_json(settle_env.artifacts / "pbt" / "audit.json", {"state": "ran", "covered": ["old"]})

    run_settle("2", monkeypatch, capsys)

    audit = settle.read_json(settle_env.artifacts / "pbt" / "audit.json")
    assert audit["state"] == "not_run"
    assert audit["covered"] == []
    assert audit["iteration"] == 2


def a_mutation(**override) -> dict:
    result = {
        "state": "done", "reason": "", "configured": True, "score": 50, "threshold": 80,
        "files": ["src/upload.py"], "mutants": {"killed": 1, "survived": 1},
        "survivors": [{"name": "upload.x_retry__mutmut_1", "file": "src/upload.py", "diff": "-3\n+4"}],
        "unjudged": 0, "verdicts": [], "tests": [], "notes": [],
    }
    result.update(override)
    return result


MISSING = {"mutant": "upload.x_retry__mutmut_1", "verdict": "missing_test",
           "reason": "no test retries exactly three times", "test": "tests/test_mut_1.py"}


KILLING_TEST = {"path": "tests/test_mut_1.py", "content": "def test_three():\n    assert retries() == 3\n"}


def test_a_proven_missing_test_in_a_configured_repository_fails_the_iteration(settle_env, monkeypatch, capsys):
    the_step(settle_env, "mutation", a_mutation(verdicts=[MISSING], tests=[KILLING_TEST]), iteration=2)

    code, out = run_settle("2", monkeypatch, capsys)

    assert code == 10
    assert "mutation" in out["failing"]
    feedback = (settle_env.artifacts / "feedback.md").read_text()
    assert "upload.x_retry__mutmut_1" in feedback
    assert "no test retries exactly three times" in feedback
    assert "assert retries() == 3" in feedback
    assert settle.read_json(settle_env.artifacts / "mutation" / "result.json")["iteration"] == 2


def test_a_missing_test_in_a_repository_without_a_mutmut_table_is_advisory(settle_env, monkeypatch, capsys):
    the_step(settle_env, "mutation", a_mutation(configured=False, verdicts=[MISSING], tests=[KILLING_TEST]))

    code, out = run_settle("0", monkeypatch, capsys)

    assert code == 0
    assert "mutation (advisory): 1 surviving mutant needs a test" in out["notes"]


def test_equivalent_mutants_never_block(settle_env, monkeypatch, capsys):
    equivalent = {**MISSING, "verdict": "equivalent", "test": ""}
    the_step(settle_env, "mutation", a_mutation(verdicts=[equivalent]))

    code, _ = run_settle("0", monkeypatch, capsys)

    assert code == 0


def test_a_mutation_run_that_did_not_finish_fails_the_iteration(settle_env, monkeypatch, capsys):
    the_step(settle_env, "mutation", a_mutation(state="not_run", reason="the judge left no verdicts"))

    code, out = run_settle("0", monkeypatch, capsys)

    assert code == 10
    assert "mutation" in out["failing"]
    assert "the judge left no verdicts" in (settle_env.artifacts / "feedback.md").read_text()


def test_a_timeout_and_nothing_to_mutate_block_nothing(settle_env, monkeypatch, capsys):
    for state in ("timeout", "skipped", "nothing"):
        the_step(settle_env, "mutation", a_mutation(state=state, verdicts=[]))

        code, _ = run_settle("0", monkeypatch, capsys)

        assert code == 0, state


def test_a_broken_environment_fails_a_repository_that_asked_for_mutation(settle_env, monkeypatch, capsys):
    the_step(settle_env, "mutation", a_mutation(state="failed_env", reason="uv sync exited 2", verdicts=[]))

    code, out = run_settle("0", monkeypatch, capsys)

    assert code == 10
    assert "mutation" in out["failing"]


def test_a_broken_environment_is_a_note_without_a_mutmut_table(settle_env, monkeypatch, capsys):
    the_step(settle_env, "mutation", a_mutation(state="failed_env", configured=False, reason="uv sync exited 2",
                                                verdicts=[]))

    code, out = run_settle("0", monkeypatch, capsys)

    assert code == 0
    assert "mutation (advisory) did not measure: uv sync exited 2" in out["notes"]


def test_a_proven_missing_test_blocks_after_a_timeout_too(settle_env, monkeypatch, capsys):
    # the cap stops mutmut, not the judge: survivors found before it still count
    the_step(settle_env, "mutation", a_mutation(state="timeout", verdicts=[MISSING], tests=[KILLING_TEST]))

    code, _ = run_settle("0", monkeypatch, capsys)

    assert code == 10
