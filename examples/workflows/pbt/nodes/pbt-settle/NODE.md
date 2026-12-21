---
type: script
description: the whole property-based audit — coverage, findings and their verdicts — as the workflow's result
script: pbt_settle.py
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [state, reason, covered, not_covered, weak_properties, open_questions, findings, verdicts, tests, notes]
  properties:
    state: { type: string, enum: [ran, skipped, not_run] }
    reason: { type: string }
    covered: { type: array, items: { type: string } }
    not_covered: { type: array, items: { type: string } }
    weak_properties: { type: array, items: { type: string } }
    open_questions: { type: array, items: { type: string } }
    findings:
      type: array
      items:
        type: object
        required: [id, lens, title, where, trigger, outcome, fix]
        properties:
          id: { type: string }
          lens: { type: string }
          title: { type: string }
          where: { type: string }
          trigger: { type: string }
          outcome: { type: string }
          fix: { type: string }
    verdicts:
      type: array
      items:
        type: object
        required: [id, verdict, evidence, severity]
        properties:
          id: { type: string }
          verdict: { type: string, enum: [confirmed, refuted, unproven] }
          evidence: { type: string }
          severity: { type: [string, "null"], enum: [critical, important, minor, null] }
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
`pbt_settle.py`: reads `pbt-resolve` (a blocked target, its reason), `pbt-scope`,
`pbt` and `pbt-verify` from this run's store and prints the audit: `pbt`'s
fields, or `skipped` with pbt-scope's reason when there was nothing to audit,
or `not_run` with pbt-resolve's reason when the target could not be resolved;
`pbt-verify`'s verdicts; `tests`, each test file the audit listed, with its
content. Then removes the audit's temporary
directory. Always exits 0: whoever calls the workflow decides what a
confirmed finding blocks.
