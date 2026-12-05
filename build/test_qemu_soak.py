#!/usr/bin/env python3
"""Unit tests for build/qemu-soak.py's sample parser and growth verdict."""

import importlib.util
import os
import types
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


def load_soak():
    path = os.path.join(HERE, "qemu-soak.py")
    spec = importlib.util.spec_from_file_location("qemu_soak", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


soak = load_soak()


def args(duration=45):
    return types.SimpleNamespace(duration=duration)


def sample_text(rows, done=True):
    lines = [
        f"SOAK t={t} rss_kb={rss} fds={fds} procs={procs}"
        for (t, rss, fds, procs) in rows
    ]
    if done:
        lines.append("SOAK DONE")
    return "\n".join(lines)


class SoakVerdictTests(unittest.TestCase):
    def test_stable_run_passes(self):
        rows = [(t, 10000, 40, 20) for t in (0, 5, 10, 15, 20)]
        self.assertEqual(soak.evaluate(sample_text(rows), args()), 0)

    def test_missing_done_fails(self):
        rows = [(t, 10000, 40, 20) for t in (0, 5, 10)]
        self.assertEqual(soak.evaluate(sample_text(rows, done=False), args()), 1)

    def test_too_few_samples_fails(self):
        self.assertEqual(soak.evaluate(sample_text([(0, 10000, 40, 20)]), args()), 1)

    def test_process_growth_fails(self):
        rows = [(0, 10000, 40, 20), (5, 10000, 40, 20), (10, 10000, 40, 20)]
        rows += [(15, 10000, 40, 40), (20, 10000, 40, 40)]
        self.assertEqual(soak.evaluate(sample_text(rows), args()), 1)

    def test_fd_growth_fails(self):
        rows = [(0, 10000, 40, 20), (5, 10000, 40, 20), (10, 10000, 40, 20)]
        rows += [(15, 10000, 500, 20), (20, 10000, 500, 20)]
        self.assertEqual(soak.evaluate(sample_text(rows), args()), 1)

    def test_rss_growth_fails(self):
        rows = [(0, 10_000, 40, 20), (5, 10_000, 40, 20), (10, 10_000, 40, 20)]
        rows += [(15, 100_000, 40, 20), (20, 100_000, 40, 20)]
        self.assertEqual(soak.evaluate(sample_text(rows), args()), 1)


if __name__ == "__main__":
    unittest.main()
