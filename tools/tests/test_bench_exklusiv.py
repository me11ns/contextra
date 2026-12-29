"""Ignorierte Wanduhr-Tests laufen im Stresslauf getrennt: abgekuehlt, allein, ohne Thermik-Pause.

Im Lauf vom 2026-12-29 lief `settle_30k_unter_10s` in 22,9 s (Grenze 10 s), waehrend die Harness
den Prozess mehrfach per SIGSTOP zum Abkuehlen anhielt; allein auf abgekuehltem Rechner 8,1-8,8 s.
"""

import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

WURZEL = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(WURZEL / "tools" / "bench"))

from bench_lib.lauf import stress  # noqa: E402
from bench_lib.lauf.konstanten import EXKLUSIVE_TESTS  # noqa: E402
from bench_lib.proc import RunResult  # noqa: E402

NAME = "settle_30k_unter_10s"
AUSGABE = ("     Running unittests src/lib.rs (target/release/deps/contextra_vector-0123456789abcdef)\n\n"
           "running 1 test\ntest segmented_hnsw::tests::%s ... %s\n")


class ExklusivTest(unittest.TestCase):
    def test_namen_existieren_im_workspace(self):
        for crate, namen in EXKLUSIVE_TESTS.items():
            quellen = "".join(p.read_text() for p in (WURZEL / "crates" / f"contextra-{crate}").rglob("*.rs"))
            for name in namen:
                self.assertIn(f"fn {name}(", quellen)

    def lauf(self, ergebnis):
        aufrufe = []

        def fake(ctx, cmd, root, env, fh, timeout, **kw):
            aufrufe.append((cmd, kw))
            r = RunResult()
            r.rc = 0
            if "--ignored" in cmd and cmd[-1] == NAME:
                fh.write(AUSGABE % (NAME, ergebnis))
                r.rc = 0 if ergebnis == "ok" else 101
            return r

        with tempfile.TemporaryDirectory() as tmp:
            pkg = {"name": "contextra-vector", "features": {}, "dir": Path(tmp),
                   "targets": [{"kind": ["lib"], "name": "contextra_vector"}]}
            ctx = SimpleNamespace(
                pkgs={"contextra-vector": pkg}, env={}, root=Path(tmp), outdir=Path(tmp), ncpu=8,
                target_dir=Path(tmp), smoke=True, mem_limit_mb=0.0,
                prof={"ignored": True, "stress_runs": 1, "core_stress_runs": 1},
                args=SimpleNamespace(jobs=1, stress_fast_build=False, stress_runner="nextest", stress_runs=1,
                                     core_stress_runs=None, include_ignored=False, timeout_faktor=1.0,
                                     quiet_wait_min=0.0, cool_target_c=82.0, cool_wait_sec=0.0))
            step = SimpleNamespace(name="stress__vector", log=str(Path(tmp) / "log"),
                                   cpu_user=0.0, cpu_sys=0.0, rss_mb=0.0, metrics={})
            ok = RunResult()
            ok.rc = 0
            with mock.patch.object(stress, "run_proc", lambda *a, **k: ok), \
                    mock.patch.object(stress, "_invoke_run_proc", fake), \
                    mock.patch.object(stress, "_check_run_aborts", lambda *_: None):
                stress.make_stress("contextra-vector")(ctx, step)
        return aufrufe, step.metrics

    def test_wanduhr_test_laeuft_getrennt(self):
        aufrufe, metrics = self.lauf("ok")
        ign = next(c for c, _ in aufrufe if "--run-ignored" in c)
        self.assertIn(NAME, ign[ign.index("-E") + 1])
        self.assertTrue(ign[ign.index("-E") + 1].startswith("not "))
        einzeln = {c[-1]: (c, k) for c, k in aufrufe if "--ignored" in c}
        self.assertEqual(set(einzeln), {NAME, "f08_matrix"})
        self.assertIn("--test-threads=1", einzeln[NAME][0])
        self.assertFalse(einzeln[NAME][1]["allow_thermal_pause"])
        self.assertTrue(einzeln["f08_matrix"][1]["allow_thermal_pause"])
        self.assertEqual((metrics["tests"], metrics["rot"]), (1, 0))

    def test_verfehlte_grenze_bleibt_rot(self):
        _, metrics = self.lauf("FAILED")
        self.assertEqual(metrics["rot"], 1)


if __name__ == "__main__":
    unittest.main()
