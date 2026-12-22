"""Tests for verify.run: the suite, red proof, lint, hooks and scope checks.

The repositories are real git repos in tmp_path; the suite runs through
`<sys.executable> -m pytest -q` (pytest is the test run's own dependency);
`verify` holds every check in one run and reports each failing one.
"""

from __future__ import annotations
import json
import os
import subprocess
import sys
from pathlib import Path
import pytest
import verify


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=True
    )
    return done.stdout.strip()


def a_spec(paths: list[str], surfaces: list[str] | None = None) -> dict:
    """A minimal spec whose tasks touch `paths` and expose `surfaces`."""
    return {
        "summary": "a change",
        "requirements": [
            {"id": "R1", "text": "the thing", "quote": "do the thing", "cases": []}
        ],
        "surfaces": [
            {"name": name, "requirement": "R1"} for name in (surfaces or [])
        ],
        "decisions": [],
        "tasks": [
            {
                "n": 1,
                "name": "the change",
                "files": [{"path": path, "action": "modify"} for path in paths],
                "commit_subject": "feat: the change",
                "commit_why": "the request asks",
                "requirements": ["R1"],
            }
        ],
        "forecast_lines": 400,
        "dependencies": [],
        "followups": [],
    }


def make_repo(path: Path) -> Path:
    """A repo with a passing baseline suite."""
    path.mkdir(parents=True)
    git("init", "-b", "main", cwd=path)
    git("config", "user.email", "t@example.com", cwd=path)
    git("config", "user.name", "T", cwd=path)
    (path / "src").mkdir()
    (path / "src" / "mod.py").write_text("def helper():\n    pass\n")
    (path / "tests").mkdir()
    (worktest := path / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() is None\n"
    )
    git("add", "-A", cwd=path)
    git("commit", "-m", "init", cwd=path)
    return path


def suite_cmd() -> str:
    return f"{sys.executable} -m pytest -q"


def a_facts(**override) -> dict:
    result = {
        "root": "",
        "default_branch": "main",
        "ref": "",
        "branch": "feat/demo",
        "mutmut": False,
        "python": True,
        "test_cmd": suite_cmd(),
        "lint_cmd": "",
        "setup_cmd": "",
    }
    result.update(override)
    return result


def a_baseline(**override) -> dict:
    result = {"cmd": suite_cmd(), "code": 0, "red": [], "summary": ""}
    result.update(override)
    return result


@pytest.fixture()
def artifacts(tmp_path, monkeypatch):
    target = tmp_path / "run" / "artifacts"
    monkeypatch.setenv("KEEL_ARTIFACTS", str(target))
    target.mkdir(parents=True)
    return target


def run_verify(
    work: Path,
    artifacts: Path,
    facts: dict | None = None,
    baseline: dict | None = None,
    spec: dict | None = None,
    decisions: str = "",
) -> dict:
    """verify.run over `work`'s uncommitted change against HEAD."""
    return verify.run(
        work,
        facts or a_facts(),
        baseline or a_baseline(),
        spec or a_spec(["src/mod.py"]),
        decisions,
    )


def test_a_change_with_tests_passing_every_check_is_ok(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )

    result = run_verify(work, artifacts, spec=a_spec(["src/mod.py", "tests/test_mod.py"]))

    assert result["ok"] is True
    assert result["problems"] == []
    assert set(result["detail"]["checks"]) == {"suite", "red-proof", "scope", "hooks"}
    assert verify.read_json(artifacts / "checks" / "verify.json") == result


def test_the_suite_record_keeps_pytests_result_line_without_its_time(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )

    result = run_verify(work, artifacts, spec=a_spec(["src/mod.py", "tests/test_mod.py"]))

    assert result["detail"]["checks"]["suite"]["summary"] == "1 passed"


