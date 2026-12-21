"""Tests for report.write and the report node.

`report.write(artifacts, facts)` joins the spec's requirements (each with
the test that proves it, over the run's commits), the iteration's checks
with their commands and results, mutation per file, PBT, the decisions,
the follow-ups, the branch and the worktree path — and the command prints
`{report}`.
"""

from __future__ import annotations
import json
import subprocess
from pathlib import Path
from types import SimpleNamespace
import pytest
import report


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=False
    )
    assert done.returncode == 0, done.stderr
    return done.stdout.strip()


def a_spec(requirements: list[dict] | None = None, tasks: list[dict] | None = None) -> dict:
    return {
        "summary": "add a retry to the upload client",
        "requirements": requirements
        or [
            {
                "id": "R1",
                "text": "the upload client retries a failed upload",
                "quote": "add a retry to the upload client",
                "cases": [
                    {"case": "a 500 answer", "expected": "the upload is retried"}
                ],
            },
            {
                "id": "R2",
                "text": "the retry count is configurable",
                "quote": "the retry count is configurable",
                "cases": [],
            },
        ],
        "surfaces": [],
        "decisions": [
            {
                "id": "D1",
                "question": "how many retries by default?",
                "options": ["two", "three"],
                "recommendation": "three",
            }
        ],
        "tasks": tasks
        or [
            {
                "n": 1,
                "name": "the retry",
                "files": [
                    {"path": "src/upload.py", "action": "modify"},
                    {"path": "tests/test_upload.py", "action": "test"},
                ],
                "commit_subject": "feat(upload): retry the failed uploads",
                "commit_why": "the request asks for a retry",
                "requirements": ["R1", "R2"],
            }
        ],
        "forecast_lines": 20,
        "dependencies": [],
        "followups": ["the lockfile is untracked"],
    }


def a_facts(work: str) -> dict:
    return {
        "root": work,
        "default_branch": "main",
        "ref": "",
        "branch": "feat/demo-change",
        "mutmut": False,
        "python": True,
        "test_cmd": "uv run pytest -q",
        "lint_cmd": "",
        "setup_cmd": "",
    }


