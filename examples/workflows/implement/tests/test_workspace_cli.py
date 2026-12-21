"""cli(): a crash is still one JSON object, exit 2."""

from __future__ import annotations
import json
import pytest
import workspace


def test_a_command_that_crashes_prints_json_not_a_traceback(capsys, monkeypatch, tmp_path):
    monkeypatch.setenv("KEEL_ARTIFACTS", str(tmp_path / "artifacts"))  # no facts.json
    with pytest.raises(SystemExit) as caught:
        workspace.cli()
    assert caught.value.code == 2
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["ok"] is False
    assert "workspace" in emitted["error"]
