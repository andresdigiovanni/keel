"""Tests for the mutation-run script: the repository's mutmut settings, the table, the statuses and the run."""

from __future__ import annotations

import json
import os
import stat
import tomllib
from pathlib import Path

import pytest

import run


# the settings and the table


def test_a_configured_table_keeps_its_settings_and_mutates_only_the_scoped_files_it_allows(tmp_path):
    settings = {"source_paths": ["src"], "do_not_mutate": ["src/gen/*"], "process_isolation": "forkserver"}

    table, files, configured = run.table(settings, ["src/a.py", "src/gen/b.py"], tmp_path)

    assert configured is True
    assert files == ["src/a.py"]
    assert table["only_mutate"] == ["src/a.py"]
    assert table["process_isolation"] == "forkserver"
    assert table["source_paths"] == ["src"]


def test_a_repository_without_settings_gets_source_paths_and_tests_from_its_layout(tmp_path):
    (tmp_path / "tests").mkdir()

    table, files, configured = run.table(None, ["src/calc/core.py", "lib/x.py"], tmp_path)

    assert configured is False
    assert files == ["lib/x.py", "src/calc/core.py"]
    assert table == {"source_paths": ["lib", "src"], "only_mutate": ["lib/x.py", "src/calc/core.py"],
                     "pytest_add_cli_args_test_selection": ["tests"]}


def test_a_configured_table_without_source_paths_gets_them_from_the_scoped_files(tmp_path):
    # in the copy, mutmut's guess (lib, src, a directory named like the
    # working directory) would miss scripts/ and a package named like the repo
    table, files, configured = run.table({"debug": False}, ["scripts/x.py", "mypkg/core.py"], tmp_path)

    assert configured is True
    assert files == ["mypkg/core.py", "scripts/x.py"]
    assert table == {"debug": False, "source_paths": ["mypkg", "scripts"],
                     "only_mutate": ["mypkg/core.py", "scripts/x.py"]}


def test_a_source_path_written_with_a_leading_dot_still_holds_its_files(tmp_path):
    _, files, _ = run.table({"source_paths": ["./src/"]}, ["src/a.py"], tmp_path)

    assert files == ["src/a.py"]


def test_a_scoped_file_outside_the_configured_source_paths_is_not_mutated(tmp_path):
    _, files, _ = run.table({"source_paths": ["src"]}, ["src/a.py", "scripts/tool.py"], tmp_path)

    assert files == ["src/a.py"]


def test_the_deprecated_paths_to_mutate_still_bounds_the_scope(tmp_path):
    _, files, _ = run.table({"paths_to_mutate": ["src"]}, ["src/a.py", "scripts/x.py"], tmp_path)

    assert files == ["src/a.py"]


def test_an_only_mutate_of_the_repository_narrows_the_scope(tmp_path):
    _, files, _ = run.table({"only_mutate": ["src/core/*"]}, ["src/core/a.py", "src/web/b.py"], tmp_path)

    assert files == ["src/core/a.py"]


def a_copy(tmp_path: Path) -> Path:
    code = tmp_path / "code"
    code.mkdir()
    return code


def test_settings_come_from_pyproject_first(tmp_path):
    code = a_copy(tmp_path)
    (code / "pyproject.toml").write_text('[tool.mutmut]\nsource_paths = ["src"]\n')
    (code / "setup.cfg").write_text("[mutmut]\nsource_paths = lib\n")

    assert run.settings(code, tmp_path) == ({"source_paths": ["src"]}, "pyproject.toml")


def test_a_setup_cfg_mutmut_section_is_the_repository_s_settings(tmp_path):
    code = a_copy(tmp_path)
    (code / "pyproject.toml").write_text('[project]\nname = "x"\n')
    (code / "setup.cfg").write_text(
        "[metadata]\nname = x\n\n[mutmut]\nsource_paths = src\ndo_not_mutate =\n    src/gen.py\n    src/old/*\n"
        "debug = true\n"
    )

    settings, origin = run.settings(code, tmp_path)

    assert origin == "setup.cfg"
    assert settings == {"source_paths": ["src"], "do_not_mutate": ["src/gen.py", "src/old/*"], "debug": "true"}


def test_no_settings_anywhere(tmp_path):
    code = a_copy(tmp_path)
    (code / "pyproject.toml").write_text('[project]\nname = "x"\n')

    assert run.settings(code, tmp_path) == (None, "")


def test_the_settings_are_read_from_the_files_as_the_repository_had_them(tmp_path):
    code = a_copy(tmp_path)
    (code / "pyproject.toml").write_text('[project]\nname = "x"\n')

    first = run.settings(code, tmp_path)
    run.write_pyproject(code / "pyproject.toml", {"source_paths": ["src"], "only_mutate": ["src/a.py"]})
    second = run.settings(code, tmp_path)

    assert first == second == (None, "")


