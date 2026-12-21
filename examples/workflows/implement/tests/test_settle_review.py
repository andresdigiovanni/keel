"""Tests for settle.join and settle.settle: the review files joined.

The reviewers' findings and the verifier's verdicts are joined: a
confirmed critical or important finding blocks; a finding without a
verdict is unproven — listed in the feedback, never blocking; a refuted
finding is dropped.
"""

from __future__ import annotations
from types import SimpleNamespace
import pytest
from samples import a_finding, a_verdict
import settle


@pytest.fixture()
def review_env(tmp_path, monkeypatch):
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    return SimpleNamespace(artifacts=artifacts)


def test_confirmed_critical_and_important_findings_block():
    joined = settle.join(
        [a_finding(id="F1"), a_finding(id="F2")],
        [a_verdict(id="F1", severity="critical"), a_verdict(id="F2", severity="important")],
    )

    assert joined["blocking"] == 2


def test_a_confirmed_minor_finding_is_confirmed_but_not_blocking():
    joined = settle.join([a_finding()], [a_verdict(severity="minor")])

    assert [finding["id"] for finding in joined["confirmed"]] == ["F1"]
    assert joined["confirmed"][0]["severity"] == "minor"
    assert joined["blocking"] == 0


def test_a_confirmed_finding_without_a_severity_does_not_block():
    joined = settle.join([a_finding()], [a_verdict(severity=None)])

    assert joined["confirmed"] == [
        {**a_finding(), "verdict": "confirmed", "severity": None, "evidence": "ran the failing case"}
    ]
    assert joined["blocking"] == 0


def test_a_refuted_finding_is_ignored():
    joined = settle.join([a_finding()], [a_verdict(verdict="refuted", severity="critical")])

    assert joined == {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}


def test_a_finding_a_persons_decision_accepted_is_listed_and_never_blocks():
    joined = settle.join(
        [a_finding()],
        [a_verdict(verdict="accepted", severity="important", evidence="D3: rename only")],
    )

    assert joined["blocking"] == 0
    assert joined["confirmed"] == []
    assert joined["accepted"] == [
        {**a_finding(), "verdict": "accepted", "severity": "important", "evidence": "D3: rename only"}
    ]


def test_a_finding_with_no_verdict_is_unproven_and_never_blocks():
    joined = settle.join([a_finding(id="F7")], [])

    assert joined["unproven"] == [a_finding(id="F7")]
    assert joined["blocking"] == 0


def test_an_unproven_verdict_keeps_the_finding_unproven():
    joined = settle.join([a_finding()], [a_verdict(verdict="unproven", severity="critical")])

    assert joined["unproven"] == [a_finding()]
    assert joined["blocking"] == 0


def test_a_verdict_for_a_finding_nobody_reported_is_ignored():
    joined = settle.join([], [a_verdict(id="FX", severity="critical")])

    assert joined == {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}


def test_settle_joins_the_written_review_files(review_env):
    settle.write_json(
        review_env.artifacts / "review" / "findings.json",
        {"findings": [a_finding(id="F1"), a_finding(id="F2")]},
    )
    settle.write_json(
        review_env.artifacts / "review" / "verdicts.json",
        {
            "verdicts": [
                a_verdict(id="F1", severity="important"),
                a_verdict(id="F2", verdict="refuted", severity="critical"),
            ]
        },
    )

    assert settle.settle(review_env.artifacts) == {
        "confirmed": [
            {
                **a_finding(id="F1"),
                "verdict": "confirmed",
                "severity": "important",
                "evidence": "ran the failing case",
            }
        ],
        "unproven": [],
        "accepted": [],
        "blocking": 1,
    }


def test_settle_ignores_written_review_files_from_another_iteration(review_env):
    settle.write_json(
        review_env.artifacts / "review" / "findings.json",
        {"findings": [a_finding(id="F1")], "iteration": 1},
    )
    settle.write_json(
        review_env.artifacts / "review" / "verdicts.json",
        {"verdicts": [a_verdict(id="F1", severity="critical")], "iteration": 1},
    )

    joined = settle.settle(review_env.artifacts, iteration=2)

    assert joined == {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0}


def test_settle_joins_written_review_files_of_the_same_iteration(review_env):
    settle.write_json(
        review_env.artifacts / "review" / "findings.json",
        {"findings": [a_finding(id="F1")], "iteration": 2},
    )
    settle.write_json(
        review_env.artifacts / "review" / "verdicts.json",
        {"verdicts": [a_verdict(id="F1", severity="critical")], "iteration": 2},
    )

    joined = settle.settle(review_env.artifacts, iteration=2)

    assert joined["blocking"] == 1


def test_written_review_files_without_an_iteration_marker_are_trusted(review_env):
    settle.write_json(
        review_env.artifacts / "review" / "findings.json",
        {"findings": [a_finding(id="F1")]},
    )
    settle.write_json(
        review_env.artifacts / "review" / "verdicts.json",
        {"verdicts": [a_verdict(id="F1", severity="critical")]},
    )

    joined = settle.settle(review_env.artifacts, iteration=2)

    assert joined["blocking"] == 1
