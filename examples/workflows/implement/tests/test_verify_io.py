"""Unit tests for the io helpers."""

from __future__ import annotations
import json
import pytest
import verify


def test_artifacts_returns_the_keel_artifacts_path_and_creates_it(monkeypatch, tmp_path):
    target = tmp_path / "artifacts"
    monkeypatch.setenv("KEEL_ARTIFACTS", str(target))
    assert verify.artifacts() == target
    assert target.is_dir()


def test_artifacts_creates_missing_parent_directories(monkeypatch, tmp_path):
    target = tmp_path / "run" / "artifacts"
    monkeypatch.setenv("KEEL_ARTIFACTS", str(target))
    assert verify.artifacts() == target
    assert target.is_dir()


def test_write_json_then_read_json_round_trips_an_object(tmp_path):
    obj = {"ref": "#123", "branch": "keel/123-retry"}
    verify.write_json(tmp_path / "intake.json", obj)
    assert verify.read_json(tmp_path / "intake.json") == obj


def test_write_json_creates_missing_parent_directories(tmp_path):
    path = tmp_path / "steps" / "intake" / "output.json"
    verify.write_json(path, {"ok": True})
    assert json.loads(path.read_text()) == {"ok": True}


@pytest.mark.parametrize(
    ("text", "expected"),
    [("a\nb\nc\n", "b\nc"), ("only\n", "only"), (None, ""), ("", "")],
)
def test_tail_keeps_the_last_lines_of_the_stripped_text(text, expected):
    assert verify.tail(text, 2) == expected


def test_emit_prints_one_json_object_and_exits_with_the_code(capsys):
    with pytest.raises(SystemExit) as caught:
        verify.emit({"listing": "id | about"}, 10)
    assert caught.value.code == 10
    assert json.loads(capsys.readouterr().out) == {"listing": "id | about"}


def test_emit_defaults_to_exit_code_zero(capsys):
    with pytest.raises(SystemExit) as caught:
        verify.emit({"ok": True})
    assert caught.value.code == 0


def test_command_env_keeps_the_run_s_env_and_drops_the_scripts_own_virtualenv(monkeypatch):
    monkeypatch.setenv("VIRTUAL_ENV", "/pkg/.venv")
    monkeypatch.setenv("KEPT", "yes")
    env = verify.command_env({})
    assert env["KEPT"] == "yes"
    assert "VIRTUAL_ENV" not in env