def a_repo_with_change(tmp_path: Path) -> Path:
    """A repository whose branch holds the run's committed change: the
    initial commit on main, then one commit on `feat/demo-change` touching
    `src/upload.py` and adding `tests/test_upload.py`."""
    work = tmp_path / "repo"
    work.mkdir(parents=True)
    git("init", "-b", "main", cwd=work)
    git("config", "user.email", "t@example.com", cwd=work)
    git("config", "user.name", "T", cwd=work)
    (work / "README.md").write_text("# repo\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "init", cwd=work)
    git("checkout", "-b", "feat/demo-change", cwd=work)
    (work / "src").mkdir()
    (work / "src" / "upload.py").write_text("def upload():\n    pass\n")
    (work / "tests").mkdir()
    (work / "tests" / "test_upload.py").write_text(
        "def test_retries_the_failed_upload():\n    assert False\n"
    )
    git("add", "-A", cwd=work)
    git("commit", "-m", "the change", cwd=work)
    return work


@pytest.fixture()
def report_env(tmp_path, monkeypatch):
    artifacts = tmp_path / "run" / "artifacts"
    artifacts.mkdir(parents=True)
    monkeypatch.setenv("KEEL_ARTIFACTS", str(artifacts))
    work = a_repo_with_change(tmp_path)
    monkeypatch.setenv("KEEL_WORKDIR", str(work))
    return SimpleNamespace(
        artifacts=artifacts, steps=tmp_path / "run" / "steps", work=work
    )


def a_verify_check(red: list[str] | None = None) -> dict:
    """A passing verify record, its red proof naming `red`."""
    return {
        "ok": True,
        "problems": [],
        "detail": {
            "checks": {
                "suite": {"cmd": "uv run pytest -q", "code": 0, "red": []},
                "red-proof": {
                    "cmd": "uv run pytest -q tests/test_upload.py",
                    "code": 1,
                    "red": red
                    if red is not None
                    else ["tests/test_upload.py::test_retries_the_failed_upload"],
                },
            },
        },
    }


def write_report(env) -> str:
    """report.write over the env's repo; the text it wrote."""
    path = report.write(env.artifacts, a_facts(str(env.work)))
    assert (env.artifacts / "report.md").read_text() == path.read_text()
    return path.read_text()


def write_implement_output(env, requirement_tests: dict, iteration: int = 1) -> None:
    """The implement agent's submitted output at `iteration` in the run store."""
    report.write_json(
        env.steps / f"implement.{iteration}" / "output.json",
        {"summary": "s", "decisions": [], "question": "", "requirement_tests": requirement_tests},
    )


def test_every_requirement_lists_the_tests_the_implementer_mapped_to_it(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "checks" / "verify.json", a_verify_check())
    write_implement_output(
        report_env,
        {"R1": ["tests/test_upload.py::test_retries_the_failed_upload"], "R2": ["tests/test_upload.py::test_gives_up"]},
    )

    text = write_report(report_env)

    r1 = requirement_section(text, "R1")
    assert "the upload client retries a failed upload" in r1
    assert "proven by `tests/test_upload.py::test_retries_the_failed_upload`" in r1
    assert "test_gives_up" not in r1
    assert "proven by `tests/test_upload.py::test_gives_up`" in requirement_section(text, "R2")
    assert "not mapped" not in text


def test_the_latest_implement_iteration_carries_the_mapping(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "checks" / "verify.json", a_verify_check())
    write_implement_output(report_env, {"R1": ["tests/test_upload.py::old"]}, iteration=1)
    write_implement_output(report_env, {"R1": ["tests/test_upload.py::new"]}, iteration=2)

    r1 = requirement_section(write_report(report_env), "R1")

    assert "tests/test_upload.py::new" in r1
    assert "::old" not in r1


def test_an_unmapped_requirement_says_so_and_the_change_tests_are_listed_once(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "checks" / "verify.json", a_verify_check())
    write_implement_output(
        report_env, {"R1": ["tests/test_upload.py::test_retries_the_failed_upload"]}
    )

    text = write_report(report_env)

    assert "- tests: not mapped by the implementer" in requirement_section(text, "R2")
    assert "not mapped" not in requirement_section(text, "R1")
    tests_section = text[text.index("## Tests of the change"):text.index("## Checks")]
    assert "`tests/test_upload.py::test_retries_the_failed_upload`" in tests_section
    assert text.count("tests/test_upload.py::test_retries_the_failed_upload") == 2


def test_without_any_mapping_the_change_test_files_stand_in_once(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "checks" / "verify.json", a_verify_check(red=[]))

    text = write_report(report_env)

    assert "- tests: not mapped by the implementer" in requirement_section(text, "R1")
    assert "- tests: not mapped by the implementer" in requirement_section(text, "R2")
    assert "proven by" not in text
    assert text.count("`tests/test_upload.py`") == 1
    assert "## Tests of the change" in text


def test_a_requirement_mapped_to_no_test_is_reported_unproven(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "checks" / "verify.json", a_verify_check())
    write_implement_output(
        report_env, {"R1": ["tests/test_upload.py::test_retries_the_failed_upload"], "R2": []}
    )

    text = write_report(report_env)

    assert "not proven by a test in the change" in requirement_section(text, "R2")
    assert "## Tests of the change" not in text


def test_every_check_is_listed_with_its_command_and_result(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "verify.json",
        a_verify_check()
        | {
            "detail": {
                "checks": {
                    "suite": {"cmd": "uv run pytest -q", "code": 0, "red": []},
                    "lint": {"cmd": "uv run ruff check .", "code": 0},
                },
            }
        },
    )
    report.write_json(
        report_env.artifacts / "checks" / "gate.json",
        {"ran": True, "ok": True, "cmd": "make ci", "code": 0},
    )

    text = write_report(report_env)

    assert "uv run pytest -q" in text
    assert "uv run ruff check ." in text
    assert "make ci" in text


def test_the_verify_line_carries_its_own_result_and_problems(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "verify.json",
        {
            "ok": False,
            "problems": ["suite: a test is not in the baseline"],
            "detail": {
                "checks": {
                    "suite": {"cmd": "uv run pytest -q", "code": 1, "red": []},
                    "red-proof": {
                        "cmd": "uv run pytest -q tests/test_upload.py",
                        "code": 0,
                        "red": [],
                        "problem": "no test of the change fails at the base commit",
                    },
                },
            },
        },
    )

    text = write_report(report_env)

    # the verify line itself, with its own ok and problems
    assert "- **verify**: FAILING" in text
    assert "suite: a test is not in the baseline" in text
    # the nested records read their own result, never defaulting to ok
    assert "- **verify: suite**: FAILING" in text
    # a nested record's problem is shown, whatever its key
    assert "no test of the change fails at the base commit" in text


def test_the_pbt_audit_is_listed_with_its_findings(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "verify.json",
        {"ok": True, "problems": [], "detail": {"checks": {}}},
    )
    report.write_json(
        report_env.artifacts / "pbt" / "findings.json",
        {"findings": [{"id": "P1", "lens": "pbt", "title": "the round trip loses the header"}]},
    )
    report.write_json(
        report_env.artifacts / "pbt" / "verdicts.json",
        {"verdicts": [{"id": "P1", "verdict": "refuted", "evidence": "", "severity": None}]},
    )

    text = write_report(report_env)

    assert "the round trip loses the header" in text
    assert "refuted" in text


def test_no_pbt_findings_is_reported_as_such(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "verify.json",
        {"ok": True, "problems": [], "detail": {"checks": {}}},
    )

    text = write_report(report_env)

    assert "no PBT finding recorded" in text


def a_mutation_result(**override) -> dict:
    result = {"state": "done", "reason": "", "configured": False, "score": 50, "threshold": 80,
              "files": ["src/upload.py"], "mutants": {"killed": 2, "survived": 2}, "survivors": [],
              "unjudged": 0, "notes": [], "tests": [], "iteration": 1,
              "verdicts": [
                  {"mutant": "upload.x_retry__mutmut_1", "verdict": "missing_test",
                   "reason": "no test retries exactly three times", "test": "tests/test_mut_1.py"},
                  {"mutant": "upload.x_retry__mutmut_2", "verdict": "equivalent",
                   "reason": "x <= lo returns lo either way", "test": ""}]}
    result.update(override)
    return result


def test_an_advisory_mutation_run_lists_its_score_and_every_verdict(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "mutation" / "result.json", a_mutation_result())

    text = write_report(report_env)

    assert "## Mutation" in text
    assert "- advisory (no mutmut table): score 50% against 80%, 4 mutants in src/upload.py" in text
    assert "- missing test: `upload.x_retry__mutmut_1` — no test retries exactly three times" in text
    assert "- equivalent: `upload.x_retry__mutmut_2` — x <= lo returns lo either way" in text


def test_a_mutation_run_that_ended_early_says_how_and_counts_the_unjudged(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "mutation" / "result.json", a_mutation_result(
        state="timeout", configured=True, reason="mutmut was stopped after 20 minutes", unjudged=7, verdicts=[]))

    text = write_report(report_env)

    assert "- blocking (mutmut table): timeout — mutmut was stopped after 20 minutes" in text
    assert "- 7 surviving mutants were not judged" in text


def test_hooks_that_already_failed_before_the_change_are_named_beside_ok(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    record = a_verify_check()
    record["detail"]["checks"]["hooks"] = {"ok": True, "cmd": "pre-commit run", "code": 1,
                                           "pre_existing": ["copies", "pytest-config"]}
    report.write_json(report_env.artifacts / "checks" / "verify.json", record)

    text = write_report(report_env)

    assert "- **verify: hooks**: ok" in text
    assert "  - already failing before the change: copies, pytest-config" in text


def test_a_skipped_mutation_run_names_no_mode(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(report_env.artifacts / "mutation" / "result.json", a_mutation_result(
        state="skipped", reason="the change touches no Python file outside the tests", verdicts=[]))

    text = write_report(report_env)

    assert "- skipped — the change touches no Python file outside the tests" in text
    assert "advisory" not in text.split("## Mutation")[1].split("##")[0]


def test_without_a_mutation_run_the_report_says_so(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())

    assert "- no mutation run recorded" in write_report(report_env)


def test_decisions_followups_branch_and_worktree_are_listed(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "verify.json",
        {"ok": True, "problems": [], "detail": {"checks": {}}},
    )

    text = report.write(report_env.artifacts, a_facts(str(report_env.work))).read_text()

    assert "how many retries by default?" in text
    assert "the lockfile is untracked" in text
    assert "feat/demo-change" in text
    assert str(report_env.work) in text


def test_the_recorded_decisions_of_the_run_are_listed(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    (report_env.artifacts / "decisions.md").write_text(
        "## approve\n\nD1: three retries\n\n## implement (iteration 1)\n\nkept the old name\n\n"
    )

    text = write_report(report_env)

    decisions = text[text.index("## Decisions"):text.index("## Follow-ups")]
    assert "D1: three retries" in decisions
    assert "kept the old name" in decisions


def requirement_section(text: str, rid: str) -> str:
    start = text.index(f"### {rid} ")
    end = text.find("### ", start + 4)
    return text[start:end if end != -1 else text.index("## Checks")]


def test_the_command_writes_report_md_and_prints_its_path(report_env, monkeypatch, capsys):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "verify.json",
        {"ok": True, "problems": [], "detail": {"checks": {}}},
    )

    with pytest.raises(SystemExit) as caught:
        report.main()

    assert caught.value.code == 0
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["report"] == str(report_env.artifacts / "report.md")
    assert (report_env.artifacts / "report.md").is_file()


def test_the_cli_dispatches_report(report_env, monkeypatch, capsys):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "verify.json",
        {"ok": True, "problems": [], "detail": {"checks": {}}},
    )

    with pytest.raises(SystemExit) as caught:
        report.cli()

    assert caught.value.code == 0
    assert "report" in json.loads(capsys.readouterr().out)


def test_a_check_that_did_not_run_never_reads_ok(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "checks" / "gate.json",
        {"ok": True, "ran": False, "reason": "the gate could not run"},
    )
    text = write_report(report_env)
    line = next(l for l in text.splitlines() if l.startswith("- **gate**"))
    assert "ok" not in line
    assert "not run: the gate could not run" in line


def test_the_pbt_coverage_is_listed_with_what_it_left_out_and_why(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "pbt" / "audit.json",
        {
            "state": "ran",
            "reason": "",
            "covered": ["src/a.py::parse: round trip"],
            "not_covered": ["src/a.py::load: writes to disk"],
            "weak_properties": ["src/a.py::parse: no crash survives a mutant"],
            "open_questions": ["src/a.py::norm: idempotence rests on the name only"],
            "iteration": 1,
        },
    )

    text = write_report(report_env)

    assert "covered: src/a.py::parse: round trip" in text
    assert "not covered: src/a.py::load: writes to disk" in text
    assert "weak property: src/a.py::parse: no crash survives a mutant" in text
    assert "open question: src/a.py::norm: idempotence rests on the name only" in text


def test_a_skipped_pbt_audit_says_why(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "pbt" / "audit.json",
        {"state": "skipped", "reason": "not a Python repository", "covered": [],
         "not_covered": [], "weak_properties": [], "iteration": 1},
    )

    text = write_report(report_env)

    assert "audit skipped: not a Python repository" in text


def test_an_exempt_red_proof_reads_exempt_with_its_reason(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    record = a_verify_check()
    record["detail"]["checks"]["red-proof"] = {"exempt": "a rename of test values"}
    report.write_json(report_env.artifacts / "checks" / "verify.json", record)

    text = write_report(report_env)

    line = next(l for l in text.splitlines() if l.startswith("- **verify: red-proof**"))
    assert line == "- **verify: red-proof**: exempt: a rename of test values"


def test_findings_a_person_accepted_are_listed_with_the_answer_cited(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())
    report.write_json(
        report_env.artifacts / "review" / "findings.json",
        {"findings": [{"id": "c-1", "lens": "correctness", "title": "the redeclare fails on a used broker",
                       "where": "tests/serving_broker.py:104 — declared_broker"}], "iteration": 2},
    )
    report.write_json(
        report_env.artifacts / "review" / "verdicts.json",
        {"verdicts": [{"id": "c-1", "verdict": "accepted", "severity": "important",
                       "evidence": "D3 answered: rename only"}], "iteration": 2},
    )

    text = write_report(report_env)

    section = text.split("## Review findings a person accepted", 1)[1].split("\n## ", 1)[0]
    assert "- important: the redeclare fails on a used broker (tests/serving_broker.py:104 — declared_broker)" in section
    assert "  - accepted on: D3 answered: rename only" in section


def test_no_accepted_finding_says_so(report_env):
    report.write_json(report_env.artifacts / "spec.json", a_spec())

    text = write_report(report_env)

    assert text.split("## Review findings a person accepted", 1)[1].split("\n## ", 1)[0].strip() == "- none"


def test_the_first_verdict_of_a_finding_decides_whether_it_is_listed_as_accepted(report_env):
    report.write_json(
        report_env.artifacts / "review" / "findings.json",
        {"findings": [{"id": "F1", "lens": "correctness", "title": "the retry sleeps on a live broker",
                       "where": "src/upload.py:12 — upload"}]},
    )
    report.write_json(
        report_env.artifacts / "review" / "verdicts.json",
        {"verdicts": [
            {"id": "F1", "verdict": "accepted", "severity": "minor", "evidence": "D2 answered: keep it"},
            {"id": "F1", "verdict": "confirmed", "severity": "important", "evidence": "it sleeps"},
        ]},
    )

    assert report._accepted_lines(report_env.artifacts) == [
        "- minor: the retry sleeps on a live broker (src/upload.py:12 — upload)",
        "  - accepted on: D2 answered: keep it",
    ]
