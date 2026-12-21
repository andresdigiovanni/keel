---
type: script
description: the mutation run and its judged survivors as the workflow's result
script: mutation_settle.py
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [state, reason, configured, score, threshold, files, mutants, survivors, unjudged, verdicts, tests, notes]
  properties:
    state: { type: string, enum: [done, timeout, failed_env, nothing, skipped, not_run] }
    reason: { type: string }
    configured: { type: boolean }
    score: { type: [integer, "null"] }
    threshold: { type: integer }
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
    verdicts:
      type: array
      items:
        type: object
        required: [mutant, verdict, reason, test]
        properties:
          mutant: { type: string }
          verdict: { type: string, enum: [missing_test, equivalent] }
          reason: { type: string }
          test: { type: string }
    tests:
      type: array
      items:
        type: object
        required: [path, content]
        properties:
          path: { type: string }
          content: { type: string }
    notes: { type: array, items: { type: string } }
limits: { timeout_min: 5 }
---
`mutation_settle.py`: the run's fields (`skipped` when nothing was in scope,
`not_run` when the target could not be resolved — mutation-resolve's reason —
or when the run, or the judge for the survivors it was given, left no
output), the judge's verdicts, and the test
each `missing_test` verdict names, read from the copy. `configured` says
whether the repository has a `[tool.mutmut]` table: the caller blocks on a
`missing_test` only then. Removes the `mutation-*` directory. Always exits 0.
