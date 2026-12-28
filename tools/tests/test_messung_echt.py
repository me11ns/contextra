"""Messechtheit: leere Laeufe sind kein Erfolg, rote Schritte bleiben sichtbar, Herkunft steht im Ergebnis."""

import csv
import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_bench_messfehler import TARGET, fake_env, run_main, _load  # noqa: E402

micro = _load("bench_micro_me", "bench_micro.py")
verify = _load("bench_verify_me", "bench_verify.py")
compare = _load("bench_compare_me", "bench_compare.py")
overnight = _load("bench_overnight_me", "bench_overnight.py")
germanquad = _load("eval_germanquad_me", "eval_germanquad.py")


def proc_writes(text):
    def proc(cmd, cwd, env, fh, timeout, **kw):
        if "--no-run" not in cmd:
            fh.write(text)
            fh.flush()
        return SimpleNamespace(rc=0, timeout=False, mem_exceeded=False, rss_mb=1.0, temp_peak_c=None,
                               mem_avail_min_mb=None)
    return proc


class MicroOhneCriterionTest(unittest.TestCase):
    def _run(self, td, text):
        target = dict(TARGET, kind="custom", bench="recovery_x")
        with fake_env(micro, discover_targets=lambda *a, **k: [target], run_proc_monitored=proc_writes(text),
                      load_budgets=lambda root: {"_default": {"timeout_min": 1}}):
            rc = run_main(micro, ["--root", td, "--out-dir", td + "/o", "--no-cooldown"])
        return rc, json.loads((Path(td) / "o" / "results.json").read_text())

    def test_leere_ausgabe_ist_kein_erfolg(self):
        with tempfile.TemporaryDirectory() as td:
            rc, doc = self._run(td, "")
        self.assertEqual(rc, 1)
        self.assertNotIn(doc["steps"][0]["status"], ("PASS", "INFO"))

    def test_messwerte_und_herkunft_stehen_im_ergebnis(self):
        line = "writers=1 readers=4 searches=10 p50_ns=5 p99_ns=9 write_ops=1\n"
        with tempfile.TemporaryDirectory() as td:
            _rc, doc = self._run(td, line)
        self.assertEqual(doc["steps"][0]["metrics"]["w1_p99_ns"], 9)
        self.assertIn("cpu", doc["meta"])


def one_crate(crate="contextra-store"):
    def meta(root, env):
        return ({"pkgs": {crate: {"dir": Path(root) / "c", "features": set(),
                                  "targets": [{"kind": ["lib"], "name": crate}]}},
                 "target_dir": Path(root) / "t"}, "")
    return meta


class VerifyNullTestsTest(unittest.TestCase):
    def test_stress_ohne_einen_einzigen_test_ist_eine_luecke(self):
        leer = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        with tempfile.TemporaryDirectory() as td, fake_env(
                verify, load_workspace_metadata=one_crate(), run_proc_monitored=proc_writes(leer),
                fsync_probe=None, fsync_is_effective=None, thermal_cooldown=None):
            rc = run_main(verify, ["--root", td, "--out-dir", td + "/o", "--suites", "stress",
                                   "--stress-runner", "cargo"])
            steps = json.loads((Path(td) / "o" / "results.json").read_text())["steps"]
        self.assertEqual(rc, 1)
        self.assertEqual(steps[0]["status"], "SKIPPED")


