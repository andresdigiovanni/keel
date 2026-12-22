"""Every example workflow runs from its own folder and needs no MCP server:
no node, prompt or script reaches a skill or a script outside it, every
prompt it includes is its own, and the files the workflows share are
identical copies."""

from __future__ import annotations

import re
from pathlib import Path

import pytest
import yaml

EXAMPLES = Path(__file__).resolve().parent
WORKFLOWS = sorted(path.parent for path in EXAMPLES.glob("*/workflow.yaml"))

# a reach into the user's home or another tool's configuration, however the
# path is spelled: a `~/` string, `Path.home()`, `expanduser`, `$HOME`, an
# absolute home path, or the folder name of a skill or agent configuration
OUTSIDE = re.compile(
    r"~/|Path\.home\(\)|expanduser|\bHOME\b|/Users/|/home/|\.agents\b|\.claude\b|\.omp\b|skill://"
)
# what may reach the home folder, and why
ALLOWED = (
    # keel's own home: the run's worktrees live there
    re.compile(r"\.keel\b"),
    # a path the person gives as an input: the request file, the target
    re.compile(r"Path\((stripped|location|text)\)\.expanduser\(\)"),
)
MCP_KEY = re.compile(r"^mcp:", re.M)
SKILLS_KEY = re.compile(r"^skills:", re.M)
INCLUDE = re.compile(r"""\{%-?\s*include\s+["']([^"']+)["']""")
# the files several workflows carry, each copy identical
SHARED = {
    "resolve.py": [EXAMPLES / name / "nodes" / f"{name}-resolve" / "resolve.py"
                   for name in ("review", "pbt", "mutation")],
}


def sources(workflow: Path) -> list[Path]:
    """The files keel reads or runs: the workflow, its nodes and its shared prompts."""
    return [workflow / "workflow.yaml"] + sorted(
        path
        for folder in ("nodes", "shared")
        for path in (workflow / folder).rglob("*")
        if path.is_file() and "__pycache__" not in path.parts
    )


def lines(workflow: Path, pattern: re.Pattern) -> list[str]:
    return [
        f"{path.relative_to(EXAMPLES)}:{number}: {line.strip()}"
        for path in sources(workflow)
        for number, line in enumerate(path.read_text(errors="replace").splitlines(), 1)
        if pattern.search(line)
    ]


@pytest.mark.parametrize("workflow", WORKFLOWS, ids=lambda path: path.name)
def test_no_file_reaches_a_skill_or_script_outside_the_workflow(workflow):
    hits = [hit for hit in lines(workflow, OUTSIDE) if not any(allowed.search(hit) for allowed in ALLOWED)]

    assert hits == []


@pytest.mark.parametrize("workflow", WORKFLOWS, ids=lambda path: path.name)
def test_no_node_needs_an_mcp_server_or_loads_a_skill(workflow):
    nodes = [path.relative_to(EXAMPLES) for path in (workflow / "nodes").glob("*/NODE.md")
             if MCP_KEY.search(path.read_text()) or SKILLS_KEY.search(path.read_text())]

    assert nodes == []


@pytest.mark.parametrize("workflow", WORKFLOWS, ids=lambda path: path.name)
def test_every_included_prompt_is_a_file_of_the_workflow(workflow):
    missing = [
        f"{path.relative_to(EXAMPLES)}: {target}"
        for path in sources(workflow)
        for target in INCLUDE.findall(path.read_text(errors="replace"))
        if not (workflow / target).resolve().is_relative_to(workflow) or not (workflow / target).is_file()
    ]

    assert missing == []


def test_the_implement_prompt_carries_the_testing_rules():
    prompt = (EXAMPLES / "implement" / "nodes" / "implement" / "NODE.md").read_text()

    assert "shared/testing.md" in INCLUDE.findall(prompt)


@pytest.mark.parametrize("name", sorted(SHARED))
def test_a_shared_file_is_the_same_in_every_workflow(name):
    first, *others = SHARED[name]

    assert [path.read_bytes() == first.read_bytes() for path in others] == [True] * len(others)


@pytest.mark.parametrize("name", ["review", "pbt", "mutation"])
def test_a_target_that_cannot_be_resolved_ends_the_run(name):
    """keel parks a run on an exit no dependent step consumes: the settle
    step has to need the resolve step whose `blocked` it handles."""
    steps = {step["id"]: step for step in yaml.safe_load((EXAMPLES / name / "workflow.yaml").read_text())["steps"]}

    assert f"{name}-resolve" in steps[f"{name}-settle"]["needs"]


@pytest.mark.parametrize("node", ["pbt/nodes/pbt", "pbt/nodes/pbt-verify", "mutation/nodes/mutation-judge"])
def test_an_agent_inside_the_audited_copy_does_not_load_its_instructions(node):
    frontmatter = yaml.safe_load((EXAMPLES / node / "NODE.md").read_text().split("---\n")[1])

    assert frontmatter["context_files"] is False
