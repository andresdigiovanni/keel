# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.1] - 2026-12-22

### Changed

- Example workflows: `implement` stops at a failing setup command, before any
  agent runs, and `review` launches its verifier only when there is a finding.
- Example workflows: the `pbt` and `mutation` agents no longer load the
  `AGENTS.md` or `CLAUDE.md` of the code they audit.

### Fixed

- `implement` example: files the run's own commands write (such as
  `.coverage`) are no longer committed.
- `implement` example: data files among the tests, and file names with spaces
  or non-ASCII characters, no longer fail the checks.
- `implement` example: once the review, the property-based audit or the
  mutation run asks for changes, the raised line limit holds for the rest of
  the run.
- `implement` example: a spec may list a new test file as `test`.
- `pbt` and `mutation` examples: a target that cannot be resolved ends the run
  with its reason instead of leaving it waiting for a person.

## [0.1.0] - 2026-12-22

### Added

- First release. Workflows as YAML + Markdown folders (`workflow.yaml` and
  `nodes/<node>/NODE.md`): agent nodes on pi, script nodes and approvals,
  `needs`/`when` routing on closed exits, loops, `foreach` and workflow steps
  that call other workflows.
- `keel run`, `resume`, `approve`, `reject`, `answer`, `abort`, `runs`,
  `runs-show`, `workflows`, `validate` and `graph`; `--format json` for
  agents and scripts.
- Live progress on a terminal, a summary block at the end of every run, and
  a per-run and per-node cost limit.
- Two Agent Skills, `keel` and `keel-workflows`, shipped in every release
  archive; `install.sh` installs them for Claude Code or pi.
- `install.sh`: installs the binary from GitHub Releases into
  `~/.local/bin`, verified against `SHA256SUMS`.
