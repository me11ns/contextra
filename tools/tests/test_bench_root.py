#!/usr/bin/env python3
"""B-1083: bench_all.py misst die Repo-Wurzel aus dem Skriptpfad, nie einen Klon aus dem cwd.

Ein Klon von GitHub misst einen anderen Stand als der lokale Code. Er ist deshalb nur
auf ausdrueckliche Option (`--klonen`) erlaubt.
"""
from __future__ import annotations

import importlib.util
import os
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

_BENCH = Path(__file__).resolve().parents[1] / "bench"
REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(_BENCH))

_spec = importlib.util.spec_from_file_location("contextra_bench_all_root", _BENCH / "bench_all.py")
ba = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = ba
_spec.loader.exec_module(ba)

from bench_lib.lauf import konstanten  # noqa: E402


def _kein_klon(*_a, **_k):
    raise AssertionError("ohne --klonen darf kein git clone laufen")


class WurzelAusSkriptpfadTest(unittest.TestCase):
    def test_aufruf_aus_fremdem_verzeichnis_misst_lokale_wurzel(self):
        alt = os.getcwd()
        with tempfile.TemporaryDirectory() as td:
            os.chdir(td)
            try:
                with mock.patch.object(ba.subprocess, "run", side_effect=_kein_klon):
                    root = ba.find_root(SimpleNamespace(root=None, repo_url=konstanten.REPO_URL, klonen=False))
            finally:
                os.chdir(alt)
        self.assertEqual(root, REPO_ROOT)

    def test_fremde_wurzel_ohne_workspace_bricht_ab_statt_zu_klonen(self):
        with tempfile.TemporaryDirectory() as td:
            with mock.patch.object(ba.subprocess, "run", side_effect=_kein_klon):
                with self.assertRaises(SystemExit):
                    ba.find_root(SimpleNamespace(root=td, repo_url=konstanten.REPO_URL, klonen=False))


if __name__ == "__main__":
    unittest.main()
