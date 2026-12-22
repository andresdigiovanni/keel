"""Tests for verify.scope_check: the change stays inside the spec's scope."""

from __future__ import annotations
import subprocess
from pathlib import Path
import verify


def git(*args: str, cwd: Path) -> str:
    done = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, check=True)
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
    path.mkdir(parents=True)
    git("init", "-b", "main", cwd=path)
    git("config", "user.email", "t@example.com", cwd=path)
    git("config", "user.name", "T", cwd=path)
    (path / "src").mkdir()
    (path / "src" / "mod.py").write_text("def helper():\n    pass\n")
    (path / "tests").mkdir()
    (path / "tests" / "test_mod.py").write_text("def test_helper():\n    assert True\n")
    git("add", "-A", cwd=path)
    git("commit", "-m", "init", cwd=path)
    return path


def check(work: Path, spec: dict | None = None) -> list[str]:
    """verify.scope_check on `work`'s uncommitted change against HEAD."""
    value = a_spec(["src/mod.py"]) if spec is None else spec
    return verify.scope_check(work, "HEAD", value)


def test_a_changed_file_no_task_lists_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "other.py").write_text("x = 1\n")

    problems = check(work)

    assert problems == ["src/other.py is not a task file of the spec"]


def test_a_task_file_changed_is_not_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")

    assert check(work) == []


def test_a_lockfile_is_allowed_when_the_spec_declares_the_dependency(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "uv.lock").write_text("lock\n")
    spec = a_spec(["src/mod.py"])
    spec["dependencies"] = [{"name": "tenacity", "decision": "D1"}]
    spec["decisions"] = [
        {
            "id": "D1",
            "question": "add it?",
            "options": ["yes", "no"],
            "recommendation": "yes",
        }
    ]

    assert check(work, spec) == []


def test_a_lockfile_without_a_dependency_decision_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    (work / "uv.lock").write_text("lock\n")

    problems = check(work)

    assert problems == ["uv.lock is not a task file of the spec"]


def test_a_deleted_file_listed_with_action_delete_is_not_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").unlink()
    spec = a_spec([])
    spec["tasks"][0]["files"] = [{"path": "src/mod.py", "action": "delete"}]

    assert check(work, spec) == []


def test_a_deleted_test_listed_with_action_delete_is_not_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").unlink()
    spec = a_spec([])
    spec["tasks"][0]["files"] = [{"path": "tests/test_mod.py", "action": "delete"}]

    assert check(work, spec) == []


def test_a_deleted_file_listed_with_another_action_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").unlink()

    assert check(work, a_spec(["src/mod.py"])) == [
        "src/mod.py is deleted but its action is not delete"
    ]


def test_an_ignored_untracked_file_is_not_a_change(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / ".gitignore").write_text("junk.txt\n")
    # the ignore rule itself is part of the base, not a change
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    (work / "junk.txt").write_text("ignored\n")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")

    assert check(work) == []


def test_an_untracked_egg_info_directory_is_build_output_not_a_change(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    return 1\n")
    info = work / "src" / "calc.egg-info"
    info.mkdir()
    (info / "PKG-INFO").write_text("Name: calc\n")

    assert check(work, a_spec(["src/mod.py"])) == []


def test_a_new_public_definition_the_surfaces_do_not_list_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\ndef public_thing():\n    pass\n"
    )

    problems = check(work)

    assert problems == [
        "public definition mod.public_thing is not a surface of the spec"
    ]


def test_a_new_public_definition_a_surface_lists_is_not_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\ndef public_thing():\n    pass\n"
    )
    spec = a_spec(["src/mod.py"], surfaces=["mod.public_thing"])

    assert check(work, spec) == []


def test_a_new_private_definition_is_not_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\ndef _private_thing():\n    pass\n"
    )

    assert check(work) == []


def test_a_definition_that_exists_at_the_base_is_not_new(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\ndef public_thing():\n    return 1\n"
    )
    # public_thing becomes part of the base: amend it in before the change
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\ndef public_thing():\n    return 2\n"
    )

    assert check(work) == []


