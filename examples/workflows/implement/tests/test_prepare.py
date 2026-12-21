"""Tests for prepare.facts and the prepare node."""

from __future__ import annotations
import json
import subprocess
from pathlib import Path
import pytest
import prepare


def git(*args: str, cwd: Path | None = None) -> None:
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True)


def make_repo(path: Path) -> Path:
    path.mkdir(parents=True)
    git("init", "-b", "main", cwd=path)
    git("config", "user.email", "t@example.com", cwd=path)
    git("config", "user.name", "T", cwd=path)
    (path / "README.md").write_text("# repo\n")
    git("add", "-A", cwd=path)
    git("commit", "-m", "init", cwd=path)
    return path


def add_origin(work: Path, tmp_path: Path, slug: str) -> None:
    bare = tmp_path / "origins" / slug
    bare.mkdir(parents=True)
    git("init", "--bare", "-b", "main", cwd=bare)
    git("remote", "add", "origin", str(bare), cwd=work)
    git("push", "origin", "main", cwd=work)


def make_python_repo(path: Path) -> Path:
    work = make_repo(path)
    (work / "pyproject.toml").write_text('[project]\nname = "x"\n')
    git("add", "-A", cwd=work)
    git("commit", "-m", "python", cwd=work)
    return work


def given(request: str = "Add a retry", **extra: str) -> dict[str, str]:
    return {"request": request, **extra}


@pytest.fixture()
def artifacts(tmp_path, monkeypatch):
    target = tmp_path / "run" / "artifacts"
    monkeypatch.setenv("KEEL_ARTIFACTS", str(target))
    target.mkdir(parents=True)
    return target


def test_detection_names_the_uv_triple_for_a_locked_project(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "pyproject.toml").write_text(
        '[project]\nname = "x"\n[dependency-groups]\ndev = ["ruff>=0.5"]\n'
    )
    (work / "uv.lock").write_text("")

    result = prepare.facts(work, given(), "Add a retry")

    assert result["test_cmd"] == "uv run pytest -q"
    assert result["lint_cmd"] == "uv run ruff check ."
    assert result["setup_cmd"] == "uv sync --frozen --all-extras"


def test_a_python_project_without_ruff_gets_no_lint_command(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "pyproject.toml").write_text(
        '[project]\nname = "x"\ndependencies = ["ruffus"]\n'
    )
    (work / "uv.lock").write_text("")

    assert prepare.facts(work, given(), "Add a retry")["lint_cmd"] == ""


def test_ruff_configured_but_not_declared_runs_through_uvx(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "pyproject.toml").write_text('[project]\nname = "x"\n')
    (work / "ruff.toml").write_text("line-length = 100\n")
    (work / "uv.lock").write_text("")

    assert prepare.facts(work, given(), "Add a retry")["lint_cmd"] == "uvx ruff check ."


def test_a_python_project_without_a_lockfile_installs_into_a_venv_and_writes_no_lock(
    tmp_path, artifacts
):
    work = make_repo(tmp_path / "repo")
    (work / "pyproject.toml").write_text(
        '[project]\nname = "x"\n'
        '[dependency-groups]\ndev = ["pytest"]\nlint = ["ruff"]\n'
    )

    result = prepare.facts(work, given(), "Add a retry")

    assert result["setup_cmd"] == (
        "uv venv -q && uv pip install -q -e . -r pyproject.toml --all-extras"
        " --group dev --group lint pytest"
    )
    assert result["test_cmd"] == "uv run --no-sync pytest -q"
    assert result["lint_cmd"] == "uv run --no-sync ruff check ."


