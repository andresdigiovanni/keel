---
type: script
description: joins the four reviewers' findings with review-verify's verdicts as the workflow's result
script: review_settle.py
exit_codes: { 0: done }
output_format: json
output_schema:
  type: object
  required: [confirmed, unproven, accepted, blocking, findings, verdicts, open_questions, notes]
  properties:
    confirmed: { type: array, items: { type: object } }
    unproven: { type: array, items: { type: object } }
    accepted: { type: array, items: { type: object } }
    blocking: { type: integer }
    findings: { type: array, items: { type: object } }
    verdicts: { type: array, items: { type: object } }
    open_questions: { type: array, items: { type: object } }
    notes: { type: array, items: { type: string } }
limits: { timeout_min: 5 }
---
`review_settle.py`: reads `review-resolve` (a blocked target, its reason),
`review-intent`, `review-correctness`, `review-tests`, `review-design` and
`review-verify` from this run's store and prints every finding, every
verdict and their join: `confirmed` (with verdict, severity and evidence),
`unproven` (no verdict, or an unproven one), `accepted` (a person's
recorded decision took the risk), `blocking`, the count of confirmed
critical or important findings, and `open_questions`, each lens's
`cannot_verify` and `declined` entries as `{lens, kind, text}`. A step
without output is a note, and so is a blocked target's reason. Removes the
temporary copy `review-scope` reviewed in, working tree or head alike.
Always exits 0: whoever calls the workflow decides what `blocking` stops.
