"""Unit tests for the io helpers."""

from __future__ import annotations
import pytest
import spec_check


@pytest.mark.parametrize(("text", "expected"), [("3", 3), ("", 0), ("x", 0)])
def test_iteration_reads_the_loop_input_and_falls_back_to_zero(text, expected):
    assert spec_check.io_iteration(text) == expected