def test_a_given_command_wins_over_detection_and_the_others_stay_detected(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    (work / "pyproject.toml").write_text('[project]\nname = "x"\n')
    (work / "uv.lock").write_text("")

    result = prepare.facts(work, given(test_cmd='  uv run pytest -m "not integration"  ', lint_cmd=""),
                           "Add a retry")

    assert result["test_cmd"] == 'uv run pytest -m "not integration"'
    assert result["lint_cmd"] == ""
    assert result["setup_cmd"] == "uv sync --frozen --all-extras"


def test_the_default_branch_is_read_from_the_origin_head(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path, "some-slug")
    git("checkout", "-b", "zeta", cwd=work)
    (work / "extra.md").write_text("x\n")
    git("add", "-A", cwd=work)
    git("commit", "-m", "zeta", cwd=work)
    git("push", "origin", "zeta", cwd=work)

    result = prepare.facts(work, given(), "Add a retry")

    assert result["default_branch"] == "main"


def test_the_branch_is_keel_and_the_slug_of_the_ref_and_the_first_line():
    assert prepare.branch_name("", "PROJ-5", "Fix the Upload v2 client!\n\nMore.") == (
        "keel/proj-5-fix-the-upload-v2-client"
    )


def test_without_a_ref_the_branch_is_the_slug_of_the_first_non_blank_line():
    assert prepare.branch_name("", "", "\n\nConfigure the café settings\nbody") == (
        "keel/configure-the-caf-settings"
    )


def test_the_branch_slug_is_capped_at_forty_chars_without_a_trailing_dash():
    assert prepare.branch_name("", "", "aaaaaaaaaa bbbbbbbbbb cccccccccc dddddddddd eeeeeeeeee") == (
        "keel/aaaaaaaaaa-bbbbbbbbbb-cccccccccc-ddddddd"
    )


def test_a_request_with_no_ascii_word_names_the_branch_change():
    assert prepare.branch_name("", "", "¿¡…!?") == "keel/change"


def test_a_given_branch_is_used_as_is():
    assert prepare.branch_name("  feat/my-branch ", "PROJ-5", "Add a retry") == "feat/my-branch"


def test_the_ref_reaches_facts_stripped(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")

    assert prepare.facts(work, given(ref=" #42 "), "Add a retry")["ref"] == "#42"


def test_prepare_writes_request_md_from_the_request_text(tmp_path, monkeypatch, capsys, artifacts):
    work = make_python_repo(tmp_path / "repo")
    monkeypatch.setenv("KEEL_WORKDIR", str(work))

    with pytest.raises(SystemExit) as caught:
        prepare.main(given("Add a retry\n\nThe client gives up too early.", ref="PROJ-3"))

    assert caught.value.code == 0
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["branch"] == "keel/proj-3-add-a-retry"
    assert emitted["ref"] == "PROJ-3"
    assert (artifacts / "request.md").read_text() == "Add a retry\n\nThe client gives up too early.\n"
    assert json.loads((artifacts / "facts.json").read_text()) == emitted


def test_a_request_that_names_a_file_is_read_from_it(tmp_path, monkeypatch, capsys, artifacts):
    work = make_python_repo(tmp_path / "repo")
    monkeypatch.setenv("KEEL_WORKDIR", str(work))
    issue = tmp_path / "issue.md"
    issue.write_text("# Add a retry\n\nTen attempts.\n")

    with pytest.raises(SystemExit) as caught:
        prepare.main(given(f"  {issue}\n"))

    assert caught.value.code == 0
    assert (artifacts / "request.md").read_text() == "# Add a retry\n\nTen attempts.\n"
    assert json.loads(capsys.readouterr().out)["branch"] == "keel/add-a-retry"


def test_a_request_naming_no_file_is_the_text_itself(tmp_path):
    assert prepare.request_text(str(tmp_path / "missing.md")) == str(tmp_path / "missing.md")


def test_an_empty_request_is_unsupported(tmp_path, monkeypatch, capsys, artifacts):
    work = make_python_repo(tmp_path / "repo")
    monkeypatch.setenv("KEEL_WORKDIR", str(work))

    with pytest.raises(SystemExit) as caught:
        prepare.main(given("  \n"))

    assert caught.value.code == 12
    assert "request is empty" in json.loads(capsys.readouterr().out)["reason"]
    assert not (artifacts / "facts.json").exists()


def test_a_repository_without_pyproject_is_unsupported(tmp_path, monkeypatch, capsys, artifacts):
    work = make_repo(tmp_path / "repo")
    monkeypatch.setenv("KEEL_WORKDIR", str(work))

    with pytest.raises(SystemExit) as caught:
        prepare.main(given())

    assert caught.value.code == 12
    assert "pyproject.toml" in json.loads(capsys.readouterr().out)["reason"]
    assert not (artifacts / "facts.json").exists()


def test_the_cli_reads_its_inputs_from_the_environment(tmp_path, monkeypatch, capsys, artifacts):
    work = make_python_repo(tmp_path / "repo")
    monkeypatch.setenv("KEEL_WORKDIR", str(work))
    monkeypatch.setenv("KEEL_INPUT_REQUEST", "Add a retry to the upload client")
    monkeypatch.setenv("KEEL_INPUT_REF", "#7")

    with pytest.raises(SystemExit) as caught:
        prepare.cli()

    assert caught.value.code == 0
    emitted = json.loads(capsys.readouterr().out)
    assert emitted["branch"] == "keel/7-add-a-retry-to-the-upload-client"
    assert emitted["ref"] == "#7"


def test_the_cli_outside_a_repository_fails(tmp_path, monkeypatch, capsys, artifacts):
    outside = tmp_path / "plain"
    outside.mkdir()
    monkeypatch.setenv("KEEL_WORKDIR", str(outside))
    monkeypatch.setenv("GIT_CEILING_DIRECTORIES", str(tmp_path))
    monkeypatch.setenv("KEEL_INPUT_REQUEST", "Add a retry")

    with pytest.raises(SystemExit) as caught:
        prepare.cli()

    assert caught.value.code == 2
    assert not (artifacts / "facts.json").exists()


def test_a_repo_without_an_origin_still_prepares(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")

    result = prepare.facts(work, given(), "Add a retry")

    assert result["test_cmd"] == ""
    assert result["default_branch"] == "main"


def test_default_branch_falls_back_to_a_known_local_origin_ref(tmp_path, artifacts):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path, "some-slug")
    # Make the origin unreachable (no ls-remote, no origin/HEAD): only the
    # local refs remain to resolve the default branch.
    git("remote", "set-url", "origin", str(tmp_path / "gone"), cwd=work)
    (work / ".git" / "refs" / "remotes" / "origin" / "HEAD").unlink(missing_ok=True)

    result = prepare.facts(work, given(), "Add a retry")

    assert result["default_branch"] == "main"


def test_default_branch_fails_when_no_known_ref_exists(tmp_path, artifacts, capsys):
    work = make_repo(tmp_path / "repo")
    add_origin(work, tmp_path, "some-slug")
    git("remote", "set-url", "origin", str(tmp_path / "gone"), cwd=work)
    (work / ".git" / "refs" / "remotes" / "origin" / "HEAD").unlink(missing_ok=True)
    git("branch", "-m", "main", "feature-x", cwd=work)
    (work / ".git" / "refs" / "remotes" / "origin" / "main").unlink()
    (work / ".git" / "refs" / "remotes" / "origin" / "master").unlink(missing_ok=True)
    (work / ".git" / "refs" / "remotes" / "origin" / "dev").unlink(missing_ok=True)

    with pytest.raises(SystemExit) as caught:
        prepare.facts(work, given(), "Add a retry")

    assert caught.value.code == 2
    assert "default branch" in capsys.readouterr().err


def test_prepare_launched_from_a_subdirectory_uses_the_repository_root(tmp_path, monkeypatch, capsys, artifacts):
    work = make_python_repo(tmp_path / "repo")
    nested = work / "src" / "deep"
    nested.mkdir(parents=True)
    monkeypatch.setenv("KEEL_WORKDIR", str(nested))

    with pytest.raises(SystemExit) as caught:
        prepare.main(given())

    assert caught.value.code == 0
    facts = json.loads(capsys.readouterr().out)
    assert facts["root"] == str(work)
