"""Tests fuer Mess-, Hygiene-, Verdrahtungs- und Validierungsfixes (Paket A)."""

from __future__ import annotations

import copy
import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

_BENCH_DIR = Path(__file__).resolve().parents[1] / "bench"
if str(_BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(_BENCH_DIR))

import bench_all  # noqa: E402
import bench_scale  # noqa: E402
import bench_verify  # noqa: E402
from bench_lib import hardware, stats  # noqa: E402


from bench_lib.stats import parse_custom_bench_metrics  # noqa: E402
from bench_lib.lauf import auswertung, basis  # noqa: E402


def _ok_storebench_doc(**over):
    ok = lambda v: {"status": "ok", "data": {"median": v}}  # noqa: E731
    doc = {
        "repeats": 5,
        "corpus_chunks": 10000,
        "contextra": {
            "cold_start_total_ms": ok(10.0),
            "search_1t_p50_ms": ok(1.5),
            "write_docs_per_sec": ok(500.0),
            "erasure_hits": {"status": "ok", "data": {"median": 0.0, "max": 0.0}},
            "search_under_load": {"status": "ok", "data": {"p99_9_ms": 5.0, "over_30ms": 0, "write_rate_docs_per_sec": 100.0}},
            "crash": {
                "status": "ok",
                "data": {
                    "total_acked_writes": 4000,
                    "lost_acked_writes": 0,
                    "partial_states": 0,
                    "open_failures": 0,
                },
            },
        },
    }
    doc.update(over)
    return doc


def _ctx(smoke: bool = False):
    return SimpleNamespace(smoke=smoke)


class HardwareFixesTest(unittest.TestCase):
    def test_telemetry_window_emits_temp_start_c_and_intel_no_turbo(self):
        tw = hardware.TelemetryWindow()
        before_cpu = {"cur_mhz": 2000.0, "governor": "performance", "amd_boost": False, "intel_no_turbo": True, "load1_per_cpu": 0.1}
        after_cpu = {"cur_mhz": 2100.0, "governor": "performance", "amd_boost": False, "intel_no_turbo": True, "load1_per_cpu": 0.1}
        with mock.patch.object(hardware, "read_vmstat", return_value={"pswpin": 0, "pswpout": 0, "pgmajfault": 0}), \
             mock.patch.object(hardware, "read_meminfo", return_value={"mem_available_mb": 4096.0, "swap_used_mb": 0.0}), \
             mock.patch.object(hardware, "read_thermal_sensors", return_value={"cpu_temp_c": 70.0}), \
             mock.patch.object(hardware, "read_cpu_freq_info", side_effect=[before_cpu, after_cpu]), \
             mock.patch.object(hardware, "read_memory_pressure", return_value=None), \
             mock.patch.object(hardware, "read_cgroup_limits", return_value={"ncpu": 4, "cpu_quota_cpus": None, "cgroup_memory_max_mb": None, "nice_level": 0}):
            tw.start()
            summary = tw.finish(temp_peak_c=74.0)
        self.assertEqual(summary["temp_start_c"], 70.0)
        self.assertEqual(summary["temp_before_c"], 70.0)
        self.assertTrue(summary["intel_no_turbo"])
        quality, reasons, _ = hardware.grade_quality(summary, is_durability=False, durability_valid=True)
        self.assertEqual(quality, "CLEAN", reasons)

    def test_red_statuses_include_partial_and_ungueltig(self):
        self.assertIn("PARTIAL", hardware.RED_STATUSES)
        self.assertIn("UNGUELTIG", hardware.RED_STATUSES)


