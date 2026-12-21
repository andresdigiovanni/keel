"""`commit.git_run_base`: the commit a run's change is measured from."""

from __future__ import annotations
import subprocess
from pathlib import Path
import commit


def sh(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=True)
    return done.stdout.strip()


def test_without_origin_the_base_is_the_fork_point_from_the_local_default_branch(
    tmp_path,
):
    sh("init", "-b", "main", str(tmp_path), cwd=tmp_path)
    sh("config", "user.email", "t@example.com", cwd=tmp_path)
    sh("config", "user.name", "T", cwd=tmp_path)
    for message in ("init", "second"):
        (tmp_path / "a.txt").write_text(message)
        sh("add", "-A", cwd=tmp_path)
        sh("commit", "-m", message, cwd=tmp_path)
    fork = sh("rev-parse", "HEAD", cwd=tmp_path)
    sh("checkout", "-b", "feat/x", cwd=tmp_path)
    (tmp_path / "b.txt").write_text("change")
    sh("add", "-A", cwd=tmp_path)
    sh("commit", "-m", "change", cwd=tmp_path)

    assert commit.git_run_base(tmp_path, {"default_branch": "main"}) == fork