def test_a_public_class_definition_is_checked_too(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n\n\nclass Thing:\n    pass\n"
    )

    problems = check(work)

    assert problems == [
        "public definition mod.Thing is not a surface of the spec"
    ]


def test_a_surface_with_the_src_layout_dotted_module_name_is_accepted(tmp_path):
    work = make_repo(tmp_path / "repo")
    package = work / "src" / "pkg"
    package.mkdir()
    (package / "mod.py").write_text("def check():\n    pass\n")
    spec = a_spec(["src/pkg/mod.py"], surfaces=["pkg.mod.check"])

    assert check(work, spec) == []


def test_a_surface_matching_only_the_trailing_module_and_function_is_accepted(
    tmp_path,
):
    work = make_repo(tmp_path / "repo")
    inner = work / "src" / "pkg" / "inner"
    inner.mkdir(parents=True)
    (inner / "mod.py").write_text("def public_thing():\n    pass\n")
    spec = a_spec(["src/pkg/inner/mod.py"], surfaces=["mod.public_thing"])

    assert check(work, spec) == []


def test_a_package_init_definition_is_named_after_the_package(tmp_path):
    work = make_repo(tmp_path / "repo")
    package = work / "src" / "calc"
    package.mkdir()
    (package / "__init__.py").write_text("def multiply():\n    pass\n")

    undeclared = a_spec(["src/calc/__init__.py"])
    declared = a_spec(["src/calc/__init__.py"], surfaces=["calc.multiply"])

    assert check(work, undeclared) == [
        "public definition calc.multiply is not a surface of the spec"
    ]
    assert check(work, declared) == []


def test_changed_lines_above_one_point_five_times_the_forecast_are_an_error(
    tmp_path,
):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n" + "\n".join(f"line{i} = {i}" for i in range(30))
    )
    spec = a_spec(["src/mod.py"])
    spec["forecast_lines"] = 10

    problems = check(work, spec)

    assert problems == ["changed lines 30 exceed 15 (1.5 x forecast_lines 10)"]


def test_lockfile_lines_do_not_count_against_the_forecast(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text("def helper():\n    pass\n# touched\n")
    (work / "uv.lock").write_text("\n".join(f"line{i}" for i in range(100)) + "\n")
    spec = a_spec(["src/mod.py"])
    spec["forecast_lines"] = 2
    spec["dependencies"] = [{"name": "tenacity", "decision": "D1"}]
    spec["decisions"] = [
        {
            "id": "D1",
            "question": "add it?",
            "options": ["yes", "no"],
            "recommendation": "yes",
        }
    ]

    assert check(work, spec) == []


def test_a_deleted_test_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").unlink()
    spec = a_spec(["tests/test_mod.py"])

    problems = check(work, spec)

    assert problems == ["tests/test_mod.py deletes a test"]


def test_a_newly_skipped_test_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").write_text(
        "import pytest\n\n\n@pytest.mark.skip\ndef test_helper():\n    assert True\n"
    )
    spec = a_spec(["tests/test_mod.py"])

    problems = check(work, spec)

    assert problems == ["tests/test_mod.py skips a test"]


def test_a_newly_xfailed_test_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").write_text(
        "import pytest\n\n\n@pytest.mark.xfail\ndef test_helper():\n    assert True\n"
    )
    spec = a_spec(["tests/test_mod.py"])

    problems = check(work, spec)

    assert problems == ["tests/test_mod.py skips a test"]


def test_a_removed_assertion_in_an_existing_test_is_an_error(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").write_text(
        "def test_helper():\n    x = 1\n    # assert gone\n"
    )
    spec = a_spec(["tests/test_mod.py"])

    problems = check(work, spec)

    assert problems == ["tests/test_mod.py loosens an existing test"]


