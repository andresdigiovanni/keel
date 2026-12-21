"""Tests for report.describe_write and the description the report node writes.

The run ends with the pull request's description — the title in
commit-subject grammar and the sections: Why, What changed, Deliberately
left out, How verified (commands and the `N passed` line), Refs (when the
run has one), Provenance and Review rounds — built from the run's own
artifacts.
"""

from __future__ import annotations
import subprocess
from pathlib import Path
from types import SimpleNamespace
import pytest
import report


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=False)
    assert done.returncode == 0, done.stderr
    return done.stdout.strip()


def a_spec(followups: list[str] | None = None) -> dict:
    return {
        "summary": "the upload client retries a failed upload",
        "requirements": [
            {"id": "R1", "text": "a failed upload is retried", "quote": "retry", "cases": []}
        ],
        "surfaces": [],
        "decisions": [],
        "tasks": [
            {
                "n": 1,
                "name": "the retry",
                "files": [{"path": "src/upload.py", "action": "modify"}],
                "commit_subject": "feat(upload): a failed upload is retried three times",
                "commit_why": "why\nRejected: retrying forever",
                "requirements": ["R1"],
            }
        ],
        "forecast_lines": 20,
        "dependencies": [],
        "followups": ["the retry count stays fixed" ] if followups is None else followups,
    }


def a_facts(work: Path, ref: str = "PROJ-5") -> dict:
    return {
        "root": str(work),
        "default_branch": "main",
        "branch": "keel/proj-5-retry",
        "ref": ref,
        "test_cmd": "uv run pytest -q",
        "lint_cmd": "uv run ruff check",
    }


def a_verify_record(summary: str = "12 passed, 1 skipped") -> dict:
    return {
        "ok": True,
        "problems": [],
        "detail": {
            "checks": {
                "suite": {"cmd": "uv run pytest -q", "code": 0, "red": [], "summary": summary},
                "red-proof": {"cmd": "uv run pytest -q tests/test_upload.py", "code": 1,
                              "red": ["tests/test_upload.py::test_retry"]},
                "lint": {"cmd": "uv run ruff check", "code": 0},
            }
        },
    }


