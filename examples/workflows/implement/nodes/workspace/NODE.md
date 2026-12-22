---
type: script
description: the run's worktree on its branch, the setup command and the baseline suite
script: workspace.py
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [dir]
  properties:
    dir: { type: string }
limits: { timeout_min: 30 }
---
`workspace.py`: `~/.keel/worktrees/<run-id>` on the branch from
`origin/<default>` (the local `<default>` in a repository without an
origin), the setup command, then the suite recorded in
`baseline.json`; then the repository's own conventions, added to
`facts.json`: `hooks_config`, its `.pre-commit-config.yaml` (empty without
one), and `rules`, the `AGENTS.md`, `CLAUDE.md` and `CONTRIBUTING.md` it has;
and the hooks that already fail with no change, as `hooks_red` in
`baseline.json`. Prints `{dir}`: the directory every later step runs in.
`generated.json` lists the untracked files the two commands wrote, which
are never part of the change. A git failure or a failing setup command
exits 2 (`failed`) and parks the run: fix it, then `keel resume`.