def test_a_test_that_already_failed_at_the_base_may_lose_its_assertion(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").write_text(
        "def test_helper():\n    x = 1\n    # assert gone\n"
    )
    # the loosened test is part of the base: amend it in before the change
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    (work / "tests" / "test_mod.py").write_text(
        "def test_helper():\n    x = 2\n    # assert gone\n"
    )
    spec = a_spec(["tests/test_mod.py"])

    assert check(work, spec) == []


def test_a_module_level_pytestmark_skip_is_a_skip(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").write_text(
        "import pytest\n\n\n"
        "pytestmark = pytest.mark.skip\n\n\n"
        "def test_helper():\n    assert True\n"
    )
    spec = a_spec(["tests/test_mod.py"])

    problems = check(work, spec)

    assert problems == ["tests/test_mod.py skips a test"]


def test_a_self_skip_test_call_is_a_skip(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_mod.py").write_text(
        "import unittest\n\n\n"
        "class TestHelper(unittest.TestCase):\n"
        "    def test_helper(self):\n"
        "        self.assertTrue(True)\n"
        "        self.skipTest('later')\n"
    )
    spec = a_spec(["tests/test_mod.py"])

    problems = check(work, spec)

    assert problems == ["tests/test_mod.py skips a test"]


def test_removing_a_self_assert_call_loosens_a_test(tmp_path):
    work = make_repo(tmp_path / "repo")
    # the base proves two things with unittest assertions
    (work / "tests" / "test_mod.py").write_text(
        "import unittest\n\n\n"
        "class TestHelper(unittest.TestCase):\n"
        "    def test_helper(self):\n"
        "        self.assertTrue(True)\n"
        "        self.assertEqual(1, 1)\n"
    )
    git("add", "-A", cwd=work)
    git("commit", "--amend", "--no-edit", cwd=work)
    # the change drops one of them
    (work / "tests" / "test_mod.py").write_text(
        "import unittest\n\n\n"
        "class TestHelper(unittest.TestCase):\n"
        "    def test_helper(self):\n"
        "        self.assertTrue(True)\n"
    )
    spec = a_spec(["tests/test_mod.py"])

    problems = check(work, spec)

    assert problems == ["tests/test_mod.py loosens an existing test"]


def test_an_added_test_file_may_add_assertions_freely(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "tests" / "test_new.py").write_text(
        "import pytest\n\n\n@pytest.mark.skip\ndef test_new():\n    assert True\n"
    )
    spec = a_spec(["tests/test_new.py"])
    spec["tasks"][0]["files"] = [{"path": "tests/test_new.py", "action": "create"}]

    assert check(work, spec) == []


def change_files(work: Path, count: int) -> list[str]:
    paths = []
    for index in range(count):
        (work / "src" / f"m{index}.py").write_text("x = 1\n")
        paths.append(f"src/m{index}.py")
    return paths


def test_without_a_limit_any_file_count_is_in_scope(tmp_path):
    work = make_repo(tmp_path / "repo")

    assert verify.scope_check(work, "HEAD", a_spec(change_files(work, 16))) == []


def test_a_raised_line_cap_admits_what_the_forecast_alone_refuses(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n" + "\n".join(f"line{i} = {i}" for i in range(30))
    )
    spec = a_spec(["src/mod.py"])
    spec["forecast_lines"] = 10

    assert verify.scope_check(work, "HEAD", spec, max_lines=400) == []


def test_a_change_over_a_raised_line_cap_names_that_cap(tmp_path):
    work = make_repo(tmp_path / "repo")
    (work / "src" / "mod.py").write_text(
        "def helper():\n    pass\n" + "\n".join(f"line{i} = {i}" for i in range(30))
    )
    spec = a_spec(["src/mod.py"])
    spec["forecast_lines"] = 10

    problems = verify.scope_check(work, "HEAD", spec, max_lines=20)

    assert problems == [
        "changed lines 30 exceed 20 (the 20-line concern limit, raised after an iteration asked for changes)"
    ]