class StatsFixesTest(unittest.TestCase):
    def test_criterion_collect_extracts_mad_ns(self):
        with tempfile.TemporaryDirectory() as td:
            est = Path(td) / "grp" / "case" / "new" / "estimates.json"
            est.parent.mkdir(parents=True)
            est.write_text(json.dumps({
                "mean": {"point_estimate": 100.0, "confidence_interval": {"lower_bound": 90.0, "upper_bound": 110.0}},
                "median": {"point_estimate": 95.0},
                "std_dev": {"point_estimate": 5.0},
                "median_abs_dev": {"point_estimate": 3.5},
            }), encoding="utf-8")
            rows = stats.criterion_collect(Path(td), "t")
            self.assertEqual(len(rows), 1)
            self.assertEqual(rows[0]["mad_ns"], 3.5)

    def test_scale_findings_extracts_written_per_disk_byte(self):
        doc = {
            "intervals": [{
                "docs_inserted": 1000, "insert_rate_docs_per_sec": 500.0,
                "search_p50_ns": 1000, "search_p95_ns": 2000, "search_p99_ns": 3000,
                "rss_bytes": 1048576, "settled": True, "recall_at_10": 0.95,
                "hybrid_p50_ns": 1500, "hybrid_p99_ns": 2500,
            }],
            "reopen": {"open_ms": 5.0, "first_query_ms": 1.0, "hits": 10, "recall_at_10": 0.95},
            "invalid_reasons": [],
            "erase": {
                "docs_erased": 10, "found_before": 10, "found_after": 0,
                "written_per_disk_byte": 1.25,
                "written_per_disk_byte_device": 1.1,
                "written_per_disk_byte_cgroup": 1.3,
            },
        }
        metrics, probs = stats.scale_findings(copy.deepcopy(doc), 0.9)
        self.assertEqual(probs, [])
        self.assertEqual(metrics["written_per_disk_byte"], 1.25)
        self.assertEqual(metrics["written_per_disk_byte_device"], 1.1)
        self.assertEqual(metrics["written_per_disk_byte_cgroup"], 1.3)

        bad = copy.deepcopy(doc)
        bad["erase"]["written_per_disk_byte"] = -0.5
        _, probs_bad = stats.scale_findings(bad, 0.9)
        self.assertTrue(any("written_per_disk_byte" in p for p in probs_bad))

        ab6_fail = copy.deepcopy(doc)
        ab6_fail["erase"]["ab6_ok"] = False
        _, probs_ab6 = stats.scale_findings(ab6_fail, 0.9)
        self.assertTrue(any("ab6_ok" in p for p in probs_ab6))


class BenchAllFixesTest(unittest.TestCase):
    def _run_storebench(self, doc, smoke=False):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "sb.json"
            out.write_text(json.dumps(doc), encoding="utf-8")
            step = basis.Step("harness", "harness_storebench", env={"_STOREBENCH_OUT": str(out)})
            auswertung.post_storebench(step, "", _ctx(smoke=smoke), 0)
            return step

    def test_post_storebench_catches_hygiene_decisive_and_red_stages(self):
        s_hyg = self._run_storebench(_ok_storebench_doc(hygiene={"valid": False, "invalid_reasons": ["swap active"]}))
        self.assertTrue(s_hyg.force_fail)
        self.assertIn("hygiene", s_hyg.detail)

        s_dec = self._run_storebench(_ok_storebench_doc(rule_evaluation={"decisive": False, "recommendation": "unentschieden"}))
        self.assertTrue(s_dec.force_fail)
        self.assertIn("decisive=false", s_dec.detail)

        s_dec_smoke = self._run_storebench(_ok_storebench_doc(rule_evaluation={"decisive": False}), smoke=True)
        self.assertFalse(s_dec_smoke.force_fail)
        self.assertIn("decisive=false", s_dec_smoke.detail)

        s_stage = self._run_storebench(_ok_storebench_doc(stages=[{
            "count": 1000,
            "contextra": {"erasure_hits": {"status": "ok", "data": {"max": 1.0}}},
            "sqlite": {},
        }]))
        self.assertTrue(s_stage.force_fail)
        self.assertIn("erasure_hits", s_stage.detail)

    def test_parse_custom_bench_metrics_recovery_sigkill(self):
        out = "\n".join([
            '{"engine":"contextra","keys":2000,"rep":0,"reopen_ms":12.5}',
            '{"engine":"contextra","keys":2000,"rep":1,"reopen_ms":14.5}',
            '{"engine":"redb","keys":2000,"rep":0,"reopen_ms":8.0,"invalid_reasons":["tmpfs"]}',
        ])
        metrics, rows = parse_custom_bench_metrics("bench__bench__recovery_sigkill", out)
        self.assertEqual(metrics["reopen_contextra_ms"], 13.5)
        self.assertEqual(metrics["reopen_contextra_reps"], 2)
        self.assertEqual(metrics["reopen_redb_ms"], 8.0)
        self.assertEqual(metrics["recovery_invalid_reasons"], "tmpfs")
        self.assertEqual(len(rows), 3)

    def test_post_r1_measure_records_page_cache_fields(self):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "r1.json"
            out.write_text(json.dumps({
                "docs": 100,
                "wal_rest_bytes": 0,
                "invalid_reasons": [],
                "r1_confirmed": False,
                "page_cache_dropped": False,
                "page_cache_mode": "fadvise",
                "files_advised": 7,
                "metrics": [{"name": "oeffnen_ms", "value": 4.2}],
            }), encoding="utf-8")
            step = basis.Step("harness", "harness_r1_measure", env={"_R1_OUT": str(out)})
            auswertung.post_r1_measure(step, "", _ctx(), 0)
            self.assertFalse(step.force_fail)
            self.assertEqual(step.metrics["page_cache_dropped"], 0)
            self.assertEqual(step.metrics["page_cache_mode"], "fadvise")
            self.assertEqual(step.metrics["files_advised"], 7)
            self.assertIn("page_cache nicht geleert", step.detail)


