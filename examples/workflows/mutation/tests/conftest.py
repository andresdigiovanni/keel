"""The mutation workflow's scripts, importable by their file name."""

import sys
import tempfile
from pathlib import Path

import pytest

NODES = Path(__file__).resolve().parent.parent / "nodes"
sys.path[:0] = [str(NODES / "mutation-scope"), str(NODES / "mutation-run"), str(NODES / "mutation-settle")]


@pytest.fixture(autouse=True)
def temp(tmp_path, monkeypatch) -> Path:
    """A temporary directory of the test's own, where the scripts' `TMPDIR`
    points."""
    path = tmp_path / "tmp"
    path.mkdir()
    monkeypatch.setenv("TMPDIR", str(path))
    monkeypatch.setattr(tempfile, "tempdir", None)
    return path