@pytest.fixture()
def env(tmp_path, monkeypatch):
    work = tmp_path / "repo"
    work.mkdir()
    git("init", "-b", "main", cwd=work)
    git("config", "user.email", "t@example.com", cwd=work)
    git("config", "user.name", "T", cwd=work)
    (work / "README.md").write_text("# repo\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "init", cwd=work)
    git("update-ref", "refs/remotes/origin/main", "HEAD", cwd=work)
    git("checkout", "-b", "feat/ar-5-retry", cwd=work)
    (work / "src").mkdir()
    (work / "src" / "upload.py").write_text("RETRIES = 3\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "feat(upload): a failed upload is retried three times", cwd=work)
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    monkeypatch.setenv("KEEL_WORKDIR", str(work))
    monkeypatch.setenv("KEEL_RUN_ID", "run-123")
    report.write_json(artifacts / "spec.json", a_spec())
    report.write_json(artifacts / "checks" / "verify.json", a_verify_record())
    return SimpleNamespace(work=work, artifacts=artifacts, steps=tmp_path / "run" / "steps")


def sections(text: str) -> dict[str, str]:
    found: dict[str, list[str]] = {}
    current = ""
    for line in text.splitlines():
        if line.startswith("## "):
            current = line[3:].strip().lower()
            found[current] = []
        elif current:
            found[current].append(line)
    return {name: "\n".join(rows).strip() for name, rows in found.items()}


def write(env, **facts) -> str:
    report.describe_write(env.artifacts, a_facts(env.work, **facts))
    return (env.artifacts / "description.md").read_text()


def test_the_title_is_the_first_commits_subject(env):
    text = write(env)

    assert text.splitlines()[0] == "# feat(upload): a failed upload is retried three times"


def test_the_description_has_its_sections_in_order(env):
    assert list(sections(write(env))) == [
        "why",
        "what changed",
        "deliberately left out",
        "how verified",
        "refs",
        "provenance",
        "review rounds",
    ]


def test_how_verified_names_each_command_and_the_suites_counts(env):
    verified = sections(write(env))["how verified"]

    assert "- `uv run pytest -q`: 12 passed, 1 skipped" in verified
    assert "- `uv run ruff check`: exit 0" in verified
    assert "tests/test_upload.py::test_retry" in verified


def test_checks_that_did_not_run_or_measure_never_read_ok(env):
    checks = env.artifacts / "checks"
    report.write_json(checks / "pre-push.json", {"ok": True, "ran": False, "reason": "no .pre-commit-config.yaml"})
    report.write_json(checks / "mutation.json", {"ok": True, "problems": [], "state": "timeout", "configured": False,
                                             "score": None, "iteration": 1})
    report.write_json(env.artifacts / "mutation" / "result.json",
                  {"state": "timeout", "reason": "mutmut was stopped after 20 minutes"})

    verified = sections(write(env))["how verified"]

    assert "- pre-push: not run — no .pre-commit-config.yaml" in verified
    assert "- mutation: timeout — mutmut was stopped after 20 minutes" in verified


def test_a_failing_pre_push_says_why(env):
    report.write_json(env.artifacts / "checks" / "pre-push.json",
                  {"ok": False, "code": 1, "problems": ["pre-push hooks exited 1: change-tests....Failed"]})

    verified = sections(write(env))["how verified"]

    assert "- pre-push: failing: pre-push hooks exited 1: change-tests....Failed" in verified


def test_deliberately_left_out_lists_the_specs_followups(env):
    assert sections(write(env))["deliberately left out"] == "- the retry count stays fixed"


def test_nothing_left_out_says_so(env):
    report.write_json(env.artifacts / "spec.json", a_spec(followups=[]))

    assert sections(write(env))["deliberately left out"] == "- nothing"


def test_the_refs_section_names_the_run_s_ref_and_is_left_out_without_one(env):
    assert sections(write(env))["refs"] == "- PROJ-5"
    assert "refs" not in sections(write(env, ref=""))


def test_provenance_names_the_run_and_every_commit_of_the_branch(env):
    provenance = sections(write(env))["provenance"]
    head = git("rev-parse", "--short", "HEAD", cwd=env.work)

    assert "keel `implement` run `run-123`" in provenance
    assert f"- {head} feat(upload): a failed upload is retried three times" in provenance


def test_review_rounds_list_each_build_iteration(env):
    report.write_json(env.steps / "review.1" / "output.json",
                  {"confirmed": [{"id": "c-1"}, {"id": "c-2"}], "unproven": [{"id": "t-1"}],
                   "accepted": [{"id": "d-1"}], "blocking": 1})
    report.write_json(env.steps / "review.2" / "output.json",
                  {"confirmed": [], "unproven": [], "blocking": 0})

    assert sections(write(env))["review rounds"] == (
        "- round 1: 2 findings confirmed (1 blocking), 1 accepted by a person's decision, 1 unproven\n"
        "  - accepted (no severity): d-1 — on: \n"
        "- round 2: 0 findings confirmed (0 blocking), 0 accepted by a person's decision, 0 unproven"
    )


def test_review_rounds_name_each_finding_a_person_accepted(env):
    report.write_json(env.steps / "review.1" / "output.json",
                  {"confirmed": [], "unproven": [], "blocking": 0,
                   "accepted": [{"id": "c-1", "severity": "important", "title": "the redeclare fails",
                                 "evidence": "D3: rename only"}]})

    rounds = sections(write(env))["review rounds"]

    assert "  - accepted (important): the redeclare fails — on: D3: rename only" in rounds


def test_a_round_without_a_review_does_not_hide_the_later_ones(env):
    report.write_json(env.steps / "review.2" / "output.json",
                  {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0})

    assert sections(write(env))["review rounds"] == (
        "- round 2: 0 findings confirmed (0 blocking), 0 accepted by a person's decision, 0 unproven"
    )


def test_a_review_run_that_crashed_is_a_gap_not_a_clean_round(env):
    # keel's output for a `workflow:` step whose result step did not run
    report.write_json(env.steps / "review.1" / "output.json",
                  {"error": "run review-1: result step 'review-settle' did not run", "run_id": "review-1"})
    report.write_json(env.steps / "review.2" / "output.json",
                  {"confirmed": [], "unproven": [], "accepted": [], "blocking": 0})

    assert sections(write(env))["review rounds"] == (
        "- round 2: 0 findings confirmed (0 blocking), 0 accepted by a person's decision, 0 unproven"
    )


def test_no_review_round_recorded_says_so(env):
    assert sections(write(env))["review rounds"] == "- none recorded"


def test_the_report_command_writes_the_description_and_the_report(env, capsys):
    report.write_json(env.artifacts / "facts.json", a_facts(env.work))
    report.write_json(env.artifacts / "spec.json", a_spec())

    with pytest.raises(SystemExit) as stop:
        report.cli()

    assert stop.value.code == 0
    assert (env.artifacts / "description.md").read_text().startswith("# ")
    assert not (env.artifacts / "checks" / "description.json").exists()
    assert (env.artifacts / "report.md").is_file()
