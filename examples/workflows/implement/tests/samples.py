"""Sample review findings and verdicts the tests build on."""

from __future__ import annotations


def a_finding(**override) -> dict:
    """A reviewer finding, `id` F1, any field overridden."""
    result = {
        "id": "F1",
        "lens": "correctness",
        "title": "the retry count is not clamped",
        "where": "src/upload.py:12",
        "trigger": "retry with a negative count",
        "outcome": "the loop never ends",
        "fix": "clamp the count at zero",
    }
    result.update(override)
    return result


def a_verdict(**override) -> dict:
    """A verifier verdict, `id` F1 confirmed important, any field overridden."""
    result = {
        "id": "F1",
        "verdict": "confirmed",
        "evidence": "ran the failing case",
        "severity": "important",
    }
    result.update(override)
    return result