# writing the table where mutmut reads it


def test_the_table_replaces_the_mutmut_section_and_keeps_the_rest(tmp_path):
    pyproject = tmp_path / "pyproject.toml"
    pyproject.write_text(
        '[project]\nname = "x"\n\n[tool.mutmut]  # mutation testing\nsource_paths = ["old"]\n'
        'also_copy = ["tools"]\n\n[tool.ruff]\nline-length = 100\n'
    )

    run.write_pyproject(pyproject, {"source_paths": ["src"], "only_mutate": ["src/a.py"],
                                    "timeout_multiplier": 2.5, "debug": True})

    data = tomllib.loads(pyproject.read_text())
    assert data["project"] == {"name": "x"}
    assert data["tool"]["ruff"] == {"line-length": 100}
    assert data["tool"]["mutmut"] == {"source_paths": ["src"], "only_mutate": ["src/a.py"],
                                      "timeout_multiplier": 2.5, "debug": True}


def test_a_table_written_with_dotted_keys_cannot_be_rewritten_and_says_so(tmp_path):
    pyproject = tmp_path / "pyproject.toml"
    pyproject.write_text('[tool]\nmutmut.source_paths = ["src"]\n')

    with pytest.raises(ValueError, match=r"\[tool\.mutmut\]"):
        run.write_pyproject(pyproject, {"source_paths": ["src"], "only_mutate": ["src/a.py"]})


def test_a_setup_cfg_section_gets_the_scope_and_keeps_its_other_settings(tmp_path):
    setup_cfg = tmp_path / "setup.cfg"
    setup_cfg.write_text("[mutmut]\ndo_not_mutate = src/gen.py\n")

    run.write_setup_cfg(setup_cfg, {"do_not_mutate": ["src/gen.py"], "source_paths": ["src"],
                                    "only_mutate": ["src/a.py", "src/b.py"]})

    assert run.read_setup_cfg(setup_cfg) == {
        "do_not_mutate": ["src/gen.py"], "source_paths": ["src"], "only_mutate": ["src/a.py", "src/b.py"]}


# the results


def test_statuses_are_read_from_the_meta_files(tmp_path):
    meta = tmp_path / "mutants" / "src" / "a.py.meta"
    meta.parent.mkdir(parents=True)
    meta.write_text(json.dumps({"exit_code_by_key": {
        "a.x_f__mutmut_1": 1, "a.x_f__mutmut_2": 0, "a.x_f__mutmut_3": 36, "a.x_f__mutmut_4": None,
        "a.x_f__mutmut_5": 33, "a.x_f__mutmut_6": 99,
    }}))

    assert run.statuses(tmp_path, ["src/a.py", "src/b.py"], []) == {
        "src/a.py": {"a.x_f__mutmut_1": "killed", "a.x_f__mutmut_2": "survived",
                     "a.x_f__mutmut_3": "timeout", "a.x_f__mutmut_4": "not checked",
                     "a.x_f__mutmut_5": "no tests", "a.x_f__mutmut_6": "suspicious"},
    }


def test_a_meta_file_cut_short_by_the_stop_is_a_note_not_a_crash(tmp_path):
    meta = tmp_path / "mutants" / "src" / "a.py.meta"
    meta.parent.mkdir(parents=True)
    meta.write_text('{"exit_code_by_key": {"x": 1')
    notes: list[str] = []

    assert run.statuses(tmp_path, ["src/a.py"], notes) == {}
    assert notes == ["src/a.py: mutmut's results file is unreadable, its mutants are not counted"]


def test_the_score_counts_timeouts_as_killed_and_leaves_skipped_and_unchecked_out():
    assert run.score({"killed": 6, "timeout": 2, "survived": 2, "skipped": 5, "not checked": 4}) == 80
    assert run.score({"skipped": 3}) is None


def test_the_setup_syncs_a_locked_project_and_installs_mutmut_into_it():
    assert run._setup(Path("/nowhere"), {}, locked=True) == [
        ["uv", "sync", "--frozen", "--all-extras", "--quiet"],
        ["uv", "pip", "install", "--quiet", "--python", ".venv/bin/python", "mutmut==3.10.0", "pytest"],
    ]


def test_the_setup_of_an_unlocked_project_installs_its_groups_and_reuses_a_venv():
    commands = run._setup(Path("/nowhere"), {"dependency-groups": {"dev": [], "test": []}}, locked=False)

    assert commands[0] == ["uv", "venv", "--quiet", "--allow-existing"]
    assert commands[1] == ["uv", "pip", "install", "--quiet", "-e", ".", "-r", "pyproject.toml", "--all-extras",
                           "--group", "dev", "--group", "test"]


