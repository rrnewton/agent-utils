#!/usr/bin/env python3
"""Offline checks of share-report.py and start-time.py with stubbed HTCondor commands."""
import importlib.util
import pathlib
import types
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).parent


def load(name: str) -> types.ModuleType:
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / f"{name}.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Measure(unittest.TestCase):
    def test_shares_clip_to_window(self) -> None:
        lines = ["a 50 150", "a 180 undefined", "b 100 125", "b undefined 0", "b 300 400"]
        self.assertEqual(load("share-report").shares(lines, 100, 200), {"a": 70, "b": 25})

    def test_trial_reads_queue_to_start(self) -> None:
        module = load("start-time")
        answers = {"condor_submit": "7.0 - 7.0", "condor_q": "100 117"}
        with mock.patch.object(module, "out", lambda *c: answers[c[0]]):
            self.assertEqual(module.trial("box"), 17)


if __name__ == "__main__":
    unittest.main()
