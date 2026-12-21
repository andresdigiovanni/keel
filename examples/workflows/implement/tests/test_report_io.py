"""Unit tests for the io helpers."""

from __future__ import annotations
import pytest
import report


@pytest.fixture()
def step_store(tmp_path, monkeypatch):
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    return tmp_path


def test_step_output_reads_a_non_loop_step_output(step_store):
    report.write_json(step_store / "steps" / "intake" / "output.json", {"mode": "text"})
    assert report.step_output("intake") == {"mode": "text"}


def test_step_output_reads_a_loop_iteration_step_output(step_store):
    report.write_json(step_store / "steps" / "build.2" / "output.json", {"iteration": 2})
    assert report.step_output("build", 2) == {"iteration": 2}


def test_step_output_reads_iteration_zero_as_the_bare_step(step_store):
    report.write_json(step_store / "steps" / "prepare" / "output.json", {"ref": "#1"})
    assert report.step_output("prepare", 0) == {"ref": "#1"}


def test_step_output_returns_none_when_the_step_has_no_output(step_store):
    report.write_json(step_store / "steps" / "other" / "output.json", {"mode": "text"})
    assert report.step_output("intake") is None