class FortsetzenTest(unittest.TestCase):
    def test_micro_behaelt_die_telemetrie_uebernommener_schritte(self):
        name = "bench__store__wal_bench"
        with tempfile.TemporaryDirectory() as td, fake_env(
                micro, discover_targets=lambda *a, **k: [TARGET, dict(TARGET, bench="neu", kind="custom")],
                run_proc_monitored=proc_writes(""),
                load_budgets=lambda root: {"_default": {"timeout_min": 1}}):
            out = Path(td) / "o"
            out.mkdir()
            (out / "results.json").write_text(json.dumps({"meta": {"commit": "nogit"}, "steps": [
                {"schritt": name, "status": "PASS", "quality": "DEGRADED", "sekunden": 1, "rss_mb": 1,
                 "detail": "", "log": ""}]}))
            (out / "telemetry.csv").write_text("schritt,status,qualitaet\n" + name + ",PASS,DEGRADED\n")
            run_main(micro, ["--root", td, "--resume", str(out), "--no-cooldown"])
            self.assertIn(name + ",PASS,DEGRADED", (out / "telemetry.csv").read_text())

    def test_verify_behaelt_uebernommene_clippy_zeilen(self):
        with tempfile.TemporaryDirectory() as td, fake_env(
                verify, load_workspace_metadata=one_crate(), run_proc_monitored=proc_writes(""),
                fsync_probe=None, fsync_is_effective=None, thermal_cooldown=None):
            out = Path(td) / "o"
            out.mkdir()
            (out / "results.json").write_text(json.dumps({"meta": {"commit": "nogit"}, "steps": [
                {"schritt": "clippy__store", "gruppe": "static", "status": "PASS", "sekunden": 1, "rss_mb": 1,
                 "detail": "ok", "log": ""}]}))
            run_main(verify, ["--root", td, "--resume", str(out), "--suites", "static"])
            csv_file = out / "clippy_by_crate.csv"
            self.assertIn("store,PASS", csv_file.read_text() if csv_file.is_file() else "")


class SichtbarkeitTest(unittest.TestCase):
    def test_uebersicht_zaehlt_jeden_roten_status(self):
        with tempfile.TemporaryDirectory() as td:
            (Path(td) / "lauf").mkdir()
            (Path(td) / "lauf" / "results.json").write_text(json.dumps(
                {"meta": {}, "steps": [{"status": s} for s in ("TIMEOUT", "PARTIAL", "UNGUELTIG", "INVALID", "FAIL")]}))
            _md, rows = compare.build_overview(Path(td))
        self.assertEqual(rows[0]["fail"], 5)

    def test_nachtbericht_nennt_keine_zahlen_roter_scale_schritte(self):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "03_scale"
            out.mkdir()
            (out / "results.json").write_text(json.dumps({"steps": [{"schritt": "gross", "status": "FAIL"}]}))
            with open(out / "scale_curve.csv", "w", newline="") as fh:
                w = csv.writer(fh)
                w.writerow(["schritt", "dokumente", "rss_mb", "einfuegerate_docs_s"])
                w.writerow(["gross", 100000, 1, 1])
            text = "\n".join(overnight._summarize_phase_artifacts(Path(td)))
        self.assertNotIn("100000", text)


class GermanQuadBinaryTest(unittest.TestCase):
    def test_standardbinary_wird_vor_dem_messen_neu_gebaut(self):
        calls = []

        def run(cmd, **kw):
            calls.append([str(c) for c in cmd])
            return SimpleNamespace(returncode=0)

        with tempfile.TemporaryDirectory() as td, mock.patch.multiple(
                germanquad, ROOT=Path(td), fetch=lambda *a: Path(td), rows=lambda *a: []), \
                mock.patch.object(germanquad.subprocess, "run", run):
            run_main(germanquad, ["--modell", "keins"])
        self.assertEqual(calls[0][:3], ["cargo", "build", "--release"])
        self.assertIn("eval-de", calls[0])


class PanikFlaecheTest(unittest.TestCase):
    def test_produktionscode_nach_einem_testblock_zaehlt(self):
        with tempfile.TemporaryDirectory() as td:
            (Path(td) / "src").mkdir()
            (Path(td) / "src" / "lib.rs").write_text(
                "#[cfg(test)]\nmod t { fn a() { None::<u8>.unwrap(); } }\nfn b() { None::<u8>.unwrap(); }\n")
            self.assertEqual(verify.panic_surface(Path(td))["unwrap"], 1)


if __name__ == "__main__":
    unittest.main()