def test_the_command_prints_the_result_and_writes_checks_verify_json(
    tmp_path, monkeypatch, capsys, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    verify.write_json(artifacts / "facts.json", a_facts())
    verify.write_json(artifacts / "baseline.json", a_baseline())
    verify.write_json(
        artifacts / "spec.json", a_spec(["src/mod.py", "tests/test_mod.py"])
    )
    monkeypatch.setenv("KEEL_WORKDIR", str(work))

    with pytest.raises(SystemExit) as caught:
        verify.cli()

    assert caught.value.code == 0
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["ok"] is True
    assert verify.read_json(artifacts / "checks" / "verify.json") == emitted


def test_a_failing_new_test_fails_the_suite_check(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 99\n"
    )

    result = run_verify(work, artifacts, spec=a_spec(["tests/test_mod.py"]))

    assert result["ok"] is False
    assert result["problems"] == [
        "suite: tests/test_mod.py::test_helper is not in the baseline"
    ]
    assert result["detail"]["checks"]["suite"]["red"] == [
        "tests/test_mod.py::test_helper"
    ]


def test_a_non_zero_exit_with_no_red_id_is_a_problem_with_the_output_tail(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    pass\n# touched\n")

    result = run_verify(
        work,
        artifacts,
        facts=a_facts(test_cmd="echo boom >&2; exit 3"),
        baseline=a_baseline(cmd="echo boom >&2; exit 3", code=3),
    )

    assert result["ok"] is False
    assert result["problems"] == [
        "suite: exit 3 with no test id — boom",
        "no test in the change",
    ]


def test_a_baseline_red_test_stays_red_without_a_problem(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    # the base already holds a broken test the baseline records as red
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\n"
        "def test_helper():\n    assert helper() is None\n\n\n"
        "def test_known_broken():\n    assert 1 == 2\n"
    )
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    # the change implements the behavior and proves it with a new test
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\n"
        "def test_helper():\n    assert helper() == 1\n\n\n"
        "def test_known_broken():\n    assert 1 == 2\n\n\n"
        "def test_new():\n    assert helper() is not None\n"
    )
    baseline = a_baseline(
        code=1, red=["tests/test_mod.py::test_known_broken"], summary=""
    )

    result = run_verify(
        work,
        artifacts,
        baseline=baseline,
        spec=a_spec(["src/mod.py", "tests/test_mod.py"]),
    )

    assert result["ok"] is True
    assert result["problems"] == []


def test_a_new_test_that_fails_with_an_assertion_error_proves_the_work(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    # the change: helper grows a return value, both tests updated to match
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    (work / "tests" / "test_new.py").write_text(
        "from src.mod import helper\n\n\ndef test_new():\n    assert helper() is not None\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_mod.py", "tests/test_new.py"])
    spec["tasks"][0]["files"] = [
        {"path": "src/mod.py", "action": "modify"},
        {"path": "tests/test_mod.py", "action": "modify"},
        {"path": "tests/test_new.py", "action": "create"},
    ]

    result = run_verify(work, artifacts, spec=spec)

    # at the base helper() is None, so test_new fails with an assertion
    # error — the proof the work was needed
    assert result["ok"] is True
    assert result["problems"] == []


def test_a_new_test_that_fails_with_an_import_error_does_not_prove_the_work(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_new.py").write_text(
        "from src.newmod import thing\n\n\ndef test_new():\n    assert thing() == 1\n"
    )
    spec = a_spec(["tests/test_new.py", "src/newmod.py"])
    spec["tasks"][0]["files"] = [
        {"path": "tests/test_new.py", "action": "create"},
        {"path": "src/newmod.py", "action": "create"},
    ]

    result = run_verify(work, artifacts, spec=spec)

    # copied onto the base the test cannot even import: no proof
    assert result["ok"] is False
    assert any(
        problem.startswith("red proof:") for problem in result["problems"]
    )


def test_a_change_with_no_test_file_and_no_exempt_decision_is_a_problem(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    pass  # touched\n")

    result = run_verify(work, artifacts)

    assert result["ok"] is False
    assert "no test in the change" in result["problems"]
    assert result["detail"]["checks"]["red-proof"] == {
        "problem": "no test in the change"
    }


def test_a_change_with_no_test_file_and_an_exempt_decision_is_not_a_problem(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    pass  # touched\n")

    result = run_verify(work, artifacts, decisions="Test-Exempt: docs only\n")

    assert result["ok"] is True
    assert result["problems"] == []


def test_a_test_exempt_decision_skips_the_red_proof(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "newmod.py").write_text("def thing():\n    return 1\n")
    (work / "tests" / "test_new.py").write_text(
        "from src.newmod import thing\n\n\ndef test_new():\n    assert thing() == 1\n"
    )
    spec = a_spec(
        ["src/newmod.py", "tests/test_new.py"], surfaces=["newmod.thing"]
    )
    spec["tasks"][0]["files"] = [
        {"path": "src/newmod.py", "action": "create"},
        {"path": "tests/test_new.py", "action": "create"},
    ]

    result = run_verify(work, artifacts, spec=spec, decisions="Test-Exempt: smoke\n")

    # the new module cannot exist at the base, so the proof is exempt
    assert result["ok"] is True
    assert result["detail"]["checks"]["red-proof"] == {"exempt": "smoke"}


def test_a_baseline_red_inside_the_copied_test_file_is_not_proof(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    # the base holds a broken test the baseline records as red
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\n"
        "def test_helper():\n    assert helper() is None\n\n\n"
        "def test_known_broken():\n    assert 1 == 2\n"
    )
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    # the change adds a test that already passes at the base commit
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\n"
        "def test_helper():\n    assert helper() is None\n\n\n"
        "def test_known_broken():\n    assert 1 == 2\n\n\n"
        "def test_new():\n    assert callable(helper)\n"
    )
    baseline = a_baseline(
        code=1, red=["tests/test_mod.py::test_known_broken"], summary=""
    )

    result = run_verify(
        work, artifacts, baseline=baseline, spec=a_spec(["tests/test_mod.py"])
    )

    # the only red at the base is the baseline's own broken test: the
    # failure is real but proves nothing about this change
    assert result["ok"] is False
    assert any(
        problem.startswith("red proof:") for problem in result["problems"]
    )


def test_a_still_green_new_test_fails_the_red_proof(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    # the change only touches a comment; the new test asserts what already
    # holds at the base commit, so it proves nothing about the change
    (work / "src" / "mod.py").write_text("def helper():\n    pass  # touched\n")
    (work / "tests" / "test_new.py").write_text(
        "from src.mod import helper\n\n\ndef test_new():\n    assert callable(helper)\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_new.py"])
    spec["tasks"][0]["files"] = [
        {"path": "src/mod.py", "action": "modify"},
        {"path": "tests/test_new.py", "action": "create"},
    ]

    result = run_verify(work, artifacts, spec=spec)

    assert result["ok"] is False
    assert any(
        problem.startswith("red proof:") for problem in result["problems"]
    )


def test_the_red_proof_runs_the_setup_command_in_the_base_copy_first(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    # the suite needs a file only the setup command creates (an ignored
    # artifact, as `uv sync` creates `.venv`); the base copy starts without it
    (work / ".gitignore").write_text("generated.py\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "ignore the generated module", cwd=work)
    (work / "generated.py").write_text("X = 1\n")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    (work / "tests" / "test_new.py").write_text(
        "import generated\nfrom src.mod import helper\n\n\n"
        "def test_new():\n    assert helper() == generated.X\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_mod.py", "tests/test_new.py"])
    facts = a_facts(setup_cmd="printf 'X = 1\\n' > generated.py")

    result = run_verify(work, artifacts, facts=facts, spec=spec)

    assert result["problems"] == []


def test_a_failing_setup_in_the_base_copy_is_a_red_proof_problem_naming_it(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_mod.py"])
    facts = a_facts(setup_cmd="echo no lockfile >&2; exit 3")

    result = run_verify(work, artifacts, facts=facts, spec=spec)

    assert result["ok"] is False
    red_proof = [p for p in result["problems"] if p.startswith("red proof:")]
    assert len(red_proof) == 1
    assert "could not run at the base" in red_proof[0]
    assert "setup exit 3" in red_proof[0]
    assert "no lockfile" in red_proof[0]


def test_an_assertion_failure_above_the_output_tail_still_proves_the_work(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    # one test fails at the base by its assertion; twenty more, run after
    # it, fail otherwise, and their summary lines fill the output's tail
    others = "".join(
        f"\n\ndef test_z{index:02}():\n    raise RuntimeError('x')\n" for index in range(20)
    )
    (work / "tests" / "test_new.py").write_text(
        "from src.mod import helper\n\n\ndef test_a():\n    assert helper() == 1\n" + others
    )
    spec = a_spec(["src/mod.py", "tests/test_mod.py", "tests/test_new.py"])

    result = run_verify(work, artifacts, spec=spec)

    red_proof = [problem for problem in result["problems"] if problem.startswith("red proof:")]
    assert red_proof == []
    assert "tests/test_new.py::test_a" in result["detail"]["checks"]["red-proof"]["red"]


def test_a_new_surface_the_base_cannot_import_proves_the_work(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\ndef multiply(a, b):\n    return a * b\n"
    )
    # the spec's form: the new name imported at the top of the file, so at
    # the base the file fails to collect instead of failing an assertion
    (work / "tests" / "test_new.py").write_text(
        "from src.mod import multiply\n\n\ndef test_multiply():\n    assert multiply(2, 3) == 6\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_new.py"], surfaces=["src.mod.multiply"])

    result = run_verify(work, artifacts, spec=spec)

    assert [p for p in result["problems"] if p.startswith("red proof:")] == []
    assert result["detail"]["checks"]["red-proof"]["red"] == ["tests/test_new.py"]


def test_a_new_module_of_the_spec_the_base_cannot_import_proves_the_work(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "ops.py").write_text("def multiply(a, b):\n    return a * b\n")
    (work / "tests" / "test_ops.py").write_text(
        "from src.ops import multiply\n\n\ndef test_multiply():\n    assert multiply(2, 3) == 6\n"
    )
    spec = a_spec(["tests/test_ops.py"], surfaces=["src.ops.multiply"])
    spec["tasks"][0]["files"].append({"path": "src/ops.py", "action": "create"})

    result = run_verify(work, artifacts, spec=spec)

    assert [p for p in result["problems"] if p.startswith("red proof:")] == []
    assert result["detail"]["checks"]["red-proof"]["red"] == ["tests/test_ops.py"]


def test_a_missing_import_that_is_no_surface_of_the_spec_proves_nothing(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\ndef multiply(a, b):\n    return a * b\n"
    )
    (work / "tests" / "test_new.py").write_text(
        "from src.mod import multiply\n\n\ndef test_multiply():\n    assert multiply(2, 3) == 6\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_new.py"], surfaces=["src.mod.divide"])

    result = run_verify(work, artifacts, spec=spec)

    assert any(p.startswith("red proof:") for p in result["problems"])


def test_a_failing_lint_command_fails_the_lint_check(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    pass\n# touched\n")

    result = run_verify(work, artifacts, facts=a_facts(lint_cmd="exit 7"))

    assert result["ok"] is False
    assert any(
        problem.startswith("lint: exit 7") for problem in result["problems"]
    )
    assert result["detail"]["checks"]["lint"]["cmd"] == "exit 7"


def test_no_lint_command_skips_the_lint_check(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    pass\n# touched\n")

    result = run_verify(
        work, artifacts, decisions="Test-Exempt: refactor only\n"
    )

    assert result["ok"] is True
    assert "lint" not in result["detail"]["checks"]


def fake_pre_commit(tmp_path: Path, monkeypatch, output: str, code: int) -> Path:
    """`pre-commit` on PATH: logs each call's arguments, prints `output`, exits `code`."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    log = tmp_path / "pre-commit.log"
    script = bin_dir / "pre-commit"
    script.write_text(f'#!/bin/sh\necho "$@" >> {log}\nprintf %s "$FAKE_OUT"\nexit {code}\n')
    script.chmod(0o755)
    monkeypatch.setenv("FAKE_OUT", output)
    monkeypatch.setenv("PATH", f"{bin_dir}{os.pathsep}{os.environ['PATH']}")
    return log


FAILED_HOOK = "{id}...Failed\n- hook id: {id}\n- exit code: 1\n"


def with_hooks_config(work: Path) -> None:
    """The repository's own `.pre-commit-config.yaml`, in its base commit."""
    (work / ".pre-commit-config.yaml").write_text("repos: []\n")
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)


def test_the_repository_s_hooks_run_with_its_config_over_the_changed_files(tmp_path, artifacts, monkeypatch):
    work = make_repo(tmp_path / "repo")
    with_hooks_config(work)
    log = fake_pre_commit(tmp_path, monkeypatch, FAILED_HOOK.format(id="ruff"), 1)
    (work / "src" / "mod.py").write_text("def helper():\n    pass\n# touched\n")

    result = run_verify(work, artifacts, decisions="Test-Exempt: comment only\n")

    assert log.read_text().split() == ["run", "--config", ".pre-commit-config.yaml", "--files", "src/mod.py"]
    assert any(problem.startswith("hooks: ruff fails") for problem in result["problems"])
    assert result["detail"]["checks"]["hooks"]["ok"] is False


def test_a_hook_that_already_failed_with_no_change_is_no_problem(tmp_path, artifacts, monkeypatch):
    work = make_repo(tmp_path / "repo")
    with_hooks_config(work)
    fake_pre_commit(tmp_path, monkeypatch, FAILED_HOOK.format(id="pytest-config"), 1)
    (work / "src" / "mod.py").write_text("def helper():\n    pass\n# touched\n")

    result = run_verify(work, artifacts, baseline=a_baseline(hooks_red=["pytest-config"]),
                        decisions="Test-Exempt: comment only\n")

    assert result["problems"] == []
    assert result["detail"]["checks"]["hooks"]["pre_existing"] == ["pytest-config"]
    # the record says the check passed, whatever pre-commit's own exit
    assert result["detail"]["checks"]["hooks"]["ok"] is True


def test_no_pre_commit_config_skips_the_hook_check_and_says_so(tmp_path, artifacts, monkeypatch):
    work = make_repo(tmp_path / "repo")
    log = fake_pre_commit(tmp_path, monkeypatch, "", 0)
    (work / "src" / "mod.py").write_text("def helper():\n    pass\n# touched\n")

    result = run_verify(
        work, artifacts, decisions="Test-Exempt: refactor only\n"
    )

    assert result["ok"] is True
    assert result["detail"]["checks"]["hooks"] == {"skipped": "no .pre-commit-config.yaml"}
    assert not log.exists()


def test_a_changed_file_outside_the_spec_fails_the_scope_check(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "other.py").write_text("x = 1\n")

    result = run_verify(work, artifacts)

    assert result["ok"] is False
    assert result["problems"] == [
        "no test in the change",
        "scope: src/other.py is not a task file of the spec",
    ]


def test_an_empty_diff_is_a_problem(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")

    result = run_verify(work, artifacts)

    assert result["ok"] is False
    assert result["problems"] == ["diff is empty"]


def test_deleting_a_test_file_exits_ten_with_the_scope_problem(
    tmp_path, monkeypatch, capsys, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_keep.py").write_text("def test_keep():\n    assert True\n")
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    (work / "tests" / "test_mod.py").unlink()

    verify.write_json(artifacts / "facts.json", a_facts())
    verify.write_json(artifacts / "baseline.json", a_baseline())
    verify.write_json(
        artifacts / "spec.json",
        a_spec(["tests/test_mod.py", "tests/test_keep.py"]),
    )
    monkeypatch.setenv("KEEL_WORKDIR", str(work))

    with pytest.raises(SystemExit) as caught:
        verify.cli()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert "scope: tests/test_mod.py deletes a test" in emitted["problems"]


def test_an_unexpected_error_still_prints_json_and_exits_ten(
    tmp_path, monkeypatch, capsys, artifacts
):
    work = make_repo(tmp_path / "repo")
    verify.write_json(artifacts / "facts.json", a_facts())
    verify.write_json(artifacts / "baseline.json", a_baseline())
    verify.write_json(artifacts / "spec.json", a_spec(["src/mod.py"]))
    monkeypatch.setenv("KEEL_WORKDIR", str(work))

    def boom(*args, **kwargs):
        raise RuntimeError("the suite exploded")

    monkeypatch.setattr(verify, "run", boom)

    with pytest.raises(SystemExit) as caught:
        verify.cli()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["ok"] is False
    assert emitted["problems"] == ["verify: RuntimeError: the suite exploded"]
    assert verify.read_json(artifacts / "checks" / "verify.json") == emitted


def test_the_command_prints_the_result_json_on_a_failing_run(
    tmp_path, monkeypatch, capsys, artifacts
):
    work = make_repo(tmp_path / "repo")

    verify.write_json(artifacts / "facts.json", a_facts())
    verify.write_json(artifacts / "baseline.json", a_baseline())
    verify.write_json(artifacts / "spec.json", a_spec(["src/mod.py"]))
    monkeypatch.setenv("KEEL_WORKDIR", str(work))

    with pytest.raises(SystemExit) as caught:
        verify.cli()

    assert caught.value.code == 10
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["ok"] is False
    assert emitted["problems"] == ["diff is empty"]


def test_a_location_line_naming_assertion_error_is_an_assertion_failure():
    assert verify._assertion_failure("tests/test_new.py:4: AssertionError")


def test_a_pytest_e_line_holding_an_assert_is_an_assertion_failure():
    assert verify._assertion_failure("E       assert None == 1")


def test_an_import_error_is_not_an_assertion_failure():
    assert not verify._assertion_failure("E   ImportError: cannot import name 'thing'")


def test_a_clean_run_is_not_an_assertion_failure():
    assert not verify._assertion_failure("2 passed in 0.01s")


def test_the_first_test_exempt_line_carries_its_reason():
    decisions = "D1: which backoff?\nTest-Exempt: smoke only\nD2: later\n"

    assert verify._exempt(decisions) == "smoke only"


def test_no_exempt_line_carries_no_reason():
    assert verify._exempt("D1: which backoff?\n") == ""


def test_files_the_lint_command_writes_never_count_as_the_change(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )

    result = run_verify(
        work,
        artifacts,
        facts=a_facts(lint_cmd="touch .coverage"),
        baseline=a_baseline(),
        spec=a_spec(["src/mod.py", "tests/test_mod.py"]),
    )

    # .coverage appears after the change was enumerated: it is the tool's
    # output, not the change
    assert result["ok"] is True
    assert result["problems"] == []


def test_the_run_s_env_reaches_the_suite_lint_and_the_red_proof_copy(tmp_path, artifacts, monkeypatch):
    work = make_repo(tmp_path / "repo")
    seen = tmp_path / "seen"
    seen.mkdir()
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_new.py").write_text(
        "import os\nfrom src.mod import helper\n\n\n"
        "def test_new():\n"
        f"    open(os.path.join({str(seen)!r}, os.environ['LIB'] + '-' + str(helper())), 'w').close()\n"
        "    assert helper() == 1\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_new.py"])
    spec["tasks"][0]["files"] = [
        {"path": "src/mod.py", "action": "modify"},
        {"path": "tests/test_new.py", "action": "create"},
    ]
    monkeypatch.setenv("LIB", "lib")
    facts = a_facts(lint_cmd=f'echo "$LIB" > {seen}/lint')

    run_verify(work, artifacts, facts=facts, spec=spec)

    assert (seen / "lint").read_text() == "lib\n"
    assert (seen / "lib-1").exists()      # the suite in the worktree
    assert (seen / "lib-None").exists()


@pytest.mark.parametrize("demand", [
    {"blocking": 1, "failing": []},
    {"blocking": 0, "failing": ["mutation"]},
], ids=["a blocking finding", "a surviving mutant"])
def test_once_an_iteration_asked_for_changes_the_line_cap_stays_the_concern_limit(
    tmp_path, artifacts, demand
):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    return 1\n" + "".join(f"X{i} = {i}\n" for i in range(30))
    )
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_mod.py"])
    spec["forecast_lines"] = 10
    steps = artifacts.parent / "steps"
    verify.write_json(steps / "settle.1" / "output.json", demand)
    # a later iteration that asks for nothing does not take the fixes back
    verify.write_json(steps / "settle.2" / "output.json", {"blocking": 0, "failing": ["verify"]})

    result = run_verify(work, artifacts, spec=spec)

    assert result["detail"]["checks"]["scope"]["problems"] == []


def test_without_a_review_demand_the_forecast_still_caps_the_lines(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    return 1\n" + "".join(f"X{i} = {i}\n" for i in range(30))
    )
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    spec = a_spec(["src/mod.py", "tests/test_mod.py"])
    spec["forecast_lines"] = 10

    result = run_verify(work, artifacts, spec=spec)

    assert any("exceed 15" in p for p in result["detail"]["checks"]["scope"]["problems"])


def a_proven_change(work: Path, test: str = "tests/test_new.py") -> dict:
    """The behavior changed with a test at `test` that proves it, and its spec."""
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "tests" / "test_mod.py").write_text(
        "from src.mod import helper\n\n\ndef test_helper():\n    assert helper() == 1\n"
    )
    (work / test).write_text(
        "from src.mod import helper\n\n\ndef test_new():\n    assert helper() is not None\n"
    )
    return a_spec(["src/mod.py", "tests/test_mod.py", test])


def test_a_data_file_among_the_tests_does_not_stop_the_red_proof(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    spec = a_proven_change(work)
    (work / "tests" / "data.json").write_text("{}\n")
    spec["tasks"][0]["files"].append({"path": "tests/data.json", "action": "create"})

    result = run_verify(work, artifacts, spec=spec)

    assert result["problems"] == []
    assert "data.json" not in result["detail"]["checks"]["red-proof"]["cmd"]


def test_a_change_whose_only_test_file_is_data_has_no_test(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "data.json").write_text("{}\n")

    result = run_verify(work, artifacts, spec=a_spec(["tests/data.json"]))

    assert result["problems"] == ["no test in the change"]


@pytest.mark.parametrize("name", ["tests/test_a b.py", "tests/test_ñ.py"], ids=["a space", "non-ascii"])
def test_a_test_file_with_an_unusual_name_proves_the_work(tmp_path, artifacts, name):
    work = make_repo(tmp_path / "repo")
    spec = a_proven_change(work, name)

    result = run_verify(work, artifacts, spec=spec)

    assert result["problems"] == []
    assert f"{name}::test_new" in result["detail"]["checks"]["red-proof"]["red"]


def test_a_tracked_file_with_a_non_ascii_name_is_checked_by_its_own_name(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "año.py").write_text("X = 1\n")
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    (work / "src" / "año.py").write_text("X = 2\n")

    assert verify.changed(work, "HEAD") == [("src/año.py", "M", False)]


def test_a_file_the_suite_wrote_is_no_change_in_the_next_iteration(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    spec = a_proven_change(work)
    facts = a_facts(test_cmd=f"touch .coverage; {suite_cmd()}")
    run_verify(work, artifacts, facts=facts, spec=spec)

    again = run_verify(work, artifacts, facts=facts, spec=spec)

    assert verify.read_json(artifacts / "generated.json") == {"paths": [".coverage"]}
    assert again["problems"] == []