# the command, with uv and mutmut faked


def executable(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body)
    path.chmod(path.stat().st_mode | stat.S_IEXEC)


@pytest.fixture()
def copy(tmp_path, monkeypatch) -> Path:
    """A copy with a changed src/a.py, `uv` a no-op on PATH."""
    output = tmp_path / "mutation-x"
    code = output / "code"
    (code / "src").mkdir(parents=True)
    (code / "src" / "a.py").write_text("def f(x):\n    return x\n")
    (code / "pyproject.toml").write_text('[project]\nname = "x"\n')
    executable(tmp_path / "bin" / "uv", "exit 0\n")
    monkeypatch.setenv("PATH", f"{tmp_path / 'bin'}{os.pathsep}{os.environ['PATH']}")
    monkeypatch.setenv("KEEL_INPUT_OUTPUT", str(output))
    monkeypatch.setenv("KEEL_INPUT_DIR", str(code))
    monkeypatch.setenv("KEEL_INPUT_FILES", "- src/a.py\n")
    monkeypatch.setenv("KEEL_INPUT_MAX_MINUTES", "5")
    return code


def fake_mutmut(code: Path, codes: dict[str, int], run_body: str = "") -> None:
    meta = json.dumps({"exit_code_by_key": codes})
    executable(code / ".venv" / "bin" / "mutmut", f"""
if [ "$1" = run ]; then
  {run_body}
  mkdir -p mutants/src && printf '%s' '{meta}' > mutants/src/a.py.meta
  echo done; exit 0
fi
printf '# %s: survived\\n--- src/a.py\\n+++ src/a.py\\n-    return x\\n+    return None\\n' "$2"
""")


def main(capsys) -> tuple[int, dict]:
    with pytest.raises(SystemExit) as caught:
        run.main()
    return caught.value.code, json.loads(capsys.readouterr().out)


def test_a_run_reports_statuses_score_and_each_survivor_s_diff(copy, capsys):
    fake_mutmut(copy, {"a.x_f__mutmut_1": 1, "a.x_f__mutmut_2": 0})

    code, out = main(capsys)

    assert code == 0
    assert (out["state"], out["configured"], out["score"], out["mutants"]) == (
        "done", False, 50, {"killed": 1, "survived": 1})
    assert out["survivors"] == [{"name": "a.x_f__mutmut_2", "file": "src/a.py",
                                 "diff": "--- src/a.py\n+++ src/a.py\n-    return x\n+    return None"}]
    assert out["unjudged"] == 0


def test_survivors_past_the_cap_are_counted_as_unjudged(copy, capsys):
    fake_mutmut(copy, {f"a.x_f__mutmut_{n}": 0 for n in range(30)})

    _, out = main(capsys)

    assert (len(out["survivors"]), out["unjudged"]) == (25, 5)


def test_nothing_mutable_in_scope_exits_twelve(copy, monkeypatch, capsys):
    monkeypatch.setenv("KEEL_INPUT_FILES", "")

    code, out = main(capsys)

    assert (code, out["state"]) == (12, "nothing")


def test_a_failing_setup_command_exits_eleven_with_its_output(copy, tmp_path, capsys):
    executable(tmp_path / "bin" / "uv", "echo 'no index reachable' >&2; exit 2\n")

    code, out = main(capsys)

    assert (code, out["state"]) == (11, "failed_env")
    assert "no index reachable" in out["reason"]


def test_a_mutmut_that_outlasts_the_cap_is_stopped_and_what_it_wrote_counts(copy, monkeypatch, capsys):
    executable(copy / ".venv" / "bin" / "mutmut", """
mkdir -p mutants/src && printf '%s' '{"exit_code_by_key": {"a.x_f__mutmut_1": 1, "a.x_f__mutmut_2": null}}' \\
  > mutants/src/a.py.meta
sleep 30
""")
    monkeypatch.setenv("KEEL_INPUT_MAX_MINUTES", "0.02")

    code, out = main(capsys)

    assert (code, out["state"], out["mutants"]) == (10, "timeout", {"killed": 1, "not checked": 1})


def test_a_cap_past_what_the_step_allows_is_lowered_and_noted(copy, monkeypatch, capsys):
    fake_mutmut(copy, {"a.x_f__mutmut_1": 1})
    monkeypatch.setenv("KEEL_INPUT_MAX_MINUTES", "500")

    _, out = main(capsys)

    assert out["notes"] == ["max_minutes 500 is above 60, the most the step allows: mutmut was capped at 60"]
