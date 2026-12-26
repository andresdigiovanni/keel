# Instructions for coding agents

This project follows the rules in `.standard/STANDARD.md`.

- Run `make check` and `make test` before you finish a change.
- Write commit messages as `<type>[(scope)][!]: <description>`, with one of
  these types: feat, fix, perf, refactor, docs, test, build, ci, style, chore,
  revert. Mark breaking changes with `!`.
- Do not edit `CHANGELOG.md` or create version tags. `make release` does both,
  and a person decides when to run it.
- Do not skip the Git hooks with `--no-verify`. Fix what they report.
- Do not edit the files in `.standard/`, except for `.standard/config`.
