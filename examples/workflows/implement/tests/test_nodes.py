"""Every script node runs the way keel launches it: its `script:` file,
executed on its own, with nothing of another node on its path."""

from __future__ import annotations

import json
import os
import re
import subprocess
from pathlib import Path

import pytest

NODES = Path(__file__).resolve().parent.parent / "nodes"
SCRIPT_NODES = sorted(
    node for node in NODES.iterdir() if re.search(r"^type: script$", (node / "NODE.md").read_text(), re.M)
)


def script_of(node: Path) -> Path:
    return node / re.search(r"^script: (\S+)$", (node / "NODE.md").read_text(), re.M).group(1)


@pytest.mark.parametrize("node", SCRIPT_NODES, ids=lambda node: node.name)
def test_a_script_node_run_on_its_own_answers_with_one_json_object(node, tmp_path):
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    env = {name: value for name, value in os.environ.items() if not name.startswith("KEEL_")}
    env["KEEL_ARTIFACTS"] = str(artifacts)
    work = tmp_path / "repo"
    subprocess.run(["git", "init", "-q", str(work)], check=True)

    done = subprocess.run([str(script_of(node))], cwd=work, env=env, capture_output=True, text=True,
                          check=False, timeout=120)

    lines = done.stdout.splitlines()
    assert len(lines) == 1, done.stderr
    assert isinstance(json.loads(lines[0]), dict)
