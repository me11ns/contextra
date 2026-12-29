"""Profile, Budgets, Crate-Listen und Statusmengen des Gesamtlaufs."""
from __future__ import annotations


from bench_lib import hygiene


REPO_URL = "https://github.com/tfufuz1/contextra"
GROUPS = ["setup", "build", "check", "stress", "bench", "harness", "deep"]
# crit = Criterion-Argumente; stress_runs = Testlaeufe je Crate (zyklisch par/t1/t2n); ladder = (Dokumente, Schritt, Dim)
_LAPTOP_PROFILE = dict(
    crit=["--warm-up-time", "0.5", "--measurement-time", "1.5", "--sample-size", "25"],
    repeat=3,
    ladder=[(2_000, 1_000, 128), (10_000, 2_000, 128), (30_000, 10_000, 128)],
    stress_runs=3,
    core_stress_runs=6,
    stress_fast_build=True,
    stress_max_threads=4,
    ignored=False,
    fuzz=45,
    fuzz_rss_limit_mb=2048,
    bench_to=900,
    loom_preempt=2,
    loom_to=15,
    miri_to=20,
    san_to=20,
    seeds=4,
    adaptive=True,
    fine_grained=True,
    bench_granularity="benchmark",
    stress_granularity="run",
    deep_granularity="target",
    prune_deep_targets=True,
    swap_thrash_limit=3000,
    thermal_pause_c=hygiene.THERMAL_PAUSE_C,
    thermal_resume_c=77.0,
    thermal_abort_c=hygiene.THERMAL_INVALID_C,
)
PROFILES = {
    "smoke": dict(crit=["--warm-up-time", "0.3", "--measurement-time", "0.5", "--sample-size", "10"], repeat=1,
                  ladder=[(2_000, 1_000, 128), (30_000, 15_000, 128)], stress_runs=1, core_stress_runs=1, stress_fast_build=True,
                  stress_max_threads=4, ignored=False, fuzz=20, fuzz_rss_limit_mb=2048, bench_to=900,
                  loom_preempt=2, loom_to=20, miri_to=20, san_to=20, seeds=2,
                  adaptive=False, fine_grained=True, bench_granularity="benchmark", stress_granularity="run",
                  deep_granularity="target", prune_deep_targets=True, swap_thrash_limit=3000,
                  thermal_pause_c=hygiene.THERMAL_PAUSE_C, thermal_resume_c=77.0, thermal_abort_c=hygiene.THERMAL_INVALID_C),
    "laptop": dict(_LAPTOP_PROFILE),
    "eco": dict(_LAPTOP_PROFILE),
    "standard": dict(crit=["--warm-up-time", "1", "--measurement-time", "3", "--sample-size", "50"], repeat=5,
                     ladder=[(10_000, 2_000, 128), (30_000, 10_000, 768), (100_000, 10_000, 128)], stress_runs=3,
                     core_stress_runs=6, stress_fast_build=False, stress_max_threads=None, ignored=True, fuzz=300,
                     fuzz_rss_limit_mb=0, bench_to=3600, loom_preempt=3, loom_to=90, miri_to=90, san_to=90, seeds=16,
                     adaptive=True, fine_grained=False, bench_granularity="auto", stress_granularity="run",
                     deep_granularity="target", prune_deep_targets=False, swap_thrash_limit=0,
                     thermal_pause_c=hygiene.THERMAL_PAUSE_C, thermal_resume_c=77.0, thermal_abort_c=hygiene.THERMAL_INVALID_C),
    "max": dict(crit=["--warm-up-time", "3", "--measurement-time", "10", "--sample-size", "100"], repeat=5,
                ladder=[(10_000, 2_000, 128), (20_000, 5_000, 768), (100_000, 10_000, 128),
                        (1_000_000, 100_000, 128)], stress_runs=6, core_stress_runs=6, stress_fast_build=False,
                stress_max_threads=None, ignored=True, fuzz=600, fuzz_rss_limit_mb=0, bench_to=7200,
                loom_preempt=4, loom_to=180, miri_to=180, san_to=180, seeds=32, adaptive=False,
                fine_grained=False, bench_granularity="target", stress_granularity="run",
                deep_granularity="target", prune_deep_targets=False, swap_thrash_limit=0,
                thermal_pause_c=hygiene.THERMAL_PAUSE_C, thermal_resume_c=77.0, thermal_abort_c=hygiene.THERMAL_INVALID_C),
}
STRESS_FEATURES = ("fault-injection", "test-hooks", "inspect")  # zusaetzlich zu required-features der Test-Ziele
MIN_FREE_GB = 8.0
TEST_TIMEOUT = 3600
# Testbuild eines Crates, keine Testgrenze: Thin-LTO mit codegen-units=1 linkt jedes Testziel einzeln
# (engine: 28 Ziele, auf 8 CPUs ueber 3600 s; ingest mit 17 Zielen 29 min).
BUILD_TIMEOUT = 4 * TEST_TIMEOUT
# Ignorierte Tests, die im Stresslauf einzeln laufen (abgekuehlt, mit libtest statt nextest): Name -> darf die
# Harness ihn zum Abkuehlen anhalten? `settle_30k` hat eine Wanduhr-Grenze, in der die Pause mitzaehlte;
# `f08_matrix` ist ein Messprogramm ohne Grenze, das laenger als die 180 s von nextest laeuft.
EXKLUSIVE_TESTS = {"vector": {"settle_30k_unter_10s": False, "f08_matrix": True}}
# Zeitbudgets je Bench-Ziel (Plan C3). timeout_min gilt je Lauf; args ersetzen Criterion-Flags (nicht im Profil smoke).
BUDGET_DEFAULT_MIN = 20
BUDGETS = {
    "competitive_kv": dict(timeout_min=90, args=["--warm-up-time", "1", "--measurement-time", "2", "--sample-size", "10"]),
    "lsm_concurrency_bench": dict(timeout_min=25),
    "harness_scale": dict(timeout_min=120, mem_limit_gib=6),
}
# Crate-Kurznamen laut Workspace (Stand: default-members plus Nicht-default-Crates). contextra-checkpoint ist seit B-27
# nicht mehr default-member und wird nur noch mit --only checkpoint getestet; mvcc/db/graph existieren nicht mehr.
STRESS_PRIORITY = ["store", "engine", "vector", "simd", "sys", "text", "types", "ports", "crypto", "ingest",
                   "mcp", "cli", "testkit", "infer-http", "contextra"]  # Kern-Crates zuerst
