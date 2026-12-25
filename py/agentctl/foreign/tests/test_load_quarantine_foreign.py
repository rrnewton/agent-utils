"""Dated quarantine samples outside both registered test trees (#3444).

This tree loads no conftest of its own, so which source owns these cases
depends on what else the session collected. The mixed-session tests in
``py/tests/test_load_quarantine_mixed.py`` pin that rule; the bodies stay
empty because collection is what's under test.
"""

from __future__ import annotations

import pytest


def test_quarantine_sample_plain() -> None:
    pass


@pytest.mark.load_quarantine(issue="#3444", expires="2000-01-01")
def test_quarantine_sample_expired() -> None:
    pass


@pytest.mark.load_quarantine(issue="#3444", expires="2999-01-01")
def test_quarantine_sample_future() -> None:
    pass
