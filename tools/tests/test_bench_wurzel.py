#!/usr/bin/env python3
"""B-1083: kein Messskript nimmt die Messwurzel aus dem cwd; `--root` hat ueberall dieselbe Vorgabe."""
from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "bench"))

import bench_doctor  # noqa: E402
import bench_micro  # noqa: E402
import bench_overnight  # noqa: E402
import bench_scale  # noqa: E402
import bench_verify  # noqa: E402

# Skript -> erste Funktion, der die aufgeloeste Wurzel uebergeben wird
ERSTE_NUTZUNG = [
    (bench_verify, "ensure_local_toolchain", 0),
    (bench_micro, "ensure_local_toolchain", 0),
    (bench_scale, "ensure_local_toolchain", 0),
    (bench_doctor, "collect_diagnostics", 0),
    (bench_overnight, "_build_phase_specs", 1),
]


class _Wurzel(Exception):
    pass


def _wurzel_von(modul, funktion: str, stelle: int, argv: list) -> Path:
    def merke(*a, **_k):
        raise _Wurzel(a[stelle])

    with mock.patch.object(modul, funktion, side_effect=merke), \
         mock.patch.object(sys, "argv", [modul.__name__ + ".py"] + argv), \
         mock.patch("builtins.print"):
        try:
            modul.main()
        except _Wurzel as gefunden:
            return Path(gefunden.args[0])
    raise AssertionError(f"{modul.__name__} hat {funktion} nicht erreicht")


class MesswurzelTest(unittest.TestCase):
    def setUp(self):
        self.alt = os.getcwd()
        self.tmp = tempfile.TemporaryDirectory()
        os.chdir(self.tmp.name)

    def tearDown(self):
        os.chdir(self.alt)
        self.tmp.cleanup()

    def test_ohne_root_zaehlt_der_skriptpfad(self):
        for modul, funktion, stelle in ERSTE_NUTZUNG:
            with self.subTest(modul.__name__):
                self.assertEqual(_wurzel_von(modul, funktion, stelle, ["--dry-run"] if modul is bench_overnight else []),
                                 REPO_ROOT)

    def test_root_wird_relativ_zum_cwd_aufgeloest(self):
        ziel = Path(self.tmp.name).resolve() / "baum"
        ziel.mkdir()
        for modul, funktion, stelle in ERSTE_NUTZUNG:
            with self.subTest(modul.__name__):
                extra = ["--dry-run"] if modul is bench_overnight else []
                self.assertEqual(_wurzel_von(modul, funktion, stelle, ["--root", "baum"] + extra), ziel)


class BerichtNenntStandTest(unittest.TestCase):
    """Jeder Bericht nennt den gemessenen Commit und ob uncommittete Aenderungen vorlagen."""

    STAND = {"commit": "abc1234", "dirty": True, "diff_sha256": "0"}

    def test_verify(self):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "out"
            meta = {**self.STAND, "profil": "laptop", "suites": ["static"], "duration_min": 0, "host": "h",
                    "stress_runner": "cargo", "stress_fast_build": False}
            out.mkdir()
            bench_verify._write_outputs(out, Path(td), meta, [], [])
            text = (out / "summary.md").read_text(encoding="utf-8")
        self.assertIn("abc1234", text)
        self.assertIn("ungespeicherte Aenderungen: True", text)

    def test_doctor(self):
        with tempfile.TemporaryDirectory() as td, \
             mock.patch.object(bench_doctor, "git_state", return_value=self.STAND), \
             mock.patch.object(bench_doctor, "_check_cmd", return_value=(True, "ok")), \
             mock.patch.object(sys, "argv", ["bench_doctor.py", "--data-dir", td, "--probe-sec", "0.1"]), \
             mock.patch("builtins.print") as ausgabe:
            bench_doctor.main()
        text = "".join(str(a) for c in ausgabe.call_args_list for a in c.args)
        self.assertIn("abc1234", text)
        self.assertIn("ungespeicherte Aenderungen: True", text)

    def test_overnight(self):
        meta = {**self.STAND, "profil": "laptop", "start": "s", "duration_min": 0}
        with tempfile.TemporaryDirectory() as td, \
             mock.patch.object(bench_overnight, "write_atomic") as schreibe, \
             mock.patch.object(bench_overnight, "write_json_atomic"):
            bench_overnight._write_consolidated_report(Path(td), Path(td), meta, [], None)
        text = schreibe.call_args_list[0].args[1]
        self.assertIn("ungespeicherte Aenderungen: True", text)


if __name__ == "__main__":
    unittest.main()
