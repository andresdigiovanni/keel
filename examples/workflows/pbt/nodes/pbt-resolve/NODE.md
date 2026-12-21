---
type: script
description: turns the target text into a repository, a base and a head, verified with git
inputs:
  target: { type: string }
  allow_all: { type: string, default: "false" }
script: resolve.py
exit_codes: { 0: done, 10: blocked }
output_format: json
output_schema:
  type: object
  required: [repo, base, head, reason]
  properties:
    repo: { type: string }
    base: { type: string }
    head: { type: string }
    reason: { type: string }
limits: { timeout_min: 10 }
---
`resolve.py`: a target is `[<location>][#<range>]`. `<location>` is a path
to a git repository, or a git URL cloned read-only (every push refused) into
the run's artifacts; left out, the repository the run was launched in.
`<range>` is `<base>..<head>` (a cloned URL's branches read as
`origin/<branch>`) or `all` (the whole repository at `HEAD` against the empty
tree; only with `allow_all`); left out, a path's uncommitted change, or a
URL's whole repository. A bare `<base>..<head>` is a range in the launch
repository. Every ref is verified with `git rev-parse`, and a range's sides
with `git merge-base`. Exit 10 `blocked` with `reason` for a target it cannot
verify. Pull requests are not read: fetch their branch and give the refs.