class BenchScaleFixesTest(unittest.TestCase):
    def test_evaluate_run_syn_propagates_validation_probs(self):
        with tempfile.TemporaryDirectory() as td:
            res_dir = Path(td) / "benchmarks" / "results"
            res_dir.mkdir(parents=True)
            f = res_dir / "syn.json"
            f.write_text(json.dumps({"szenario": {"total_queries": 10, "recall_at_10": 0.9}}), encoding="utf-8")
            status, detail, _ = bench_scale.evaluate_run(
                "syn", "harness_synthetisch", "PASS", "", Path(td), 0.0, "", None, 200, 0.9
            )
            self.assertEqual(status, "FAIL")
            self.assertIn("n=10 < 200", detail)

    def test_bench_scale_sets_is_durability_for_scale_and_syn(self):
        src = (Path(_BENCH_DIR) / "bench_scale.py").read_text(encoding="utf-8")
        self.assertIn('is_durability=(kind in ("scale", "syn"))', src)


class BenchVerifyFixesTest(unittest.TestCase):
    def _run_verify(self, extra_args):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td) / "vout"
            pkgs = {"contextra-store": {"dir": Path(td) / "store", "features": set(), "targets": []}}
            (Path(td) / "store").mkdir()
            with mock.patch.object(bench_verify, "ensure_local_toolchain", return_value=(True, "rustc 1.89.0")), \
                 mock.patch.object(bench_verify, "load_workspace_metadata", return_value=({"pkgs": pkgs, "target_dir": Path(td) / "t"}, "")), \
                 mock.patch.object(sys, "argv", ["bench_verify.py", "--root", td, "--suites", "loom", "--out-dir", str(out)] + extra_args), \
                 mock.patch("builtins.print"):
                rc = bench_verify.main()
            fails = (out / "failures.md").read_text(encoding="utf-8")
            return rc, fails

    def test_skipped_fails_without_gaps_ok_and_passes_with_gaps_ok(self):
        rc_fail, fails = self._run_verify([])
        self.assertEqual(rc_fail, 1)
        self.assertIn("SKIPPED", fails)

        rc_ok, _ = self._run_verify(["--gaps-ok"])
        self.assertEqual(rc_ok, 0)


if __name__ == "__main__":
    unittest.main()
