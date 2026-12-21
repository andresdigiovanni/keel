"""Tests for the review-settle script: the four lenses' findings joined with the verdicts."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

import review_settle as settle

LENS_STEPS = ("review-intent", "review-correctness", "review-tests", "review-design")


@pytest.fixture()
def steps(tmp_path, monkeypatch) -> Path:
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    return tmp_path / "run" / "steps"


def the_step(steps: Path, step: str, output) -> None:
    (steps / step).mkdir(parents=True, exist_ok=True)
    (steps / step / "output.json").write_text(json.dumps(output))


def a_finding(**override) -> dict:
    return {"id": "correctness-1", "lens": "correctness", "title": "the empty list crashes",
            "where": "app.py:3 — f", "trigger": "f([])", "outcome": "IndexError", "fix": "guard",
            **override}


def a_verdict(**override) -> dict:
    return {"id": "correctness-1", "verdict": "confirmed", "evidence": "reproduced — …",
            "severity": "important", **override}


def run(capsys):
    with pytest.raises(SystemExit) as caught:
        settle.main()
    return caught.value.code, json.loads(capsys.readouterr().out)


# the join


def test_confirmed_critical_and_important_findings_block():
    joined = settle.join(
        [a_finding(id="a"), a_finding(id="b"), a_finding(id="c")],
        [a_verdict(id="a", severity="critical"), a_verdict(id="b"), a_verdict(id="c", severity="minor")],
    )
    assert [entry["id"] for entry in joined["confirmed"]] == ["a", "b", "c"]
    assert joined["blocking"] == 2


def test_a_confirmed_finding_carries_its_verdict_severity_and_evidence():
    joined = settle.join([a_finding()], [a_verdict()])
    assert joined["confirmed"] == [
        {**a_finding(), "verdict": "confirmed", "severity": "important", "evidence": "reproduced — …"}
    ]


def test_a_confirmed_finding_without_a_severity_does_not_block():
    assert settle.join([a_finding()], [a_verdict(severity=None)])["blocking"] == 0


def test_a_refuted_finding_is_dropped():
    joined = settle.join([a_finding()], [a_verdict(verdict="refuted", severity="critical")])
    assert joined == {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}


def test_a_finding_a_persons_decision_accepted_is_listed_and_never_blocks():
    joined = settle.join([a_finding()], [a_verdict(verdict="accepted", severity="critical")])
    assert joined["accepted"] == [
        {**a_finding(), "verdict": "accepted", "severity": "critical", "evidence": "reproduced — …"}
    ]
    assert (joined["confirmed"], joined["blocking"]) == ([], 0)


def test_a_finding_with_no_verdict_or_an_unproven_one_is_unproven_and_never_blocks():
    joined = settle.join(
        [a_finding(id="a"), a_finding(id="b")],
        [a_verdict(id="b", verdict="unproven", severity="critical")],
    )
    assert [entry["id"] for entry in joined["unproven"]] == ["a", "b"]
    assert joined["blocking"] == 0


def test_a_verdict_for_a_finding_nobody_reported_is_ignored():
    joined = settle.join([], [a_verdict(id="x", severity="critical")])
    assert joined == {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}


def test_the_first_verdict_for_an_id_wins():
    joined = settle.join([a_finding()], [a_verdict(severity="minor"), a_verdict(severity="critical")])
    assert joined["blocking"] == 0


# the script


def test_every_lens_and_the_verifier_are_joined_into_the_result(steps, capsys):
    findings = [a_finding(id=f"{step}-1", lens=step.removeprefix("review-")) for step in LENS_STEPS]
    for step, finding in zip(LENS_STEPS, findings):
        the_step(steps, step, {"findings": [finding], "cannot_verify": [], "declined": []})
    verdicts = [a_verdict(id="review-tests-1", severity="minor")]
    the_step(steps, "review-verify", {"verdicts": verdicts})

    code, out = run(capsys)

    assert code == 0
    assert out["findings"] == findings
    assert out["verdicts"] == verdicts
    assert [entry["id"] for entry in out["confirmed"]] == ["review-tests-1"]
    assert [entry["id"] for entry in out["unproven"]] == [
        "review-intent-1", "review-correctness-1", "review-design-1"]
    assert (out["accepted"], out["blocking"], out["notes"]) == ([], 0, [])


def test_what_a_lens_could_not_verify_or_set_aside_is_an_open_question_in_lens_order(steps, capsys):
    the_step(steps, "review-design", {"findings": [], "cannot_verify": ["the sizes: no live data"],
                                      "declined": []})
    the_step(steps, "review-correctness", {"findings": [], "cannot_verify": ["whether the suite passes: no run"],
                                           "declined": ["the 13-cell rows: a contract matter"]})
    the_step(steps, "review-verify", {"verdicts": []})

    code, out = run(capsys)

    assert code == 0
    assert out["open_questions"] == [
        {"lens": "correctness", "kind": "cannot_verify", "text": "whether the suite passes: no run"},
        {"lens": "correctness", "kind": "declined", "text": "the 13-cell rows: a contract matter"},
        {"lens": "design", "kind": "cannot_verify", "text": "the sizes: no live data"},
    ]
    assert out["notes"] == ["review-intent: no output (skipped)", "review-tests: no output (skipped)"]


def test_a_blocking_finding_is_counted_and_still_exits_0(steps, capsys):
    the_step(steps, "review-correctness", {"findings": [a_finding()]})
    the_step(steps, "review-verify", {"verdicts": [a_verdict(severity="critical")]})
    code, out = run(capsys)
    assert (code, out["blocking"]) == (0, 1)


def test_a_lens_that_did_not_run_is_a_note(steps, capsys):
    for step in LENS_STEPS[1:]:
        the_step(steps, step, {"findings": []})
    the_step(steps, "review-verify", {"verdicts": []})
    code, out = run(capsys)
    assert code == 0
    assert out["notes"] == ["review-intent: no output (skipped)"]


# the copy review-scope made


def a_copy(temp: Path) -> Path:
    tree = temp / "keel-review-abc123"
    (tree / "code").mkdir(parents=True)
    return tree


def test_the_copy_a_head_was_reviewed_in_is_removed(steps, temp, capsys):
    tree = a_copy(temp)
    the_step(steps, "review-scope", {"dir": str(tree), "base": "b" * 40, "head": "c" * 40, "reason": ""})
    run(capsys)
    assert not tree.exists()


def test_the_copy_a_working_tree_was_reviewed_in_is_removed_too(steps, temp, capsys):
    tree = a_copy(temp)
    the_step(steps, "review-scope", {"dir": str(tree), "base": "b" * 40, "head": "", "reason": ""})
    run(capsys)
    assert not tree.exists()


def test_the_repository_the_change_came_from_is_left_alone(steps, tmp_path, capsys):
    repo = tmp_path / "repo"
    (repo / ".git").mkdir(parents=True)
    the_step(steps, "review-scope", {"dir": str(repo / "keel-review-x"), "base": "b" * 40, "head": "",
                                     "repo": str(repo), "reason": ""})
    run(capsys)
    assert repo.is_dir()


def test_a_directory_outside_the_temporary_directory_is_never_removed(steps, tmp_path, capsys):
    elsewhere = tmp_path / "keel-review-elsewhere"
    elsewhere.mkdir()
    the_step(steps, "review-scope", {"dir": str(elsewhere), "base": "b" * 40, "head": "c" * 40, "reason": ""})
    run(capsys)
    assert elsewhere.is_dir()


def test_an_unresolvable_target_is_an_empty_review_with_the_reason(steps, capsys):
    the_step(steps, "review-resolve", {"repo": "", "base": "", "head": "",
                                       "request": "", "claims": "",
                                       "reason": "give me a change: a pull request, a path, or refs"})
    code, out = run(capsys)
    assert code == 0
    assert (out["findings"], out["verdicts"], out["blocking"]) == ([], [], 0)
    assert out["notes"] == [
        "review-resolve: give me a change: a pull request, a path, or refs",
        *(f"{step}: no output (skipped)" for step in (*LENS_STEPS, "review-verify")),
    ]


def test_no_change_to_review_is_an_empty_review_with_notes(steps, capsys):
    the_step(steps, "review-scope", {"dir": "", "base": "", "head": "", "reason": "no change against HEAD"})
    code, out = run(capsys)
    assert code == 0
    assert (out["findings"], out["verdicts"], out["confirmed"], out["blocking"]) == ([], [], [], 0)
    assert out["notes"] == [
        "review-scope: no change against HEAD",
        *(f"{step}: no output (skipped)" for step in (*LENS_STEPS, "review-verify")),
    ]
