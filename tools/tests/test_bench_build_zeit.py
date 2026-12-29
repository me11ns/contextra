"""Der Testbuild hat eine eigene, groessere Zeitgrenze als ein Testlauf (engine: > 3600 s)."""

import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bench"))

from bench_lib.lauf import stress  # noqa: E402
from bench_lib.lauf.konstanten import TEST_TIMEOUT  # noqa: E402
from bench_lib.proc import RunResult  # noqa: E402

PKG = {"name": "contextra-engine", "features": {}, "targets": [{"kind": ["lib"], "name": "contextra_engine"}]}


class BuildZeitgrenzeTest(unittest.TestCase):
    def lauf(self, make):
        gesehen = []

        def zeitueberschreitung(*a, **_kw):
            # run_proc(cmd, ..., timeout) und _invoke_run_proc(ctx, cmd, ..., timeout)
            cmd, timeout = (a[0], a[4]) if isinstance(a[0], list) else (a[1], a[5])
            gesehen.append((cmd, timeout))
            r = RunResult()
            r.rc, r.timeout = -9, True
            return r

        with tempfile.TemporaryDirectory() as tmp:
            ctx = SimpleNamespace(
                pkgs={"contextra-engine": {**PKG, "dir": Path(tmp)}}, env={}, root=Path(tmp), ncpu=8, prof={},
                target_dir=Path(tmp), outdir=Path(tmp), smoke=False, stress_excluded={}, stress_feat_fail={},
                args=SimpleNamespace(jobs=1, stress_fast_build=False, stress_runner="cargo", timeout_faktor=1.0))
            step = SimpleNamespace(log=str(Path(tmp) / "log"), cpu_user=0.0, cpu_sys=0.0, rss_mb=0.0, metrics={})
            with mock.patch.object(stress, "run_proc", zeitueberschreitung), \
                    mock.patch.object(stress, "_invoke_run_proc", zeitueberschreitung), \
                    mock.patch.object(stress, "_check_run_aborts", lambda *_: None):
                status, detail = make("contextra-engine")(ctx, step)
        return gesehen, status, detail

    def test_build_bekommt_eigene_grenze_und_nennt_sie(self):
        for make in (stress.make_stress, stress.make_stress_build):
            with self.subTest(make.__name__):
                gesehen, status, detail = self.lauf(make)
                self.assertIn("--no-run", gesehen[0][0])
                self.assertGreaterEqual(gesehen[0][1], 4 * TEST_TIMEOUT)
                self.assertEqual(status, "FAIL")
                self.assertIn(f"Zeitgrenze {gesehen[0][1]} s", detail)


if __name__ == "__main__":
    unittest.main()
