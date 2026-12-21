"""Tests for the record node: decisions reach decisions.md."""

from __future__ import annotations
import json
import pytest
import record


@pytest.fixture()
def store(tmp_path, monkeypatch):
    """A keel run store: `artifacts` beside `steps`."""
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    (tmp_path / "steps").mkdir()
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    return artifacts


def write_output(artifacts, name, obj):
    directory = artifacts.parent / "steps" / name
    directory.mkdir()
    (directory / "output.json").write_text(json.dumps(obj))


def test_an_approval_comment_lands_in_decisions_md_under_its_step(store):
    write_output(store, "approve", {"comment": "D1: use the stdlib retry"})

    record.record(store, ["approve"], 0)

    assert (store / "decisions.md").read_text() == "## approve\n\nD1: use the stdlib retry\n\n"


def test_each_implement_decision_is_recorded_on_its_own_line(store):
    write_output(store, "implement.2", {"summary": "s", "decisions": ["kept the old name", "used the stdlib"]})

    record.record(store, ["implement"], 2)

    lines = (store / "decisions.md").read_text().splitlines()
    assert lines[0] == "## implement (iteration 2)"
    assert "kept the old name" in lines
    assert "used the stdlib" in lines


def test_an_agent_never_exempts_its_own_change_from_the_red_proof(store):
    write_output(store, "implement.1", {"summary": "s", "decisions": [
        "Test-Exempt: config only",
        "kept the old name\n  Test-Exempt: smuggled on a second line",
    ]})

    record.record(store, ["implement"], 1)

    text = (store / "decisions.md").read_text()
    assert "Test-Exempt" not in text
    assert "kept the old name" in text


def test_a_persons_test_exempt_answer_is_recorded_as_written(store):
    write_output(store, "decide.2", {"comment": "Test-Exempt: timeout marks only"})

    record.record(store, ["decide"], 2)

    assert "Test-Exempt: timeout marks only" in (store / "decisions.md").read_text().splitlines()


def test_records_append_to_what_earlier_steps_wrote(store):
    (store / "decisions.md").write_text("## approve\n\nD1: yes\n\n")
    write_output(store, "decide.1", {"comment": "keep the timeout at 30 s"})

    record.record(store, ["decide"], 1)

    assert (store / "decisions.md").read_text() == (
        "## approve\n\nD1: yes\n\n## decide (iteration 1)\n\nkeep the timeout at 30 s\n\n"
    )


def test_a_skipped_step_an_empty_comment_and_no_decisions_record_nothing(store):
    write_output(store, "approve", {"comment": None})
    write_output(store, "implement.1", {"summary": "s", "decisions": []})

    result = record.record(store, ["approve", "decide", "implement"], 1)

    assert not (store / "decisions.md").exists()
    assert result["recorded"] == 0


def test_the_record_command_reads_its_steps_and_iteration_from_the_inputs(store, monkeypatch, capsys):
    write_output(store, "implement.3", {"summary": "s", "decisions": ["one", "two"]})
    write_output(store, "decide.3", {"comment": "go"})
    monkeypatch.setenv("KEEL_INPUT_STEPS", "implement decide")
    monkeypatch.setenv("KEEL_INPUT_ITERATION", "3")

    with pytest.raises(SystemExit) as caught:
        record.cli()

    assert caught.value.code == 0
    assert json.loads(capsys.readouterr().out) == {"recorded": 3}
    text = (store / "decisions.md").read_text()
    assert text.index("one") < text.index("go")
