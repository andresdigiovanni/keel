# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