CORE_STRESS = {"store", "engine", "vector", "simd", "sys", "text", "types", "ports", "crypto", "ingest", "mcp"}
LOOM_CRITICAL = ("store", "engine", "testkit")  # ohne Loom-Targets = gemeldete Luecke
TSAN_CRATES = ("store", "engine", "vector")
ASAN_EXTRA_CRATES = ("store", "vector")
MIRI_EXTRA_CRATES = ("store",)
UNSAFE_ISLANDS = {"contextra-simd", "contextra-sys"}
# Crates, deren Messungen auf Platte schreiben. Ohne wirksames fsync sind ihre Zahlen wertlos.
DURABILITY_CRATES = {"store", "sys", "engine", "bench", "storebench"}
MEASURING_HARNESS = ("harness_scale__", "harness_r1_measure", "harness_storebench", "harness_synthetisch",
                     "harness_bm25_de_mini", "harness_ann_synthetisch")
NO_DISK_HARNESS = ("harness_synthetisch", "harness_bm25_de_mini", "harness_ann_synthetisch")
CRASH_MIN_ACKED = 3500     # Mindestzahl bestaetigter Schreibvorgaenge fuer einen Absturznachweis (SPEC A-1)
THERMAL_RETRIES = 2        # Wiederholungen eines Schritts nach einem Thermik-Abbruch
THERMAL_COOL_MAX_SEC = 1800.0
LOAD_PER_CPU_MAX = 0.25
MIRI_MAX_SKIPS = 40
RED = {"FAIL", "TIMEOUT", "PARTIAL", "UNGUELTIG", "ABGEBROCHEN"}
GAP = {"SKIPPED", "PENDING"}
STATUS_ORDER = {"FAIL": 0, "TIMEOUT": 1, "ABGEBROCHEN": 2, "UNGUELTIG": 3, "PARTIAL": 4, "SKIPPED": 5, "PENDING": 6,
                "INFO": 7, "PASS": 8}
# Crates, deren Tests nur mit allen Features sinnvoll sind (B-1152). Leer: kein Workspace-Crate hat diesen Fall mehr
# (contextra-adapt existiert nicht). Test tools/tests/test_bench_crate_listen.py prueft jede Liste gegen den Workspace.
ALL_FEATURES_CRATES: tuple = ()
