---
type: script
description: mutmut on the changed files of the copy, and every mutant's status
inputs:
  output: { type: string }
  dir: { type: string }
  files: { type: string }
  max_minutes: { type: string, default: "20" }
script: run.py
exit_codes: { 0: done, 10: timeout, 11: failed_env, 12: nothing }
output_format: json
output_schema:
  type: object
  required: [state, reason, configured, score, files, mutants, survivors, unjudged, notes]
  properties:
    state: { type: string }
    reason: { type: string }
    configured: { type: boolean }
    score: { type: [integer, "null"] }
    files: { type: array, items: { type: string } }
    mutants: { type: object, additionalProperties: { type: integer } }
    survivors:
      type: array
      items:
        type: object
        required: [name, file, diff]
        properties:
          name: { type: string }
          file: { type: string }
          diff: { type: string }
    unjudged: { type: integer }
    notes: { type: array, items: { type: string } }
limits: { timeout_min: 90 }
---
`run.py`, in the copy: the repository's mutmut settings (`[tool.mutmut]`, else
`[mutmut]` of `setup.cfg`), or generated ones, with `only_mutate` set to the
changed files they let mutmut mutate; a `.venv` built there with mutmut 3.10.0
and pytest, whatever the repository declares; `mutmut run`, stopped past
`max_minutes` (at most 60; exit 10 `timeout`, the statuses so far still
counted); each mutant's status from `mutants/*.meta` and the diff of up to 25
survivors (`unjudged` counts the rest). Settings that cannot be rewritten, a
setup command or mutmut failing exit 11 `failed_env`; no mutable changed file
exits 12 `nothing`.
