#!/usr/bin/env python3
"""
bench_all.py - autonomes Setup, Benchmarking, Belastungs- und Tiefenpruefung fuer Contextra (v2).

Ein Aufruf richtet alles ein (Rust-Toolchain laut rust-toolchain.toml, C-Compiler, Abhaengigkeiten),
klont das Repo falls noetig, baut, misst, belastet, prueft (Miri, Loom, Sanitizer, Fuzz) und speichert alle
Ergebnisse maschinenlesbar. v2 behebt die Evidenzluecken und Messfehler aus
BENCHMARK_EVIDENCE_ANALYSE_2026-11-28.md / IMPLEMENTIERUNGSPLAN_VERIFIKATION_UND_FIXES_2026-11-28.md.

  python3 bench_all.py                       # alles (inkl. deep), Profil standard (viele Stunden)
  python3 bench_all.py --profil smoke        # Funktionstest der Pipeline (Minuten bis ~1 h; ohne deep)
  python3 bench_all.py --profil max          # maximale Tiefe
  python3 bench_all.py --list                # Plan zeigen, nichts ausfuehren
  python3 bench_all.py --gruppen setup,stress --only store,engine
  python3 bench_all.py --data-dir /mnt/nvme/bench --tune        # echtes Blockgeraet, Governor/Swap
  python3 bench_all.py --resume evidence/bench-...
  python3 bench_all.py --vergleich evidence/bench-A evidence/bench-B     # Exit 1 bei Regression

Gruppen (Reihenfolge = Ausfuehrung):
  setup    Rust via rustup, Pin-Toolchain, C-Compiler, cargo fetch, Messumgebungs-Gate (Swap, Last, Governor,
           Dateisystem + fsync-Probe, memlock, dirty/Lock-Hash)
  build    jedes Bench-Ziel einzeln bauen (Zeit, CPU, Spitzen-RSS); Fehler bleiben isoliert
  check    fmt, clippy, cargo-deny, cargo-audit, unsafe-Inventar, Panic-Flaeche, strace-Nachweis des fsync-Syscalls
  stress   Tests im Release-Modus je Crate (zuerst die Kern-Crates store/engine/vector/simd/graph/sys),
           par/threads=1/2xCPU + --include-ignored; required-features werden aktiviert; Flake-/Hang-/Crash-Erkennung
  bench    jedes Criterion-Ziel mit Zeitbudget, Teilergebnissen, adaptiver Wiederholung (CV>30 % -> 5 Laeufe);
           Median, Min, MAD, CV; Plausibilitaetspruefung (No-Op-Sync, Setup-dominiert, nur-Zeit-statt-Recall)
  harness  contextra-bench (synthetisch, --ann) mit Validierung (Fixture? n? Reranking ausgefuehrt?) und
           scale-Leiter (10k/20k x768/100k ...) unter Speicherlimit mit Peak-RSS
  deep     (Standard an, ausser smoke / --no-deep) Loom (nur echte Targets, Attrappen-Erkennung), Miri (alle
           Crates mit unsafe, Stacked + Tree Borrows, automatische Ausnahmenliste), ASan, TSan, cargo-fuzz

Ergebnisse: evidence/bench-<UTC>-<commit>/
  summary.md  failures.md  env.txt  results.json/.csv  bench_runs.csv  bench_results.csv  scale_curve.csv
  metrics.csv  flake_report.csv  tests.csv  worktree.patch  manifest.patch  logs/  logs.tar.gz  criterion/  harness/

Messvalidiaet: Ergebnisse tragen den Status UNGUELTIG, wenn die Messumgebung (Swap, Last, Governor) oder das
Messmedium (fsync wirkungslos, tmpfs) die Aussage nicht traegt. Fehlende Evidenz ist ein Fehler, kein stilles
PENDING: nicht ausgefuehrte Schritte werden ABGEBROCHEN mit Grund, Luecken (SKIPPED) setzen Exit-Code 1.

Grenzen (ehrlich): Der Runner veraendert keinen Rust-Quellcode. Bench-Implementierungen und ein statisches
Criterion-Harness-Gate liegen im Workspace; der Runner prueft, baut und misst diese Ziele. Nicht Teil des
Benchmark-Runners sind Loom-Modelle gegen Produktionscode und ein Crash-Konsistenz-Harness. Nur Python-
Standardbibliothek (3.9+), Linux (macOS eingeschraenkt).
"""
from __future__ import annotations

import argparse
import atexit
import csv
import datetime as dt
import difflib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import time
import traceback
from collections import defaultdict
from pathlib import Path

try:
    import tomllib
except ImportError:  # Python 3.11+
    tomllib = None

sys.path.insert(0, str(Path(__file__).resolve().parent))
from bench_lib import (  # noqa: E402
    TelemetryWindow,
    classify_bench,
    e2e_bin_path,
    fsync_is_effective,
    fsync_probe,
    grade_quality,
    hygiene,
    parse_bench_entries,
    read_meminfo,
    read_memory_pressure,
    repo_root,
    sanitize_paths,
    thermal_cooldown,
    unsafe_count,
    wrap_command,
    write_atomic,
    write_csv_atomic,
)
from bench_lib.hardware import FSYNC_MIN_US  # noqa: E402
from bench_lib.lauf.auswertung import (  # noqa: E402
    apply_post,
    noisy_fraction,
    post_ann,
    post_bench,
    post_build_size,
    post_de_mini,
    post_fuzz,
    post_min_tests,
    post_r1_measure,
    post_recall,
    post_scale,
    post_storebench,
    post_synthetic,
)
from bench_lib.lauf.basis import (  # noqa: E402
    Ctx,
    RUN_ABORTS,
    Step,
    _LowMemoryAbort,
    _SwapThrashAbort,
    _ThermalAbort,
    _check_mem_avail_before_step,
    add_cargo_to_path,
    cell,
    diagnose,
    dynamic_cargo_env,
    finalize_pending_steps,
    first_errors,
    free_gb,
    get_data,
    read,
    read_from,
    run_proc,
    selected_crates,
    sh,
    short,
    swap_used_mb,
    table,
    wait_quiet,
    write_csv,
)
from bench_lib.lauf.benchziele import (  # noqa: E402
    FSYNC_BENCH,
    _nur_mit_only,
    make_custom_bench,
    make_fine_bench,
    make_fsync_check,
    ohne_metrik,
)
from bench_lib.lauf.deep import make_loom, make_miri, make_san  # noqa: E402
from bench_lib.lauf.konstanten import (  # noqa: E402
    ASAN_EXTRA_CRATES,
    BUDGETS,
    BUDGET_DEFAULT_MIN,
    CORE_STRESS,
    DURABILITY_CRATES,
    GAP,
    GROUPS,
    LOOM_CRITICAL,
    MEASURING_HARNESS,
    MIN_FREE_GB,
    MIRI_EXTRA_CRATES,
    NO_DISK_HARNESS,
    PROFILES,
    RED,
    REPO_URL,
    STATUS_ORDER,
    STRESS_PRIORITY,
    THERMAL_COOL_MAX_SEC,
    THERMAL_RETRIES,
    TSAN_CRATES,
)
from bench_lib.lauf.pruefungen import (  # noqa: E402
    step_clippy_per_crate,
    step_panic_surface,
    step_unsafe_inventory,
    step_zero_panic_per_crate,
)
from bench_lib.lauf.setup import (  # noqa: E402
    make_manifest_defect,
    step_check_tooling,
    step_fetch,
    step_fuzz_tooling,
    step_harness_probe,
    step_metadata,
    step_nightly_tooling,
    step_rust,
    step_system_deps,
)
from bench_lib.lauf.stress import make_stress, make_stress_build, make_stress_doc, make_stress_run  # noqa: E402
from bench_lib.lauf.umgebung import (  # noqa: E402
    check_clean_worktree,
    check_source_drift,
    collect_meta,
    maybe_reexec_in_memory_scope,
    resume_conflict,
    save_worktree,
    source_fingerprint,
    step_messumgebung,
    untune,
)
from bench_lib.proc import SignalAbort as _SignalAbort, install_signal_handlers  # noqa: E402
from bench_lib.stats import NOISY_CV, aggregate_criterion_rows, comparability_conflict, fmt_ns, only_one_side  # noqa: E402


# ---------------------------------------------------------------------------------------------
# Hilfen
# ---------------------------------------------------------------------------------------------


def find_root(args) -> Path:
    """Messwurzel: `--root`, sonst das Repo, zu dem dieses Skript gehoert (B-1083).

    Nie der cwd und nie ein Klon von GitHub: der Klon misst einen anderen Stand als der
    lokale Code. Ein Klon kommt nur mit ausdruecklichem `--klonen`.
    """
    root = repo_root(args.root)
    if "[workspace]" in read(root / "Cargo.toml"):
        return root
    target = root / "contextra"
    if "[workspace]" not in read(target / "Cargo.toml"):
        if not getattr(args, "klonen", False):
            raise SystemExit(
                f"Kein Contextra-Workspace unter {root}. Mit --root auf das Repo zeigen "
                "oder --klonen, um den Stand von GitHub zu klonen (dann misst der Klon)."
            )
        if not shutil.which("git"):
            raise SystemExit("git fehlt und kein Repo gefunden. Bitte git installieren oder im Repo-Root starten.")
        print(f"Klone {args.repo_url} -> {target}")
        if subprocess.run(["git", "clone", args.repo_url, str(target)]).returncode != 0:
            raise SystemExit("git clone fehlgeschlagen (Netz/Proxy?)")
    return target


# ---------------------------------------------------------------------------------------------
# Cargo.toml: [[bench]] harness = false (Plan C1)
# ---------------------------------------------------------------------------------------------

def patch_manifest_text(text: str, names: list) -> str:
    ents = parse_bench_entries(text)
    for name in names:
        if name in ents:
            text = re.sub(rf'(^\[\[bench\]\]\s*\n(?:(?!^\[).*\n)*?\s*name\s*=\s*"{re.escape(name)}"[^\n]*\n)',
                          r"\1harness = false\n", text, count=1, flags=re.M)
        else:
            text = text.rstrip("\n") + f'\n\n[[bench]]\nname = "{name}"\nharness = false\n'
    return text


def apply_manifest_patches(ctx: Ctx, needed: dict) -> None:
    for crate, names in needed.items():
        mp = ctx.pkgs[crate]["dir"] / "Cargo.toml"
        orig = read(mp)
        if mp not in ctx.manifest_orig:
            ctx.manifest_orig[mp] = orig
        new = patch_manifest_text(orig, names)
        if new != orig:
            mp.write_text(new)


def restore_manifests(ctx: Ctx) -> None:
    for mp, orig in ctx.manifest_orig.items():
        try:
            mp.write_text(orig)
        except OSError:
            pass
    ctx.manifest_orig = {}


def manifest_patch_text(ctx: Ctx, orig: dict) -> str:
    out = []
    for mp, o in orig.items():
        out += list(difflib.unified_diff(o.splitlines(True), read(mp).splitlines(True),
                                         f"a/{mp.relative_to(ctx.root)}", f"b/{mp.relative_to(ctx.root)}"))
    return "".join(out)


def load_budgets(ctx: Ctx) -> dict:
    """BUDGETS + optional benchmarks/budget.toml (Python 3.11+) oder --budget-file (JSON)."""
    b = {k: dict(v) for k, v in BUDGETS.items()}
    b["_default"] = dict(timeout_min=BUDGET_DEFAULT_MIN)
    extra = {}
    explicit = bool(ctx.args.budget_file)
    bf = Path(ctx.args.budget_file) if explicit else ctx.root / "benchmarks" / "budget.toml"
    if explicit and not bf.is_file():
        raise ValueError(f"Budgetdatei fehlt: {bf}")
    if bf.exists():
        if bf.suffix == ".toml" and not tomllib:
            if explicit:
                raise ValueError(f"{bf} braucht Python 3.11+ (tomllib); JSON-Budgetdatei angeben")
            print(f"WARNUNG: {bf} nicht gelesen (Python < 3.11); es gelten die eingebauten Zeitgrenzen.",
                  file=sys.stderr)
        else:
            try:
                extra = tomllib.loads(read(bf)) if bf.suffix == ".toml" else json.loads(read(bf))
            except ValueError as exc:
                raise ValueError(f"Budgetdatei {bf} unlesbar: {exc}") from exc
    for k, v in extra.items():
        if isinstance(v, dict):
            key = "_default" if k == "default" else k
            b.setdefault(key, {}).update(v)
    return b


# ---------------------------------------------------------------------------------------------
# Plan
# ---------------------------------------------------------------------------------------------

def build_plan(ctx: Ctx, groups: set) -> list:
    S: list = []
    S.append(Step("setup", "system_deps", py=step_system_deps, cargo=False))
    S.append(Step("setup", "rust_toolchain", py=step_rust, cargo=False, timeout=3600))
    S.append(Step("setup", "workspace_metadata", py=step_metadata, dep="rust_toolchain"))
    S.append(Step("setup", "cargo_fetch", py=step_fetch, dep="workspace_metadata"))
    S.append(Step("setup", "messumgebung", py=step_messumgebung, cargo=False))
    return S  # der restliche Plan entsteht nach dem Setup (expand_plan), weil er cargo metadata braucht


def bench_flags(ctx: Ctx, bud: dict) -> list:
    flags = list(ctx.prof["crit"])
    if bud.get("args") and not ctx.smoke and getattr(ctx, "profile_name", ctx.args.profil) not in ("laptop", "eco", "smoke"):
        flags = list(bud["args"])
    flags.append("--noplot")
    a = ctx.args
    if a.baseline:
        flags += ["--baseline", a.baseline]
    if a.save_baseline:
        flags += ["--save-baseline", a.save_baseline]
    if getattr(a, "filter", None):
        flags.append(a.filter)
    return flags


def expand_plan(ctx: Ctx, groups: set, apply: bool = True) -> list:
    """Wird nach den Setup-Schritten aufgerufen, wenn cargo metadata vorliegt. apply=False (--list): nichts aendern."""
    a, prof, O = ctx.args, ctx.prof, ctx.outdir
    crates = selected_crates(ctx)
    S: list = []
    budgets = load_budgets(ctx)
    repeat = a.repeat if a.repeat is not None else prof["repeat"]
    rel = ctx.target_dir / "release"
    patch_needed: dict = defaultdict(list)

    # ---- Bench-Ziele: einzeln bauen, dann messen (Zeitbudget je Ziel, Kind-Erkennung, Manifest-Defekt) ----
    bench_filter = {x.strip() for x in a.bench.split(",") if x.strip()} if getattr(a, "bench", None) else None
    for c in crates:
        for t in ctx.pkgs[c]["targets"]:
            if "bench" not in t["kind"]:
                continue
            if bench_filter and t["name"] not in bench_filter:
                continue
            feat = ["--features", ",".join(t["req"])] if t["req"] else []
            base = ["cargo", "bench", "-p", c, "--bench", t["name"], "--locked"] + feat
            bname = f"build__{short(c)}__{t['name']}"
            nm = f"bench__{short(c)}__{t['name']}"
            kind, needs_patch = classify_bench(ctx.pkgs[c]["dir"], t)
            S.append(Step("build", bname, base + ["--no-run"], timeout=7200, dep="cargo_fetch", crate=short(c),
                          note="requires " + ",".join(t["req"]) if t["req"] else ""))
            if needs_patch and a.no_fix_manifests:
                S.append(Step("bench", nm, py=make_manifest_defect(c, t["name"]), dep=bname, cargo=False, crate=short(c)))
                continue
            if needs_patch:
                patch_needed[c].append(t["name"])
            bud = budgets.get(t["name"], budgets["_default"])
            to = int(bud.get("timeout_min", budgets["_default"]["timeout_min"]) * 60)
            if ctx.smoke:
                to = min(to, prof["bench_to"])
            crit = kind == "criterion"
            flags = bench_flags(ctx, bud) if crit else []
            cmd = base + (["--"] + flags if crit else [])
            mem = bud["mem_limit_gib"] * 1024 if bud.get("mem_limit_gib") else None
            adaptive = crit and prof["adaptive"] and not a.no_adaptive_repeat and 2 <= repeat < 5
            if crit and ctx.fine_grained:
                S.append(Step("bench", nm, cmd, py=make_fine_bench(c, t["name"], base, flags, to, repeat, adaptive, mem, req_features=t["req"]),
                              timeout=to, dep=bname, post=post_bench, repeat=repeat, crit_base=O / "criterion" / nm,
                              crate=short(c), mem_mb=mem, adaptive=adaptive, criterion=True,
                              note=f"Criterion feingranular, Budget {to // 60} min/Gruppe" + (", Patch harness=false" if needs_patch else "")))
            elif not crit:
                S.append(Step("bench", nm, cmd, py=make_custom_bench(c, t["name"], base, t["req"], to, mem),
                              timeout=to, dep=bname, post=post_recall, repeat=1, crate=short(c), mem_mb=mem,
                              criterion=False,
                              note={"custom": "eigenes main: Binary direkt mit Guards + Metrik-Extraktion",
                                    "libtest": "libtest-Harness: Binary direkt mit Guards"}[kind]))
            else:
                S.append(Step("bench", nm, cmd, timeout=to, dep=bname, post=post_bench,
                              repeat=repeat, crit_base=O / "criterion" / nm, crate=short(c), mem_mb=mem,
                              adaptive=adaptive, criterion=True,
                              note=f"Criterion, Budget {to // 60} min/Lauf" + (", Patch harness=false" if needs_patch else "")))
    if patch_needed and apply:
        apply_manifest_patches(ctx, patch_needed)

    # ---- check: Inventare, Werkzeuge, fsync-Syscall ----
    scope = [x for c in crates for x in ("-p", c)] if a.only else ["--workspace"]
    S.append(Step("check", "unsafe_inventar", py=step_unsafe_inventory, cargo=False))
    S.append(Step("check", "panic_flaeche", py=step_panic_surface, cargo=False))
    S.append(Step("check", "fmt", ["cargo", "fmt", "--all", "--", "--check"], timeout=900, dep="cargo_fetch"))
    S.append(Step("check", "clippy", py=step_clippy_per_crate, timeout=5400, dep="cargo_fetch"))
    S.append(Step("check", "check_tooling", py=step_check_tooling, dep="cargo_fetch", cargo=False, timeout=7200))
    S.append(Step("check", "deny", ["cargo", "deny", "check"], timeout=1800, dep="check_tooling"))
    S.append(Step("check", "audit", ["cargo", "audit"], timeout=1800, dep="check_tooling"))
    # Pflicht-Gates (ci.yml), die vorher fehlten: Zero-Panic (SPEC R-1, -F verbietet #[allow]), Arch-Gate, Abnahme.
    S.append(Step("check", "zero_panic_clippy", py=step_zero_panic_per_crate,
                  timeout=5400, dep="cargo_fetch",
                  note="Zero-Panic-Gate Produktionscode je Crate (SPEC R-1, D-85)"))
    S.append(Step("check", "arch_gate", ["cargo", "test", "-p", "contextra-arch-tests", "--locked"],
                  post=post_min_tests, timeout=3600, dep="cargo_fetch", note="Ring-, Unsafe- und Kanten-Gate (tests/arch)"))
    # Repo-Gates (Python/Shell), jeweils Selbsttest zuerst; Reihenfolge wie in ci.yml.
    repo_gates = [
        ("erasure_gates", "python3 tools/checks/erasure_gates.py --self-test && python3 tools/checks/erasure_gates.py"),
        ("no_global_faults", "python3 tools/checks/check_no_global_faults.py --self-test && python3 tools/checks/check_no_global_faults.py"),
        ("bench_inventory", "python3 tools/checks/bench_inventory_gate.py --self-test"),
        ("toml_syntax", "python3 tools/checks/check_toml_syntax.py"),
        ("docs_consistency", "python3 tools/checks/docs_consistency.py --self-test && python3 tools/checks/docs_consistency.py"),
        ("workspace_map", "python3 tools/extract/generate_workspace_map.py --check"),
        ("git_hygiene", "tools/checks/check_git_hygiene.sh --self-test && tools/checks/check_git_hygiene.sh"),
        ("release_ohne_fault", "tools/checks/check_release_without_fault_code.sh"),
    ]
    for gname, gcmd in repo_gates:
        S.append(Step("check", f"gate_{gname}", ["bash", "-c", gcmd], cargo=False, timeout=1800,
                      note="Repo-Gate aus ci.yml"))
    if "contextra-store" in crates:
        S.append(Step("check", "store_fault_injection",
                      ["cargo", "test", "-p", "contextra-store", "--features", "fault-injection", "--test", "fault",
                       "--locked"], timeout=3600, dep="cargo_fetch", crate="store", post=post_min_tests,
                      note="Fault-Injection-Test des Stores"))
    if "contextra-store" in crates:
        S.append(Step("check", "fsync_syscall_check", py=make_fsync_check("contextra-store", FSYNC_BENCH),
                      dep=f"build__store__{FSYNC_BENCH}", cargo=False, crate="store", timeout=3600 + 900))

    # ---- harness: CLI-Probe, synthetisch, ANN, scale-Leiter unter Speicherlimit ----
    if "contextra-bench" in crates or not a.only:
        hroot = O / "harness"
        S.append(Step("harness", "harness_build", ["cargo", "build", "--release", "-p", "contextra-bench", "--bins",
                                                   "--features", "external-benchmarks", "--locked"],
                      timeout=7200, dep="cargo_fetch", post=post_build_size, crate="bench"))
        S.append(Step("harness", "harness_cli_probe", py=step_harness_probe, dep="harness_build", cargo=False))
        S.append(Step("harness", "harness_synthetisch", [str(rel / "contextra-bench")], cwd=hroot / "work_syn",
                      timeout=3600, dep="harness_cli_probe", cargo=False, post=post_synthetic, crate="bench",
                      note="Szenario A/B; validiert Fixture/n/Reranking (schreibt benchmarks/results im Arbeitsverzeichnis)"))
        S.append(Step("harness", "harness_bm25_de_mini",
                      [str(rel / "contextra-bench"), "--de-mini", str(ctx.root / "benchmarks" / "data" / "de_mini")],
                      cwd=hroot / "work_de_mini", timeout=1800, dep="harness_cli_probe", cargo=False, post=post_de_mini,
                      crate="bench", note="BM25 auf de_mini; kein Hybrid-Vergleich"))
        S.append(Step("harness", "harness_ann_synthetisch", [str(rel / "contextra-bench"), "--ann"],
                      cwd=hroot / "work_ann", timeout=1800, dep="harness_cli_probe", cargo=False, post=post_ann,
                      crate="bench", note="Zufallsvektoren (Diagnose): Recall@10 und QPS je ef_search"))
        hb = budgets.get("harness_scale", {})
        for docs, stp, dim in prof["ladder"]:
            nm = f"harness_scale__{docs}" + ("" if dim == 128 else f"x{dim}")
            sj = hroot / f"{nm.removeprefix('harness_')}.json"
            mem = hb["mem_limit_gib"] * 1024 if hb.get("mem_limit_gib") else None
            if mem and ctx.mem_limit_mb:
                mem = min(mem, ctx.mem_limit_mb)
            S.append(Step("harness", nm, [str(rel / "scale-100k"), "--docs", str(docs), "--step", str(stp), "--dim", str(dim),
                                          "--seed", "42", "--out", str(sj)], cwd=hroot / f"work_{nm.removeprefix('harness_')}",
                          timeout=max(int(hb.get("timeout_min", 120)) * 60, docs // 100_000 * 7200),
                          env={"_SCALE_OUT": str(sj)}, dep="harness_cli_probe", cargo=False, post=post_scale, crate="bench",
                          mem_mb=mem, note=f"Einfuegerate, Such-Perzentile und RSS bis {docs} Dok., dim {dim}, Speicherlimit"))
        # R1-Referenzmessung (r1-measure): Kopie je Messung, Fail-fast, --stufen und --mit-wal-rest
        r1_docs = 1_000 if ctx.smoke else (10_000 if getattr(ctx, "profile_name", "") in ("laptop", "eco") else 100_000)
        r1_queries = 100 if ctx.smoke else (500 if getattr(ctx, "profile_name", "") in ("laptop", "eco") else 1000)
        r1_stufen = [] if ctx.smoke else ["--stufen"]
        r1_clean_json = hroot / "r1_measure.json"
        S.append(Step("harness", "harness_r1_measure",
                      [str(rel / "r1-measure"), "--phase", "all", "--docs", str(r1_docs), "--queries", str(r1_queries),
                       "--data-dir", str(hroot / "work_r1_clean"), "--out", str(r1_clean_json)] + r1_stufen,
                      cwd=ctx.root, timeout=7200, dep="harness_cli_probe", cargo=False, post=post_r1_measure,
                      env={"_R1_OUT": str(r1_clean_json)}, crate="bench",
                      note=f"r1-measure (sauberes Schliessen, docs={r1_docs})"))
        r1_wal_json = hroot / "r1_measure_wal_rest.json"
        S.append(Step("harness", "harness_r1_measure_wal_rest",
                      [str(rel / "r1-measure"), "--phase", "all", "--docs", str(r1_docs), "--queries", str(r1_queries),
                       "--mit-wal-rest", "--data-dir", str(hroot / "work_r1_wal"), "--out", str(r1_wal_json)] + r1_stufen,
                      cwd=ctx.root, timeout=7200, dep="harness_cli_probe", cargo=False, post=post_r1_measure,
                      env={"_R1_OUT": str(r1_wal_json), "_R1_EXPECT_WAL_REST": "1"}, crate="bench",
                      note=f"r1-measure (--mit-wal-rest, docs={r1_docs})"))
    else:
        _nur_mit_only(S, "harness", ["harness_build", "harness_cli_probe", "harness_synthetisch",
                                     "harness_bm25_de_mini", "harness_ann_synthetisch"]
                      + [f"harness_scale__{docs}" + ("" if dim == 128 else f"x{dim}") for docs, _stp, dim in prof["ladder"]]
                      + ["harness_r1_measure", "harness_r1_measure_wal_rest"],
                      "--only ohne contextra-bench: Harness-Schritt nicht gemessen", crate="bench")
    if "storebench" in crates or not a.only:
        hroot = O / "harness"
        prof_name = getattr(ctx, "profile_name", "")
        sb_count = 1_000 if ctx.smoke else (10_000 if prof_name in ("laptop", "eco") else 50_000)
        sb_rep = 1 if ctx.smoke else 5  # storebench wertet erst ab 5 Wiederholungen aus
        sb_write = 200 if ctx.smoke else (500 if prof_name in ("laptop", "eco") else 2000)
        sb_short = ctx.smoke or prof_name in ("laptop", "eco")
        sb_crash = 10 if ctx.smoke else (50 if prof_name in ("laptop", "eco") else 1000)
        sb_crash_acks = 10 if ctx.smoke else (200 if prof_name in ("laptop", "eco") else 100)
        sb_stages = [] if ctx.smoke else ["--stages"]
        sb_extra = ["--allow-short"] if sb_short else []
        sb_json = hroot / "storebench.json"
        sb_md = hroot / "storebench_ENTSCHEIDUNG.md"
        S.append(Step("harness", "storebench_build", ["cargo", "build", "--release", "--locked", "-p", "storebench"],
                      timeout=7200, dep="cargo_fetch", crate="storebench"))
        S.append(Step("harness", "harness_storebench",
                      [str(rel / "storebench"), "all", "--count", str(sb_count), "--repeats", str(sb_rep),
                       "--settle-secs", "0", "--write-docs", str(sb_write), "--crash-cycles", str(sb_crash),
                       "--crash-acks", str(sb_crash_acks),
                       "--out", str(sb_json), "--entscheidung", str(sb_md)] + sb_stages + sb_extra,
                      cwd=ctx.root, timeout=7200, dep="storebench_build", cargo=False, post=post_storebench,
                      env={"_STOREBENCH_OUT": str(sb_json)}, crate="storebench",
                      note=f"storebench (SQLite-Vergleich, search_under_load, count={sb_count})"))
    else:
        _nur_mit_only(S, "harness", ["storebench_build", "harness_storebench"],
                      "--only ohne storebench: Storebench-Schritt nicht gemessen", crate="storebench")

    # ---- stress: Kern-Crates zuerst (feingranular oder monolithisch) ----
    def prio(c: str) -> tuple:
        s = short(c)
        return (STRESS_PRIORITY.index(s) if s in STRESS_PRIORITY else len(STRESS_PRIORITY), s)
    runner_pref = getattr(a, "stress_runner", "auto")
    has_nextest = shutil.which("cargo-nextest", path=ctx.env.get("PATH")) is not None
    use_nextest = (runner_pref == "nextest") or (runner_pref == "auto" and has_nextest)
    for c in sorted(crates, key=prio):
        if any(("test" in t["kind"] or "lib" in t["kind"] or "bin" in t["kind"]) for t in ctx.pkgs[c]["targets"]):
            if ctx.fine_grained:
                sc = short(c)
                b_step = f"stress_build__{sc}"
                S.append(Step("stress", b_step, py=make_stress_build(c), dep="cargo_fetch", timeout=10**6,
                              crate=sc, note="Test-Build (--no-run, feingranular)"))
                runs = prof["stress_runs"]
                if sc in CORE_STRESS and not ctx.smoke:
                    runs = max(runs, a.core_stress_runs or prof["core_stress_runs"])
                if a.stress_runs:
                    runs = a.stress_runs
                modes = [("par", []), ("t1", ["--test-threads=1"]), ("t2n", [f"--test-threads={2 * ctx.ncpu}"])]
                variants = [(f"{modes[i % 3][0]}#{i + 1}", modes[i % 3][1]) for i in range(runs)]
                if prof["ignored"] or a.include_ignored:
                    variants.append(("ign", ["--include-ignored", "--test-threads=1"]))
                for label, margs in variants:
                    safe_lbl = label.replace("#", "_")
                    S.append(Step("stress", f"stress__{sc}__{safe_lbl}", py=make_stress_run(c, label, margs),
                                  dep=b_step, timeout=10**6, crate=sc,
                                  note=f"Stress-Einzellauf {label}, Release"))
                if use_nextest and any("lib" in t["kind"] or "rlib" in t["kind"] for t in ctx.pkgs[c]["targets"]):
                    S.append(Step("stress", f"stress_doc__{sc}", py=make_stress_doc(c), dep=b_step,
                                  timeout=10**6, crate=sc, note="Doctests Release"))
            else:
                S.append(Step("stress", f"stress__{short(c)}", py=make_stress(c), dep="cargo_fetch", timeout=10**6,
                              crate=short(c), note="par/threads=1/2xCPU + --include-ignored, Release"))

    # ---- deep: Loom, Miri, Sanitizer, Fuzz ----
    unsafe_crates = [c for c in crates if unsafe_count(ctx.pkgs[c]["dir"]) > 0]
    for c in crates:
        d = ctx.pkgs[c]["dir"]
        if short(c) in LOOM_CRITICAL or re.search(r"\bloom\b", read(d / "Cargo.toml")):
            S.append(Step("deep", f"loom__{short(c)}", py=make_loom(c), dep="cargo_fetch", timeout=10**6, crate=short(c)))
    miri_crates = [c for c in crates if c in unsafe_crates or short(c) in MIRI_EXTRA_CRATES]
    asan_crates = [c for c in crates if c in unsafe_crates or short(c) in ASAN_EXTRA_CRATES]
    if miri_crates or asan_crates or any(short(c) in TSAN_CRATES for c in crates):
        S.append(Step("deep", "nightly_tooling", py=step_nightly_tooling, dep="cargo_fetch", cargo=False, timeout=10**6))
    for c in miri_crates:
        if any("lib" in t["kind"] or "rlib" in t["kind"] for t in ctx.pkgs[c]["targets"]):
            for mode in ("sb", "tb"):
                S.append(Step("deep", f"miri__{short(c)}__{mode}", py=make_miri(c, mode), dep="nightly_tooling",
                              timeout=10**6, crate=short(c)))
        for t in ctx.pkgs[c]["targets"]:
            if "test" in t["kind"] and re.search(r"concurrent|thread|race", t["name"]):
                S.append(Step("deep", f"miri__{short(c)}__seeds__{t['name']}", py=make_miri(c, "seeds", t["name"]),
                              dep="nightly_tooling", timeout=10**6, crate=short(c)))
    for c in asan_crates:
        S.append(Step("deep", f"san__asan__{short(c)}", py=make_san(c, "asan"), dep="nightly_tooling", timeout=10**6,
                      crate=short(c)))
    for c in crates:
        if short(c) in TSAN_CRATES:
            S.append(Step("deep", f"san__tsan__{short(c)}", py=make_san(c, "tsan"), dep="nightly_tooling", timeout=10**6,
                          crate=short(c)))
    fuzz_targets = []
    for c in crates:
        ft = ctx.pkgs[c]["dir"] / "fuzz" / "fuzz_targets"
        if ft.is_dir():
            fuzz_targets += [(c, p.stem) for p in sorted(ft.glob("*.rs"))]
    if fuzz_targets:
        S.append(Step("deep", "fuzz_tooling", py=step_fuzz_tooling, dep="cargo_fetch", cargo=False, timeout=10**6))
        secs = a.fuzz_sekunden or prof["fuzz"]
        fuzz_rss = int(prof.get("fuzz_rss_limit_mb") or 0)
        fuzz_extra = [f"-rss_limit_mb={fuzz_rss}"] if fuzz_rss > 0 else []
        for c, tgt in fuzz_targets:
            S.append(Step("deep", f"fuzz__{short(c)}__{tgt}",
                          ["cargo", f"+{ctx.nightly}", "fuzz", "run", tgt, "--", f"-max_total_time={secs}"] + fuzz_extra,
                          cwd=ctx.pkgs[c]["dir"], timeout=secs + 1800, post=post_fuzz, dep="fuzz_tooling", crate=short(c)))
    # CI-Loom-Läufe exakt wie in tools/cc/gate.sh (eigene cfg-Namen; --cfg loom allein kippt tokio, E0432).
    # Loom: nur echte Produkt-Loom-Ziele (Attrappe loom_erasure entfernt, B-902)
    if "contextra-store" in crates:
        S.append(Step("deep", "loom_gate", ["bash", "-c", 'RUSTFLAGS="--cfg contextra_loom" cargo test -p contextra-store '
                      '--locked --release --test loom_gate'], cargo=False, post=post_min_tests, timeout=7200, crate="store",
                      note="Loom-Gate loom_gate (store)"))
        if not ctx.smoke:
            for p6_var in ("p6_full_single_op", "p6_full_batch", "p6_full_segment_rollover",
                           "p6_full_group_commit", "p6_full_aead"):
                S.append(Step("deep", f"power_loss__{p6_var}",
                              ["cargo", "test", "--release", "-p", "contextra-store", "--locked",
                               "--test", "core", "--", "--ignored", p6_var],
                              timeout=3600, dep="cargo_fetch", crate="store", post=post_min_tests,
                              note=f"Stromausfall-Gate D-183 ({p6_var})"))
    # Produkt-Abnahme E2E-0…E2E-3 gegen das Release-Binary ohne Testfeatures (SPEC R-11).
    if "contextra-e2e" in crates or "contextra-cli" in crates or not a.only:
        S.append(Step("deep", "e2e_release_build", ["cargo", "build", "--release", "--locked", "-p", "contextra-cli"],
                      timeout=7200, dep="cargo_fetch", crate="cli", note="Release-Binary für E2E"))
        S.append(Step("deep", "e2e_acceptance", ["cargo", "test", "-p", "contextra-e2e", "--features", "acceptance",
                                                "--locked"], timeout=3600, dep="e2e_release_build", crate="e2e",
                      env={"CONTEXTRA_BIN": str(e2e_bin_path(ctx.target_dir))}, post=post_min_tests,
                      note="E2E-0 bis E2E-3 (tests/e2e/README.md)"))
    for s in S:  # r1-measure schreibt ins Evidenzverzeichnis, storebench fest nach target/storebench-tmp
        if s.name.startswith("harness_r1_measure"):
            s.medium = O / "harness"
        elif s.name == "harness_storebench":
            s.medium = ctx.root / "target" / "storebench-tmp"
    by_step = {s.name: s for s in S}
    keep_names = {s.name for s in S if s.group in groups}
    # Benoetigte Build-Abhaengigkeiten (z. B. build__* fuer --gruppen bench oder fsync_syscall_check) behalten
    changed = True
    while changed:
        changed = False
        for nm in list(keep_names):
            st = by_step.get(nm)
            if st and st.dep and st.dep in by_step and st.dep not in keep_names:
                if by_step[st.dep].group == "build":
                    keep_names.add(st.dep)
                    changed = True
    S = [s for s in S if s.name in keep_names]
    S.sort(key=lambda s: GROUPS.index(s.group))  # stabil: Reihenfolge innerhalb der Gruppe bleibt (Abhaengigkeiten)
    return S


# ---------------------------------------------------------------------------------------------
# Ausfuehrung
# ---------------------------------------------------------------------------------------------

def is_measurement(step: Step) -> bool:
    """Misst der Schritt etwas? Builds und CLI-Proben haengen nicht an der Messumgebung."""
    return step.group == "bench" or (step.group == "harness" and step.name.startswith(MEASURING_HARNESS))


def medium_error(step: Step, ctx: Ctx) -> str:
    """Prueft das Medium, auf das der Schritt wirklich schreibt; leer = fsync wirkt (oder Schritt schreibt nicht)."""
    if not is_measurement(step) or step.crate not in DURABILITY_CRATES or step.name.startswith(NO_DISK_HARNESS):
        return ""
    medium = getattr(step, "medium", None)
    if medium is None or Path(medium) == ctx.data_dir:
        return "" if ctx.durability_valid else "fsync im Messverzeichnis wirkungslos (Zahlen sind nur Obergrenzen)"
    key = str(medium)
    if key not in ctx.media:
        try:
            ok, why = fsync_is_effective(fsync_probe(Path(medium), 50), ctx.args.fsync_min_us)
        except OSError as e:
            ok, why = False, f"fsync-Probe fehlgeschlagen: {e}"
        ctx.media[key] = "" if ok else f"fsync auf {medium} wirkungslos ({why})"
    return ctx.media[key]


def ensure_disk(ctx: Ctx) -> bool:
    if free_gb(ctx.root) >= ctx.args.min_free_gb:
        return True
    prune_subs = ("loom", "miri", "asan", "tsan")
    if getattr(ctx.args, "allow_target_prune", False):
        prune_subs = ("debug",) + prune_subs
    for sub in prune_subs:
        shutil.rmtree(ctx.target_dir / sub, ignore_errors=True)
    return free_gb(ctx.root) >= ctx.args.min_free_gb


def mem_for(step: Step, ctx: Ctx) -> float:
    if step.mem_mb is not None:
        return step.mem_mb
    if step.group in ("stress", "bench", "harness", "deep") and not step.name.startswith(("build__", "harness_build")):
        return ctx.mem_limit_mb
    return 0.0


def apply_validity(step: Step, ctx: Ctx) -> None:
    """Messung lief, traegt aber die Aussage nicht: Status UNGUELTIG (Plan C5)."""
    reasons = [step.validity] if step.validity else []
    if is_measurement(step) and not ctx.smoke:
        if ctx.env_invalid:
            reasons.append("Messumgebung: " + "; ".join(ctx.env_invalid))
        reasons.append(medium_error(step, ctx))
    step.validity = "; ".join(r for r in reasons if r)
    if not step.validity:
        return
    if step.status in ("PASS", "INFO"):
        step.status = "UNGUELTIG"
    step.detail = (step.detail + " | UNGUELTIG: " + step.validity).strip()


def apply_quality(step: Step, reasons: list) -> None:
    """INVALID-Telemetrie macht den Schritt zu FAIL (TASKS.md:111); DEGRADED bleibt sichtbar."""
    if step.quality == "INVALID" and step.status not in ("FAIL", "TIMEOUT", "SKIPPED", "ABGEBROCHEN"):
        step.status = "FAIL"
        step.detail = f"{step.detail} | INVALID: {'; '.join(reasons)}".strip(" |")


def _record_step_telemetry(ctx: Ctx, step: Step, tel: dict, *, apply_bench_quality: bool) -> None:
    step.telemetry = tel
    if apply_bench_quality:
        qual, q_reasons, q_notes = grade_quality(
            tel,
            is_durability=step.crate in DURABILITY_CRATES,
            durability_valid=not medium_error(step, ctx),
        )
        step.quality = qual
        step.quality_reasons = list(q_reasons)
        if not ctx.smoke:
            apply_quality(step, q_reasons)
        reasons_str = "; ".join(q_reasons + q_notes)
    else:
        qual = step.quality or "N/A"
        reasons_str = ""
    if not hasattr(ctx, "telemetry_rows"):
        ctx.telemetry_rows = []
    ctx.telemetry_rows.append([
        step.name, step.status, qual,
        tel.get("temp_before_c"), tel.get("temp_peak_c"), tel.get("temp_after_c"),
        tel.get("swap_io_pages"), tel.get("major_faults"), tel.get("governor"),
        step.rss_mb, tel.get("mem_avail_min_mb"), tel.get("swap_used_after_mb"),
        tel.get("psi_mem_some_avg10"), tel.get("psi_mem_full_avg10"),
        reasons_str,
    ])


MEASUREMENT_DATA = ("bench", "recall", "scale", "retrieval", "custom_bench")


def purge_step_outputs(step: Step, ctx: Ctx) -> None:
    """Entfernt Ausgaben eines frueheren Versuchs, damit sie nie als Ergebnis dieses Laufs zaehlen."""
    safe = re.sub(r"[^A-Za-z0-9_.-]", "_", step.name)
    data = ctx.outdir / "data"
    progress = data / f"fine_bench_progress__{safe}.json"
    if (getattr(ctx.args, "resume", None) or step.retrying) and progress.is_file():
        return  # feingranulare Fortsetzung: erledigte Einheiten behalten ihre Daten
    stale = [data / f"{kind}__{safe}.json" for kind in MEASUREMENT_DATA] + [progress]
    stale += [Path(v) for k, v in step.env.items() if k in ("_SCALE_OUT", "_R1_OUT", "_STOREBENCH_OUT") and v]
    for f in stale:
        f.unlink(missing_ok=True)
    dirs = [Path(step.crit_base)] if step.crit_base else []
    if step.cwd and Path(ctx.outdir) in Path(step.cwd).parents:
        dirs.append(Path(step.cwd) / "benchmarks" / "results")
    for d in dirs:
        shutil.rmtree(d, ignore_errors=True)


def run_step(step: Step, idx: int, ctx: Ctx, by_name: dict) -> None:
    safe = re.sub(r"[^A-Za-z0-9_.-]", "_", step.name)
    step.log = str(ctx.outdir / "logs" / f"{idx:03d}_{safe}.log")
    purge_step_outputs(step, ctx)
    skip = None
    if step.dep:
        d = by_name.get(step.dep)
        if d is not None and d.status not in ("PASS", "INFO"):
            skip = f"Voraussetzung `{step.dep}` ist {d.status}" + (f" ({d.detail[:100]})" if d.detail else "")
    if not skip and step.skip_grund:
        skip = step.skip_grund
    if step.cargo and ctx.cargo_ok is False:
        skip = "Toolchain nicht verfuegbar"
    if not skip and step.group in ("bench", "harness") and ctx.gate_blocked:
        skip = "Messumgebung ungueltig (siehe Schritt `messumgebung`); --tune, Host beruhigen oder --allow-dirty-env"
    if not skip and ctx.deadline and time.time() > ctx.deadline:
        step.status, step.detail = "ABGEBROCHEN", f"Zeitbudget --max-minuten {ctx.args.max_minuten} erreicht, nicht ausgefuehrt"
        Path(step.log).write_text(step.detail + "\n")
        return
    if not skip and step.cargo and not ensure_disk(ctx):
        skip = f"weniger als {ctx.args.min_free_gb} GiB frei ({free_gb(ctx.root):.1f}); Platz schaffen oder --target-dir waehlen"
    if skip:
        step.status, step.detail = "SKIPPED", skip
        Path(step.log).write_text(f"SKIPPED: {skip}\n")
        return
    step.t0 = time.time()
    _check_mem_avail_before_step(ctx, step)
    heavy_cooldown = step.group in ("bench", "harness") or (
        getattr(ctx, "fine_grained", False) and step.group in ("build", "check", "stress", "deep") and step.cargo
    )
    if heavy_cooldown and not ctx.smoke and not getattr(ctx.args, "no_cooldown", False):
        cool_c = getattr(ctx.args, "cool_target_c", 82.0)
        cool_w = getattr(ctx.args, "cool_wait_sec", 90.0) if step.group in ("bench", "harness") else min(30.0, getattr(ctx.args, "cool_wait_sec", 90.0))
        thermal_cooldown(cool_c, cool_w)
    if is_measurement(step) and not ctx.smoke:  # nach Builds/Stress erst beruhigen lassen
        quiet, lpc = wait_quiet(ctx, ctx.args.quiet_wait_min)
        step.metrics.update(last_je_cpu_vor=round(lpc, 2), swap_mb_vor=round(swap_used_mb()))
        if not quiet:
            step.validity = f"Last {lpc:.2f} je CPU vor dem Schritt"
    t0 = time.time()
    tw = TelemetryWindow()
    tw.start()
    if step.py:
        try:
            status, detail = step.py(ctx, step)
        except RUN_ABORTS as ab:
            tel = tw.finish(temp_peak_c=step.metrics.get("temp_peak_c"))
            step.seconds = round(time.time() - t0, 1)
            step.status = "PARTIAL" if step.acc else "ABGEBROCHEN"
            step.detail = f"Abbruch: {ab}. {step.detail}".strip()
            if step.log and not Path(step.log).exists():
                Path(step.log).write_text(step.detail + "\n")
            is_bh = is_measurement(step)
            _record_step_telemetry(ctx, step, tel, apply_bench_quality=is_bh and bool(step.acc))
            raise
        except Exception as e:  # Schritt selbst defekt: sichtbar machen
            status, detail = "FAIL", f"Schritt abgestuerzt: {type(e).__name__}: {e}"
            Path(step.log).write_text(traceback.format_exc())
        if not Path(step.log).exists():
            Path(step.log).write_text(detail + "\n")
        step.status, step.detail = (("INFO" if step.info and status == "PASS" else status), detail)
        step.seconds = round(time.time() - t0, 1)
        step.cpu_user, step.cpu_sys, step.rss_mb = round(step.cpu_user, 1), round(step.cpu_sys, 1), round(step.rss_mb, 1)
        is_bh = is_measurement(step)
        if is_bh:
            apply_validity(step, ctx)
        tel = tw.finish(temp_peak_c=step.metrics.get("temp_peak_c"))
        _record_step_telemetry(ctx, step, tel, apply_bench_quality=is_bh)
        return
    env = dynamic_cargo_env(ctx) if step.cargo else dict(ctx.env)
    env.update({k: v for k, v in step.env.items() if not k.startswith("_")})
    cwd = step.cwd or ctx.root
    cwd.mkdir(parents=True, exist_ok=True)
    timeout = int(step.timeout * ctx.args.timeout_faktor)
    mem = mem_for(step, ctx)
    u = s = rss = 0.0
    timed_out = mem_hit = low_mem_hit = thermal_hit = swap_hit = False
    low_mem_avail = 0.0
    thermal_temp = 0.0
    rc = 0
    total, run, last_text = step.repeat, 0, ""
    temp_peak = None
    mem_min = None
    cmd_exec = wrap_command(step.cmd, cpu_affinity=getattr(ctx.args, "cpu_affinity", None)) if step.group in ("bench", "harness") else step.cmd
    with open(step.log, "w") as fh:
        fh.write(f"$ {' '.join(cmd_exec)}\n# cwd={cwd} wiederholungen={step.repeat} timeout={timeout}s "
                 f"speicherlimit={mem / 1024:.1f}GiB TMPDIR={env.get('TMPDIR', '')}\n\n")
        while run < total:
            if step.crit_base:
                env["CRITERION_HOME"] = str(step.crit_base / f"run{run + 1}")
            if total > 1:
                fh.write(f"\n##### Lauf {run + 1}/{total}\n")
            fh.flush()
            pos = fh.tell()
            r = run_proc(
                cmd_exec, cwd, env, fh, timeout, mem,
                hard_mem_limit=step.group == "harness",
                sample_sensors=(step.group in ("bench", "harness", "build", "stress", "deep")),
                min_mem_avail_mb=float(getattr(ctx, "min_mem_avail_mb", 0.0) or 0.0),
                heartbeat_cb=getattr(ctx, "heartbeat_cb", None),
                thermal_pause_c=getattr(ctx, "thermal_pause_c", 0.0),
                thermal_resume_c=getattr(ctx, "thermal_resume_c", 0.0),
                thermal_abort_c=getattr(ctx, "thermal_abort_c", 0.0),
                allow_thermal_pause=not is_measurement(step),
                swap_thrash_limit=int(getattr(ctx, "swap_thrash_limit", 0) or 0),
                swap_thrash_mem_mb=float(getattr(ctx, "swap_thrash_mem_mb", 1536.0) or 1536.0),
            )
            fh.flush()
            u, s, rss = u + r.user, s + r.sys, max(rss, r.rss_mb)
            if r.temp_peak_c is not None:
                temp_peak = r.temp_peak_c if temp_peak is None else max(temp_peak, r.temp_peak_c)
            if r.mem_avail_min_mb is not None:
                mem_min = r.mem_avail_min_mb if mem_min is None else min(mem_min, r.mem_avail_min_mb)
            rc, timed_out, mem_hit = r.rc, r.timeout, r.mem_exceeded
            low_mem_hit = getattr(r, "low_mem_abort", False)
            if low_mem_hit:
                low_mem_avail = getattr(r, "mem_avail_at_abort_mb", None) or 0.0
            swap_hit = getattr(r, "swap_thrash_abort", False)
            thermal_hit = getattr(r, "thermal_abort", False)
            if thermal_hit:
                thermal_temp = getattr(r, "temp_at_abort_c", None) or 0.0
            last_text = read_from(Path(step.log), pos)
            if step.post:
                apply_post(step, "Auswertung", step.post, step, last_text, ctx, run)
            run += 1
            if timed_out or mem_hit or low_mem_hit or thermal_hit or swap_hit or rc != 0:
                break
            if run == total and step.adaptive and total < 5 and step.acc and noisy_fraction(step.acc) > 0:
                per_run = (time.time() - t0) / run
                if per_run <= 600:   # CV > 30 %: auf 5 Laeufe aufstocken (Plan C7), nur einmal
                    total, step.adaptive = 5, False
                    step.metrics["adaptiv_aufgestockt"] = 1
    step.seconds = round(time.time() - t0, 1)
    step.cpu_user, step.cpu_sys, step.rss_mb = round(u, 1), round(s, 1), round(rss, 1)
    text = read(Path(step.log))
    hint = diagnose(last_text or text, rc)
    if low_mem_hit:
        min_mb = float(getattr(ctx, "min_mem_avail_mb", 0.0) or 0.0)
        step.status = "ABGEBROCHEN"
        step.detail = f"Speicherschutz: MemAvailable {low_mem_avail:.0f} MiB < {min_mb:.0f} MiB. " + step.detail
        tel = tw.finish(temp_peak_c=temp_peak, mem_avail_min_mb=mem_min)
        _record_step_telemetry(ctx, step, tel, apply_bench_quality=False)
        raise _LowMemoryAbort(low_mem_avail, min_mb)
    if swap_hit:
        step.status = "PARTIAL" if step.acc else "ABGEBROCHEN"
        step.detail = f"Swap-Thrashing ({r.swap_io_pages} Seiten). " + step.detail
        tel = tw.finish(temp_peak_c=temp_peak, mem_avail_min_mb=mem_min)
        _record_step_telemetry(ctx, step, tel, apply_bench_quality=False)
        raise _SwapThrashAbort(r.swap_io_pages, r.mem_avail_at_abort_mb)
    if thermal_hit:
        th_c = float(getattr(ctx, "thermal_abort_c", 0.0) or 0.0)
        step.status = "PARTIAL" if step.acc else "ABGEBROCHEN"
        step.detail = f"Thermik-Notabbruch: CPU {thermal_temp:.1f} C >= {th_c:.1f} C. " + step.detail
        tel = tw.finish(temp_peak_c=temp_peak, mem_avail_min_mb=mem_min)
        _record_step_telemetry(ctx, step, tel, apply_bench_quality=False)
        raise _ThermalAbort(thermal_temp, th_c)
    if timed_out:
        step.status = "PARTIAL" if step.acc else "TIMEOUT"
        step.detail = f">{timeout}s je Lauf" + (" (Teilergebnisse gesichert). " if step.acc else ". ") + step.detail
    elif mem_hit:
        step.status = "PARTIAL" if step.acc else "FAIL"
        step.detail = f"Speicherlimit {mem / 1024:.1f} GiB ueberschritten, Spitzen-RSS {rss / 1024:.1f} GiB. " + step.detail
    else:
        step.rc = rc
        step.status = "PASS" if rc == 0 else ("PARTIAL" if step.criterion and step.acc else "FAIL")
        if rc != 0:
            step.detail = (first_errors(text) or f"rc={rc}") + " " + step.detail
    if step.force_fail and step.status == "PASS":
        step.status = "FAIL"
    if step.criterion and step.status == "PASS" and not step.acc:
        step.status, step.detail = "FAIL", "Criterion lieferte keine Daten (Ziel lief, aber keine estimates.json)"
    if step.name.startswith("bench__") and step.acc:
        step.detail = f"{len({r['benchmark'] for r in step.acc})} Benchmarks x {run} Lauf/Laeufe " + step.detail
    if step.name.startswith("bench__") and step.status == "PASS" and not step.acc and not step.criterion:
        step.status, step.detail = ohne_metrik(ctx, "ohne Criterion; keine Metrik aus der Ausgabe (Rohausgabe im Log)")
    if hint and step.status in ("FAIL", "PARTIAL", "TIMEOUT"):
        step.detail += " | " + hint
    step.detail = step.detail.strip()
    apply_validity(step, ctx)
    tel = tw.finish(temp_peak_c=temp_peak, mem_avail_min_mb=mem_min)
    _record_step_telemetry(ctx, step, tel, apply_bench_quality=is_measurement(step))
    # verwaiste Temp-Dateien (abgebrochene Laeufe) im Messmedium wegraeumen
    if step.group in ("bench", "harness"):
        try:
            for p in ctx.data_dir.iterdir():
                shutil.rmtree(p, ignore_errors=True) if p.is_dir() else p.unlink()
        except OSError:
            pass


def cool_after_abort(ctx: Ctx) -> bool:
    """Wartet nach einem Thermik-Abbruch auf die Fortsetz-Temperatur. False = Geraet kuehlt nicht ab."""
    if getattr(ctx.args, "no_cooldown", False):
        return False
    t_end = time.time() + THERMAL_COOL_MAX_SEC
    if ctx.deadline:
        t_end = min(t_end, ctx.deadline)
    while time.time() < t_end:
        cb = getattr(ctx, "heartbeat_cb", None)
        if cb:
            cb()
        if thermal_cooldown(ctx.thermal_resume_c, min(30.0, max(1.0, t_end - time.time())))["cooled_down"]:
            return True
    return False


def run_step_guarded(step: Step, idx: int, ctx: Ctx, by_name: dict) -> None:
    """Ein heisser Schritt beendet nicht den ganzen Lauf: abkuehlen, wiederholen, sonst als ABGEBROCHEN weiter."""
    for attempt in range(THERMAL_RETRIES + 1):
        try:
            run_step(step, idx, ctx, by_name)
            return
        except _ThermalAbort:
            if not cool_after_abort(ctx):
                raise
            if attempt == THERMAL_RETRIES:
                step.detail += f" | nach {attempt + 1} Versuchen zu heiss, Lauf geht weiter"
                return
            log = Path(step.log)
            if log.is_file():
                log.replace(log.with_suffix(f".versuch{attempt + 1}.log"))
            fresh = Step(step.group, step.name)
            for k in ("status", "rc", "seconds", "detail", "cpu_user", "cpu_sys", "rss_mb", "metrics", "acc",
                      "recall_rows", "force_fail", "force_invalid", "validity", "reason", "quality", "quality_reasons",
                      "telemetry"):
                setattr(step, k, getattr(fresh, k))
            step.retrying = True
            step.metrics["thermik_wiederholungen"] = attempt + 1


# ---------------------------------------------------------------------------------------------
# Auswertung
# ---------------------------------------------------------------------------------------------

def apply_step_quality(agg: list, steps: list, smoke: bool = False) -> None:
    """Uebertraegt Schritt-Qualitaet und -Validitaet auf jede Benchmark-Zeile."""
    by = {s.name: s for s in steps}
    for x in agg:
        s = by.get(x["step"])
        x["qualitaet"] = (s.quality if s else "") or "UNBEKANNT"
        if smoke:
            x["flags"].append("SMOKE: Funktionstest, keine Messaussage")
        if s and s.status not in ("PASS", "INFO", "UNGUELTIG"):
            x["flags"].insert(0, f"SCHRITT_{s.status}: kein gueltiger Messwert")
        if s and (s.status == "UNGUELTIG" or s.validity or s.quality == "INVALID"):
            x["flags"].insert(0, "UNGUELTIG: Messbedingungen")
        elif x["qualitaet"] in ("DEGRADED", "UNGEPRUEFT"):
            gruende = "; ".join(getattr(s, "quality_reasons", None) or []) or "Grund nicht erfasst"
            x["flags"].append(f"{x['qualitaet']}: {gruende}")


def belastbar(x: dict) -> str:
    if any(f.startswith(("NICHT", "EINZEL", "UNGUELTIG", "SYNC", "SETUP", "PAARUNG", "SCHRITT", "SMOKE")) for f in x["flags"]):
        return "nein"
    return "eingeschraenkt" if x.get("qualitaet") != "CLEAN" else "ja"


def aggregate_bench(outdir: Path, steps: list = (), smoke: bool = False) -> list:
    raw = [r for _, rows in get_data(outdir, "bench") for r in rows]
    if not raw:
        return []
    write_csv(outdir / "bench_runs.csv",
              ["step", "benchmark", "lauf", "mean_ns", "median_ns", "std_ns", "mad_ns", "ci_low_ns", "ci_high_ns", "tp_elems", "tp_bytes"],
              [[r["step"], r["benchmark"], r["run"], r["mean_ns"], r["median_ns"], r["std_ns"], r.get("mad_ns"),
                r["ci_low_ns"], r["ci_high_ns"], r["tp_elems"], r["tp_bytes"]]
               for r in sorted(raw, key=lambda x: (x["step"], x["benchmark"], x["run"]))])
    recall_steps = {st for st, rows in get_data(outdir, "recall") if rows}
    agg = aggregate_criterion_rows(raw, recall_steps)
    apply_step_quality(agg, steps, smoke)
    write_csv(outdir / "bench_results.csv",
              ["crate", "step", "benchmark", "laeufe", "median_ns", "min_ns", "max_ns", "mad_ns", "cv_pct", "mean_zu_median",
               "durchsatz_elem_s", "durchsatz_byte_s", "belastbar", "hinweise", "qualitaet"],
              [[x["crate"], x["step"], x["benchmark"], x["runs"], f"{x['median_ns']:.3f}", f"{x['min_ns']:.3f}",
                f"{x['max_ns']:.3f}", f"{x['mad_ns']:.3f}", "" if x["cv_pct"] is None else f"{x['cv_pct']:.2f}",
                "" if x["skew"] is None else f"{x['skew']:.2f}",
                "" if x["tp_elems_s"] is None else f"{x['tp_elems_s']:.1f}",
                "" if x["tp_bytes_s"] is None else f"{x['tp_bytes_s']:.1f}",
                belastbar(x), " | ".join(x["flags"]), x["qualitaet"]] for x in agg])
    return agg


def coverage_matrix(steps: list, crates: list) -> list:
    cols = ["stress", "loom", "miri", "asan", "tsan", "fuzz"]
    cell: dict = defaultdict(list)
    for s in steps:
        p = s.name.split("__")
        if p[0] in ("stress", "loom", "miri", "fuzz") and len(p) > 1:
            cell[(p[1], p[0])].append(s.status)
        elif p[0] in ("stress_build", "stress_doc") and len(p) > 1:
            cell[(p[1], "stress")].append(s.status)
        elif p[0] == "san" and len(p) > 2:
            cell[(p[2], p[1])].append(s.status)
    rows = []
    for c in crates:
        r = [c]
        for col in cols:
            st = cell.get((c, col))
            r.append("-" if not st else min(st, key=lambda x: STATUS_ORDER.get(x, 9)))
        rows.append(r)
    return ["Crate"] + cols, rows


def load_telemetry_rows(outdir: Path, skip_steps: set[str] | None = None) -> list:
    """Liest bestehende telemetry.csv-Zeilen fuer --resume, damit fruehere Messungen nicht ueberschrieben werden."""
    f = outdir / "telemetry.csv"
    if not f.is_file():
        return []
    skip = skip_steps or set()
    rows = []
    try:
        with open(f, newline="", encoding="utf-8") as fh:
            reader = csv.reader(fh)
            _header = next(reader, None)
            for row in reader:
                if row and row[0] not in skip:
                    rows.append(row)
    except OSError:
        return []
    return rows


def worst_recalls(data: list) -> list:
    """Je Schritt/Fall/k zaehlt der schlechteste gemessene Recall, nicht der letzte."""
    rec: dict = {}
    for st, rr in data:
        for r in rr:
            if "recall" in r:
                key = (st, r.get("label", r.get("datei")), r.get("k"))
                rec[key] = min(rec.get(key, r["recall"]), r["recall"])
    return [[st, label, k, v] for (st, label, k), v in sorted(rec.items(), key=lambda kv: kv[1])]


def red_build_banner(steps: list) -> list:
    bad = [f"`{s.name}` ({s.status})" for s in steps
           if (s.name.startswith("build__") or s.name in ("harness_build", "storebench_build")) and s.status in RED]
    if not bad:
        return []
    return [f"> **BUILD ROT:** {', '.join(bad)}. Von diesen Zielen gibt es keine gueltigen Zahlen; "
            "die davon abhaengigen Schritte sind Luecken.", ""]


def write_reports(ctx: Ctx, steps: list, meta: dict, final: bool = False) -> None:
    O = ctx.outdir
    rows = [dict(nr=i, gruppe=s.group, schritt=s.name, status=s.status, rc=s.rc, sekunden=s.seconds, cpu_user_s=s.cpu_user,
                 cpu_sys_s=s.cpu_sys, rss_mb=s.rss_mb, quality=getattr(s, "quality", ""), quality_reasons=s.quality_reasons,
                 detail=sanitize_paths(s.detail, ctx.root), validitaet=s.validity,
                 log=os.path.relpath(s.log, O) if s.log else "", befehl=sanitize_paths(" ".join(s.cmd), ctx.root),
                 hinweis=sanitize_paths(s.note, ctx.root), metrics=s.metrics)
            for i, s in enumerate(steps)]
    cnt = defaultdict(int)
    qual = defaultdict(list)
    for s in steps:
        cnt[s.status] += 1
        if s.quality:
            qual[s.quality].append(s.name)
    meta_out = dict(meta, final=bool(final))
    # Inkrementelle CSV-Sicherung vor results.json, damit summary-Kennzahlen konsistent sind
    agg = aggregate_bench(O, steps, smoke=bool(ctx.smoke))
    noisy_cnt = sum(1 for x in agg if x["cv_pct"] is not None and x["cv_pct"] > 10)
    unrel_cnt = sum(1 for x in agg if any(f.startswith(("NICHT", "EINZEL")) for f in x["flags"]))
    summary_obj = {
        "status_counts": dict(sorted(cnt.items(), key=lambda kv: STATUS_ORDER.get(kv[0], 9))),
        "quality_counts": {k: len(v) for k, v in sorted(qual.items())},
        "bench_count": len(agg),
        "noisy_bench_count": noisy_cnt,
        "unreliable_bench_count": unrel_cnt,
    }
    write_atomic(
        O / "results.json",
        sanitize_paths(json.dumps({"meta": meta_out, "summary": summary_obj, "steps": rows}, indent=2, ensure_ascii=False, default=str), ctx.root),
    )
    if rows:
        import io as _io
        sio = _io.StringIO()
        w = csv.DictWriter(sio, fieldnames=[k for k in rows[0] if k != "metrics"])
        w.writeheader()
        w.writerows([{k: v for k, v in r.items() if k != "metrics"} for r in rows])
        write_atomic(O / "results.csv", sanitize_paths(sio.getvalue(), ctx.root))
    tel_rows = getattr(ctx, "telemetry_rows", None)
    if tel_rows:
        write_csv_atomic(
            O / "telemetry.csv",
            ["schritt", "status", "qualitaet", "temp_vor_c", "temp_peak_c", "temp_nach_c",
             "swap_io_seiten", "major_faults", "governor", "rss_mb",
             "mem_avail_min_mb", "swap_belegt_mb", "psi_mem_some_avg10", "psi_mem_full_avg10", "gruende"],
            tel_rows,
            root=ctx.root,
        )
    cnt = defaultdict(int)
    for s in steps:
        cnt[s.status] += 1
    repro = not meta.get("dirty") and bool(meta.get("lock_sha256"))
    L = ["# Contextra Benchmark und Belastungstest", ""]
    if not final or meta.get("abbruchgrund") or cnt.get("ABGEBROCHEN", 0) > 0 or cnt.get("PENDING", 0) > 0:
        reason = meta.get("abbruchgrund") or ("Zwischenstand (Lauf noch aktiv)" if not final else "Schritte nicht abgeschlossen")
        L += [
            f"> **UNVOLLSTAENDIG:** {reason} "
            f"(ABGEBROCHEN: {cnt.get('ABGEBROCHEN', 0)}, PENDING: {cnt.get('PENDING', 0)})",
            "",
        ]
    L += red_build_banner(steps)
    red_names = {s.name for s in steps if s.status in RED}
    _rep_eff = ctx.args.repeat if ctx.args.repeat is not None else ctx.prof["repeat"]
    _rep_warn = hygiene.repetition_gate(_rep_eff)
    _therm_conflicts = hygiene.profile_thermal_conflicts(
        float(ctx.prof.get("thermal_pause_c", 0.0)),
        float(ctx.prof.get("thermal_abort_c", 0.0)),
    )
    _prof_eff = getattr(ctx, "profile_name", ctx.args.profil)
    _prof_req = getattr(ctx.args, "profil", _prof_eff)
    _prof_lbl = f"`{_prof_eff}`" + (f" (angefordert: `{_prof_req}`)" if _prof_req != _prof_eff else "")
    L += [
         f"- Gemessene Wurzel `{ctx.root}`, Commit `{meta['commit']}` ({meta['commit_date']}), Branch `{meta['branch']}`, ungespeicherte Aenderungen: {meta['dirty']}, "
         f"Cargo.lock `{(meta.get('lock_sha256') or 'FEHLT')[:12]}`, reproduzierbar: {'ja' if repro else 'NEIN'}",
         f"- Start {meta['start']}, Dauer {meta['duration_min']} min, Profil {_prof_lbl}, Wiederholungen je Bench "
         f"{_rep_eff} (adaptiv bis 5 bei CV > {NOISY_CV:g} %){f' — **{_rep_warn}**' if _rep_warn else ''}",
         f"- Host: {meta['host']}", f"- CPU: {meta['cpu']}", f"- Toolchain: {meta['rustc']}",
         f"- Messverzeichnis: `{ctx.data_dir}`, fsync wirksam: {ctx.durability_valid}",
         f"- native: {ctx.args.native}, Overflow-Checks aus: {ctx.args.no_overflow_checks}, tune: {ctx.args.tune}", "",
         "## Gesamt", ""]
    for _tc in _therm_conflicts:
        L += [f"- **Thermik-Konflikt im Profil `{ctx.args.profil}`:** {_tc}"]
    L += [f"- **{k}**: {v}" for k, v in sorted(cnt.items(), key=lambda kv: STATUS_ORDER.get(kv[0], 9))]
    if ctx.smoke:
        L += ["", "**Profil smoke: Funktionstest der Pipeline, keine Messaussage.**"]
    elif ctx.env_invalid or not ctx.durability_valid or ctx.gate_blocked:
        L += ["", "**MESSUNG UNGUELTIG ODER EINGESCHRAENKT:**"]
        L += [f"- Umgebung: {x}" for x in ctx.env_invalid]
        if ctx.gate_blocked:
            L += ["- Gate blockiert: bench/harness wurden uebersprungen"]
        if not ctx.durability_valid:
            L += ["- fsync im Messverzeichnis wirkungslos: alle Sync-/WAL-/LSM-/redb-Zahlen sind nur Obergrenzen"]
    qual = defaultdict(list)
    for s in steps:
        if s.quality:
            qual[s.quality].append(s.name)
    if qual:
        L += ["", "## Messqualitaet (bench/harness)", ""]
        L += [f"- **{k}** ({len(v)}): " + ", ".join(f"`{n}`" for n in v) for k, v in sorted(qual.items())]
    hyg = get_data(O, "hygiene")
    if hyg and hyg[0][1].get("warnungen"):
        L += ["", "**Warnungen zur Messumgebung:**"] + [f"- {w}" for w in hyg[0][1]["warnungen"]]
    L += ["", "## Rote Schritte, Abbrueche und Luecken", ""]
    red = [[f"`{s.name}`", s.status, s.seconds, s.detail[:300], f"`{os.path.relpath(s.log, O) if s.log else ''}`"]
           for s in sorted(steps, key=lambda x: STATUS_ORDER.get(x.status, 9)) if s.status in RED | GAP and s.status != "PENDING"]
    L += table(["Schritt", "Status", "Sek", "Detail", "Log"], red) if red else ["Keine."]
    # Inkrementelle CSV-Sicherung bei jedem Zwischenstand (Schutz vor Datenverlust bei Absturz/Abbruch)
    sc = []
    reo: list = []
    status_of = {x.name: x.status for x in steps}
    for st, sd in get_data(O, "scale"):
        iv = sd.get("intervals", []) if isinstance(sd, dict) else sd
        ro = sd.get("reopen") if isinstance(sd, dict) else None
        sc += [[st, x["docs_inserted"], round(x["insert_rate_docs_per_sec"], 1), x["search_p50_ns"], x["search_p95_ns"],
                x["search_p99_ns"], round(x["rss_bytes"] / 1048576, 1), x.get("recall_at_10", ""),
                x.get("hybrid_p50_ns", ""), x.get("hybrid_p99_ns", ""), x.get("settled", ""),
                status_of.get(st, "")] for x in iv]
        if ro:
            reo.append([st, ro.get("open_ms"), ro.get("first_query_ms"), ro.get("hits"), ro.get("recall_at_10")])
    if sc:
        write_csv(O / "scale_curve.csv", ["schritt", "dokumente", "einfuegerate_docs_s", "p50_ns", "p95_ns", "p99_ns", "rss_mb",
                                          "recall_at_10", "hybrid_p50_ns", "hybrid_p99_ns", "settled", "status"], sc, root=ctx.root)
    rec_rows = worst_recalls(get_data(O, "recall"))
    if rec_rows:
        write_csv(O / "recall.csv", ["schritt", "fall", "k", "recall"], rec_rows, root=ctx.root)
    fl = [r for _, rr in get_data(O, "flake") for r in rr]
    if fl:
        write_csv(O / "flake_report.csv", ["crate", "binary", "test", "ergebnisse_je_lauf", "art", "meldung"],
                  [r + [""] * (6 - len(r)) for r in fl], root=ctx.root)
    tr = [[st] + r for st, rr in get_data(O, "tests") for r in rr]
    if tr:
        write_csv(O / "tests.csv", ["schritt", "crate", "binary", "test", "ergebnisse_je_lauf"], tr, root=ctx.root)
    mrows = [[s.name, k, v] for s in steps for k, v in sorted(s.metrics.items())]
    if mrows:
        write_csv(O / "metrics.csv", ["schritt", "schluessel", "wert"], mrows, root=ctx.root)
    cb_rows = [[r.get("step", st), r.get("case", ""), r.get("metrik", ""), r.get("wert", ""), r.get("einheit", "")]
               for st, rr in get_data(O, "custom_bench") for r in rr]
    if cb_rows:
        write_csv(O / "custom_bench.csv", ["schritt", "fall", "metrik", "wert", "einheit"], cb_rows, root=ctx.root)
    slow_rows = [r for _, rr in get_data(O, "slowest_tests") for r in rr]
    if slow_rows:
        write_csv(O / "slowest_tests.csv", ["crate", "test", "sekunden"],
                  sorted(slow_rows, key=lambda r: -float(r[2])), root=ctx.root)
    ua_data = get_data(O, "unsafe_audit")
    ua_rows = []
    if ua_data:
        aud = ua_data[0][1]
        for _k, a in sorted(aud.items()):
            ua_rows.append([a.get("crate"), a.get("short"), int(bool(a.get("is_allowed_island"))),
                            int(bool(a.get("root_forbid_unsafe"))), a.get("prod_unsafe", 0), a.get("test_unsafe", 0),
                            ";".join(a.get("missing_safety") or [])])
        write_csv(O / "unsafe_audit.csv",
                  ["crate", "kurz", "erlaubte_insel", "forbid_unsafe_code", "prod_unsafe", "test_unsafe", "ohne_safety_kommentar"],
                  ua_rows, root=ctx.root)
    if final:
        crates = sorted({short(c) for c in ctx.pkgs} | set(STRESS_PRIORITY))
        crates = [c for c in crates if any(s.name.split("__")[1:2] == [c] or s.name.split("__")[2:3] == [c] for s in steps)] or crates
        h, mr = coverage_matrix(steps, crates)
        L += ["", "## Abdeckungsmatrix (schlechtester Status je Crate; `-` = kein Schritt geplant = Evidenzluecke)", ""] + table(h, mr)
        unsafe = get_data(O, "unsafe")
        if unsafe:
            u = {k: v for k, v in unsafe[0][1].items() if v}
            miri_cov = {short(c) for c in ctx.pkgs if any(s.name.startswith(f"miri__{short(c)}__") for s in steps)}
            L += ["", "Crates mit `unsafe` (Anzahl) und Miri-Abdeckung: " +
                  ", ".join(f"{k}={v}{'' if k in miri_cov else ' (OHNE Miri!)'}" for k, v in sorted(u.items(), key=lambda kv: -kv[1]))]
        ex = [(st, e) for st, rr in get_data(O, "miri_exceptions") for e in rr]
        if ex:
            L += ["", "### Miri-Ausnahmen (Tests, die Miri nicht ausfuehren kann; Gegenmassnahme: ASan + Stress)", ""] + \
                 [f"- `{st}`: {e}" for st, e in ex[:40]]
        if agg:
            noisy = [x for x in agg if x["cv_pct"] is not None and x["cv_pct"] > 10]
            unrel = [x for x in agg if any(f.startswith(("NICHT", "EINZEL")) for f in x["flags"])]
            L += ["", f"## Criterion: {len(agg)} Benchmarks, {len(noisy)} mit CV > 10 %, {len(unrel)} NICHT BELASTBAR (CV > {NOISY_CV:g} % bzw. Einzellauf)", "",
                  "Kennzahl ist der Median der Lauf-Mediane (robust gegen Ausreisser), dazu Min..Max und MAD. Die 30 langsamsten; "
                  "vollstaendig in `bench_results.csv`, jede Wiederholung in `bench_runs.csv`.", ""]
            L += table(["Crate", "Benchmark", "Median", "min..max", "MAD", "CV %", "Durchsatz", "Hinweise"],
                       [[short(x["crate"]), x["benchmark"], fmt_ns(x["median_ns"]),
                         f"{fmt_ns(x['min_ns'])}..{fmt_ns(x['max_ns'])}" if x["runs"] > 1 else "-",
                         fmt_ns(x["mad_ns"]) if x["runs"] > 1 else "-",
                         "-" if x["cv_pct"] is None else f"{x['cv_pct']:.1f}",
                         f"{x['tp_elems_s']:.3g} Elem/s" if x["tp_elems_s"] else
                         (f"{x['tp_bytes_s'] / 1048576:.3g} MiB/s" if x["tp_bytes_s"] else "-"),
                         "; ".join(x["flags"])[:90]]
                        for x in sorted(agg, key=lambda x: -x["median_ns"])[:30]], ["---", "---", "---:", "---:", "---:", "---:", "---:", "---"])
            sus = [x for x in agg if any(f.startswith(("SYNC", "SETUP", "NUR_ZEIT", "PAARUNG")) for f in x["flags"])]
            if sus:
                L += ["", "### Messfehler-Verdacht (Zahl misst nicht, was der Name verspricht)", ""]
                L += table(["Crate", "Benchmark", "Median", "Hinweis"],
                           [[short(x["crate"]), x["benchmark"], fmt_ns(x["median_ns"]),
                             "; ".join(f for f in x["flags"] if f.startswith(("SYNC", "SETUP", "NUR_ZEIT", "PAARUNG")))[:200]]
                            for x in sus])
        hs = [s for s in steps if s.group == "harness" and s.metrics and not s.name.endswith("_build")]
        if hs:
            L += ["", "## Harness-Kennzahlen", ""]
            for s in hs:
                if s.status in RED:
                    L += [f"**`{s.name}`** ({s.status}): rot, keine gueltigen Messwerte", ""]
                    continue
                L += [f"**`{s.name}`** ({s.status})", ""] + table(["Kennzahl", "Wert"], [[k, v] for k, v in list(s.metrics.items())[:30]],
                                                                  ["---", "---:"]) + [""]
        rv = [(st, r) for st, rr in get_data(O, "retrieval") for r in rr]
        if rv:
            L += ["", "## Retrieval-Validierung (Wilson 95 %)", ""]
            L += table(["Schritt", "Szenario", "n", "Metrik", "Wert", "95 %-Intervall", "Notiz"],
                       [[st, r.get("pfad") or r.get("datei"), r.get("n"), r.get("metrik", "-"), r.get("wert", "-"),
                         f"{r['ci_low']}..{r['ci_high']}" if "ci_low" in r else "-", r.get("notiz", "")] for st, r in rv[:40]])
        if sc:
            L += ["", "## Skalierung (scale-100k)", ""] + table(["Schritt", "Dokumente", "Einfuegen Docs/s", "p50", "p95", "p99", "RSS MiB", "Recall@10", "Hybrid p50", "Hybrid p99"],
                  [[r[0], r[1], r[2], fmt_ns(r[3]), fmt_ns(r[4]), fmt_ns(r[5]), r[6], r[7],
                    fmt_ns(r[8]) if r[8] != "" else "-", fmt_ns(r[9]) if r[9] != "" else "-"]
                   for r in sc if r[0] not in red_names],
                  ["---", "---:", "---:", "---:", "---:", "---:", "---:", "---:", "---:", "---:"])
            if reo:
                L += ["", "Reopen (Store schliessen, neu oeffnen, erste Anfrage):", ""] + table(
                    ["Schritt", "open ms", "erste Anfrage ms", "Treffer", "Recall@10"],
                    [r for r in reo if r[0] not in red_names])
        if rec_rows:
            L += ["", "## Gemessener Recall (schlechteste zuerst)", ""] + table(
                ["Schritt", "Fall", "k", "Recall"], [r for r in rec_rows if r[0] not in red_names][:40])
        st_steps = [s for s in steps if s.group == "stress"]
        if st_steps:
            L += ["", "## Stress / Belastungstests (Release, mehrere Laeufe)", ""]
            L += table(["Crate", "Status", "Tests", "Laeufe", "rot", "flaky", "Hang/Crash", "Detail"],
                       [[s.name.split("__", 1)[1], s.status, s.metrics.get("tests", "-"), s.metrics.get("laeufe", "-"),
                         s.metrics.get("rot", "-"), s.metrics.get("flaky", "-"), s.metrics.get("hangs", "-"), s.detail[:160]]
                        for s in st_steps])
        if fl:
            L += ["", "### Rote, flaky und haengende Tests", ""] + table(["Crate", "Test", "Art", "Ergebnisse", "Meldung"],
                  [[short(r[0]), r[2] or "-", r[4], r[3][:140], (r[5] if len(r) > 5 else "")[:160]] for r in fl[:200]])
        heavy = sorted([s for s in steps if s.status in ("PASS", "INFO", "FAIL") and (s.cpu_user + s.cpu_sys) > 0],
                       key=lambda x: -(x.cpu_user + x.cpu_sys))[:12]
        if heavy:
            L += ["", "## Ressourcenverbrauch (Top 12 nach CPU-Zeit)", ""] + table(
                ["Schritt", "Wand s", "CPU user s", "CPU sys s", "Spitzen-RSS MiB"],
                [[f"`{s.name}`", s.seconds, s.cpu_user, s.cpu_sys, s.rss_mb] for s in heavy], ["---", "---:", "---:", "---:", "---:"])
        # Vollstaendigkeit
        L += ["", "## Evidenz-Vollstaendigkeit", ""]
        bg = defaultdict(lambda: defaultdict(int))
        for s in steps:
            bg[s.group][s.status] += 1
        L += table(["Gruppe", "geplant", "PASS/INFO", "rot (FAIL/TIMEOUT/PARTIAL/UNGUELTIG/ABGEBROCHEN)", "Luecke (SKIPPED)"],
                   [[g, sum(v.values()), v.get("PASS", 0) + v.get("INFO", 0), sum(v.get(k, 0) for k in RED),
                     sum(v.get(k, 0) for k in GAP)] for g, v in ((g, bg[g]) for g in GROUPS if g in bg)])
    L += ["", "## Nicht gemessen (aus diesem Lauf nicht ableitbar)", "",
          "- Hybrid-Retrieval gegen bestes Einzelsignal (P1): kein Korpus mit echten Embeddings",
          "- Hybrid-Recall gegen echte Embeddings (scale-100k nutzt synthetische Zufallsvektoren: Recall@10 der Vektorsuche, Hybrid-Latenz, Reopen)",
          "- Reranking (keine ONNX-Inferenz)"]
    L += ["", "## Alle Schritte", ""] + table(["Gruppe", "Schritt", "Status", "Sek", "CPU s", "RSS MiB", "Detail"],
          [[s.group, f"`{s.name}`", s.status, s.seconds, round(s.cpu_user + s.cpu_sys, 1), s.rss_mb, s.detail[:140]] for s in steps])
    write_atomic(O / "summary.md", sanitize_paths("\n".join(L) + "\n", ctx.root))


def write_failures(ctx: Ctx, steps: list) -> None:
    """Letzte 200 Logzeilen jedes nicht gruenen Schritts (Plan C6)."""
    L = ["# Fehlerauszuege (letzte 200 Zeilen je nicht gruenem Schritt)", ""]
    for s in sorted(steps, key=lambda x: STATUS_ORDER.get(x.status, 9)):
        if s.status in RED | {"SKIPPED"}:
            L += [f"## `{s.name}` - {s.status}", "", s.detail[:600], ""]
            if s.log and Path(s.log).exists():
                L += ["```", *read(Path(s.log)).splitlines()[-200:], "```", ""]
    write_atomic(ctx.outdir / "failures.md", sanitize_paths("\n".join(L) + "\n", ctx.root))


def archive_logs(ctx: Ctx) -> None:
    d = ctx.outdir / "logs"
    if d.is_dir():
        try:
            with tarfile.open(ctx.outdir / "logs.tar.gz", "w:gz") as tf:
                tf.add(d, arcname="logs")
        except OSError:
            pass


def compare_runs(a: Path, b: Path) -> int:
    def load(p: Path) -> dict:
        f = p / "bench_results.csv"
        if not f.exists():
            return {}
        with open(f) as fh:
            return {f"{r['crate']}/{r['benchmark']}": (float(r["median_ns"]), float(r["cv_pct"]) if r["cv_pct"] else 0.0,
                                                       float(r.get("mad_ns") or 0.0), r.get("belastbar", "ja") != "nein")
                    for r in csv.DictReader(fh)}
    ba, bb = load(a), load(b)
    conflict = comparability_conflict(a, b)
    if not conflict and not set(ba) & set(bb):
        conflict = "keine gemeinsamen Benchmarks (bench_results.csv fehlt oder ist leer)"
    if conflict:
        print(f"Vergleich nicht moeglich: {conflict}", file=sys.stderr)
        return 2
    out = ["# Vergleich", "", f"A: `{a}`", f"B: `{b}`", "",
           "Regressions-Gate (Plan C7): Fehler nur, wenn Median_B > Median_A x 1,10 UND Differenz > 3 x MAD (groesserer MAD beider Laeufe) "
           "UND beide Messungen belastbar. Nicht belastbare Benches gehen in kein Gate ein. Negativ = B schneller.", "",
           "| Benchmark | A | B | Delta | 3xMAD | Urteil |", "|---|---:|---:|---:|---:|---|"]
    regressions = 0
    for k in sorted(set(ba) & set(bb)):
        (ma, cva, mada, oka), (mb, cvb, madb, okb) = ba[k], bb[k]
        d = (mb - ma) / ma * 100 if ma else 0.0
        m3 = 3 * max(mada, madb)
        if abs(d) <= 5 and abs(mb - ma) <= m3:
            continue
        if not (oka and okb):
            verdict = "NICHT BELASTBAR"
        elif mb > ma * 1.10 and (mb - ma) > m3:
            verdict, regressions = "REGRESSION", regressions + 1
        elif mb < ma * 0.90 and (ma - mb) > m3:
            verdict = "schneller"
        else:
            verdict = "im Rauschen"
        out.append(f"| `{k}` | {fmt_ns(ma)} | {fmt_ns(mb)} | {d:+.1f} % | {fmt_ns(m3)} | {verdict} |")
    out += ["", f"**Regressionen: {regressions}**"]
    out += only_one_side(ba, bb)
    text = "\n".join(out) + "\n"
    write_atomic(b / "vergleich.md", text)
    print(text)
    return 1 if regressions else 0


# ---------------------------------------------------------------------------------------------
# main
# ---------------------------------------------------------------------------------------------

def write_heartbeat(
    outdir: Path,
    *,
    step_idx: int = 0,
    step_name: str = "",
    status: str = "RUNNING",
    final: bool = False,
    stop_reason: str = "",
) -> None:
    """Schreibt atomar einen Lauf-Heartbeat nach `heartbeat.json` (BX-15/19)."""
    mem = read_meminfo()
    psi = read_memory_pressure()
    payload = {
        "pid": os.getpid(),
        "updated_at": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
        "epoch": round(time.time(), 3),
        "step_idx": step_idx,
        "step_name": step_name,
        "status": status,
        "final": bool(final),
        "stop_reason": stop_reason,
        "mem_available_mb": mem.get("mem_available_mb"),
        "swap_used_mb": mem.get("swap_used_mb"),
        "psi_memory": psi,
    }
    write_atomic(outdir / "heartbeat.json", json.dumps(payload, indent=2, ensure_ascii=False))


def maybe_prune_deep_target(ctx: Ctx, steps: list, idx: int) -> None:
    """Gibt tiefe Artefakt-Verzeichnisse nach Abschluss ihrer Unterphase frei (verhindert Plattenueberlauf)."""
    if not getattr(ctx, "prune_deep_targets", False):
        return
    s = steps[idx]
    rest = [x.name for x in steps[idx + 1:]]
    for prefix, sub in (("loom__", "loom"), ("miri__", "miri"), ("san__asan__", "asan"), ("san__tsan__", "tsan")):
        if s.name.startswith(prefix) and not any(n.startswith(prefix) for n in rest):
            shutil.rmtree(ctx.target_dir / sub, ignore_errors=True)
            return
    if s.name.startswith("fuzz__") and s.crate and s.cwd:
        c_pref = f"fuzz__{s.crate}__"
        if not any(n.startswith(c_pref) for n in rest):
            shutil.rmtree(Path(s.cwd) / "fuzz" / "target", ignore_errors=True)


def write_final_marker(outdir: Path, *, stop_reason: str, exit_code: int) -> None:
    """Schreibt den Abschluss-Marker `final.json` erst nach vollstaendiger Finalisierung."""
    payload = {
        "final": True,
        "pid": os.getpid(),
        "finished_at": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
        "stop_reason": stop_reason,
        "exit_code": int(exit_code),
    }
    write_atomic(outdir / "final.json", json.dumps(payload, indent=2, ensure_ascii=False))


def main() -> int:
    ap = argparse.ArgumentParser(description="Contextra: autonomes Setup, Benchmarking, Belastungs- und Tiefenpruefung")
    ap.add_argument("--profil", choices=sorted(PROFILES) + ["auto"], default="auto")
    ap.add_argument("--gruppen", help=f"kommagetrennt aus {','.join(GROUPS)} (Standard: alle; deep nicht bei smoke)")
    ap.add_argument("--deep", action="store_true", help="deep auch im Profil smoke (sonst Standard an)")
    ap.add_argument("--no-deep", action="store_true", help="Loom/Miri/Sanitizer/Fuzz weglassen")
    ap.add_argument("--only", help="Crates (Kurzname), z. B. store,vector")
    ap.add_argument("--bench", help="Bench-Ziele (kommagetrennt, z. B. wal_bench,rank_bench)")
    ap.add_argument("--filter", help="Criterion-Regex-Filter")
    ap.add_argument("--repeat", type=int, help="Wiederholungen je Criterion-Bench")
    ap.add_argument("--no-adaptive-repeat", action="store_true", help="CV>30 %%: nicht automatisch auf 5 Laeufe aufstocken")
    ap.add_argument("--native", action="store_true", help="-C target-cpu=native")
    ap.add_argument("--no-overflow-checks", action="store_true", help="overflow-checks in release/bench aus (A/B-Vergleich)")
    ap.add_argument("--tune", action="store_true", help="Governor=performance, Turbo aus, swapoff (root/sudo ohne Passwort), danach Reset")
    ap.add_argument("--allow-dirty-env", action="store_true",
                    help="Messumgebungs-Gate nicht abbrechen lassen; alle Messergebnisse werden UNGUELTIG markiert")
    ap.add_argument("--allow-dirty-worktree", action="store_true",
                    help="Start auch bei ungespeicherten Aenderungen im Arbeitsbaum erlauben")
    ap.add_argument("--strict-gate", action="store_true", help="Strenges Messumgebungs-Gate (ruhender Swap/Governor blockiert)")
    ap.add_argument("--cool-target-c", type=float, default=82.0, help="Thermisches Cooldown-Ziel in Grad C")
    ap.add_argument("--cool-wait-sec", type=float, default=90.0, help="Max. Wartezeit fuer thermisches Cooldown")
    ap.add_argument("--no-cooldown", action="store_true", help="Thermisches Cooldown ueberspringen")
    ap.add_argument("--thermal-pause-c", type=float, default=None, help="SIGSTOP-Abkuehlpause ab dieser CPU-Temp (C)")
    ap.add_argument("--thermal-abort-c", type=float, default=None, help="Notabbruch ab dieser CPU-Temp (C)")
    ap.add_argument("--fine-grained", dest="fine_grained", action="store_true", default=None,
                    help="Feingranulare Zerlegung fuer Stress/Bench (Standard bei laptop/eco)")
    ap.add_argument("--no-fine-grained", dest="fine_grained", action="store_false")
    ap.add_argument("--stress-runner", choices=["auto", "nextest", "cargo"], default="auto")
    ap.add_argument("--stress-fast-build", dest="stress_fast_build", action="store_true", default=None)
    ap.add_argument("--no-stress-fast-build", dest="stress_fast_build", action="store_false")
    ap.add_argument("--cpu-affinity", help="CPU-Pinning fuer Benches/Harness (z. B. 0-3)")
    ap.add_argument("--allow-target-prune", action="store_true", help="Erlaubt Loeschen von target/debug bei Platzmangel")
    ap.add_argument("--quiet-wait-min", type=float, default=5.0, help="max. Wartezeit auf ruhigen Host (Last/CPU < 0,25)")
    ap.add_argument("--data-dir", help="Messverzeichnis auf einem echten Blockgeraet (wird TMPDIR/BENCH_DATA_DIR)")
    ap.add_argument("--min-recall", type=float, default=0.90, help="Recall@10-Untergrenze der Skalierungsleiter (auch nach Reopen)")
    ap.add_argument("--fsync-min-us", type=float, default=FSYNC_MIN_US, help="darunter gilt fsync als wirkungslos")
    ap.add_argument("--mem-limit-gib", type=float, help="Speicherlimit je Mess-/Teststart (Standard 80 %% RAM; Watchdog, kein OOM-Kill)")
    ap.add_argument("--min-mem-avail-mb", type=float, default=None,
                    help="Sauberer Laufabbruch unterhalb dieser MemAvailable-Schwelle in MiB (Standard: 768 bei <=12GiB RAM, sonst 512; 0=aus)")
    ap.add_argument("--memory-scope", help="Lauf in systemd-run --user --scope mit MemoryMax=<LIMIT> starten (z. B. 6G)")
    ap.add_argument("--memory-swap-max", default="0", help="MemorySwapMax fuer --memory-scope (Standard: 0)")
    ap.add_argument("--max-minuten", type=int, help="globales Zeitbudget; Rest wird als ABGEBROCHEN protokolliert")
    ap.add_argument("--budget-file", help="Zeitbudgets je Bench-Ziel (TOML ab Python 3.11, sonst JSON)")
    ap.add_argument("--no-fix-manifests", action="store_true", help="fehlendes `harness = false` NICHT voruebergehend ergaenzen")
    ap.add_argument("--min-queries", type=int, default=200, help="Mindestzahl Abfragen im Retrieval-Harness")
    ap.add_argument("--core-stress-runs", type=int, help="Mindest-Stresslaeufe fuer store/engine/vector/simd/graph/sys (Standard je Profil)")
    ap.add_argument("--include-ignored", action="store_true", help="ignorierte Tests auch in laptop/eco/smoke ausfuehren")
    ap.add_argument("--stress-runs", type=int, help="Stresslaeufe je Crate ueberschreiben (z. B. 20)")
    ap.add_argument("--loom-preemptions", type=int, help="LOOM_MAX_PREEMPTIONS (Standard je Profil)")
    ap.add_argument("--fuzz-sekunden", type=int, help="Fuzzzeit je Target (Standard je Profil)")
    ap.add_argument("--gaps-ok", action="store_true", help="Exit-Code ignoriert SKIPPED-Luecken")
    ap.add_argument("--env", action="append", metavar="K=V")
    ap.add_argument("--baseline"), ap.add_argument("--save-baseline")
    ap.add_argument("--target-dir"), ap.add_argument("--jobs", type=int)
    ap.add_argument("--min-free-gb", type=float, default=MIN_FREE_GB)
    ap.add_argument("--timeout-faktor", type=float, default=1.0)
    ap.add_argument("--no-install", action="store_true", help="rustup/Cargo-Tools nicht installieren")
    ap.add_argument("--no-system-install", action="store_true", help="keine Systempakete installieren")
    ap.add_argument("--fail-fast", action="store_true")
    ap.add_argument("--list", action="store_true", help="Plan zeigen (benoetigt vorhandene Toolchain fuer die Bench-Liste)")
    ap.add_argument("--resume")
    ap.add_argument("--resume-latest", action="store_true", help="Letzten bench-* Lauf in evidence/ fortsetzen")
    ap.add_argument("--retry-failed", action="store_true", help="Bei --resume nur PASS/INFO uebernehmen, rote Schritte neu starten")
    ap.add_argument("--out-dir", help="Explizites Ausgabeverzeichnis")
    ap.add_argument("--vergleich", nargs=2, metavar=("A", "B"))
    ap.add_argument("--root", help="Repo-Wurzel (Standard: das Repo, zu dem dieses Skript gehoert)")
    ap.add_argument("--klonen", action="store_true", help="Fehlt der Workspace, den Stand von --repo-url klonen und den Klon messen")
    ap.add_argument("--repo-url", default=REPO_URL)
    args = ap.parse_args()
    if args.vergleich:
        return compare_runs(Path(args.vergleich[0]), Path(args.vergleich[1]))
    if sys.version_info < (3, 9):
        sys.exit("Python 3.9+ erforderlich")
    if not args.list:
        scope_rc = maybe_reexec_in_memory_scope(args, sys.argv)
        if scope_rc is not None:
            return scope_rc

    if args.gruppen:
        groups = {g.strip() for g in args.gruppen.split(",")}
    else:
        groups = set(GROUPS)
        if args.no_deep or (args.profil == "smoke" and not args.deep):
            groups.discard("deep")
    if args.deep:
        groups.add("deep")
    bad = groups - set(GROUPS)
    if bad:
        sys.exit(f"unbekannte Gruppen: {sorted(bad)}")
    groups.add("setup")  # alles andere haengt davon ab

    root = find_root(args)
    start = dt.datetime.now(dt.timezone.utc)
    commit = sh("git rev-parse --short HEAD", root) or "nogit"
    if not args.list:
        is_dirty = bool(sh("git status --porcelain -- . ':(exclude)evidence'", root))
        dirty_err = check_clean_worktree(is_dirty, bool(getattr(args, "allow_dirty_worktree", False)))
        if dirty_err:
            print(dirty_err, file=sys.stderr)
            return 2
    now = {"commit": commit, "source_fp": source_fingerprint(root),
           "dirty": bool(sh("git status --porcelain -- . ':(exclude)evidence'", root))}

    def prev_meta(d: Path) -> dict:
        try:
            return json.loads((d / "results.json").read_text(encoding="utf-8")).get("meta") or {}
        except (OSError, ValueError):
            return {}

    if args.resume_latest and not args.resume:
        cand = [d for d in sorted((root / "evidence").glob("bench-*")) if prev_meta(d) and not resume_conflict(prev_meta(d), now)]
        if cand:
            args.resume = str(cand[-1])
        else:
            print("Kein frueherer Lauf mit diesem Quellstand: neuer Lauf.")
    if args.resume and (Path(args.resume) / "results.json").exists():
        pm = prev_meta(Path(args.resume))
        why = resume_conflict(pm, now)
        if why:
            print(f"--resume abgelehnt: {why}. Neuen Lauf starten, sonst mischt der Bericht zwei Staende.", file=sys.stderr)
            return 2
        if args.profil == "auto" and pm.get("profil") in PROFILES:
            args.profil = pm["profil"]   # auto haengt an Temperatur und RAM; ein Lauf hat genau ein Profil
        elif pm.get("profil") and pm["profil"] != args.profil:
            print(f"--resume abgelehnt: Lauf nutzt Profil {pm['profil']}, angefordert ist {args.profil}.", file=sys.stderr)
            return 2
    if args.resume:
        outdir = Path(args.resume).resolve()
    elif args.out_dir:
        outdir = Path(args.out_dir).resolve()
    else:
        outdir = root / "evidence" / f"bench-{start.strftime('%Y%m%dT%H%M%SZ')}-{commit}"
    if not args.list:
        (outdir / "logs").mkdir(parents=True, exist_ok=True)
    ctx = Ctx(root, outdir, args)
    add_cargo_to_path(ctx)
    meta = collect_meta(ctx, start)
    meta.update(source_fp=now["source_fp"], profil=ctx.profile_name)
    ctx.meta = meta
    if args.resume and not args.list:
        (outdir / "final.json").unlink(missing_ok=True)   # der Lauf ist wieder offen
    t_start = time.time()
    previous = {}
    if args.resume and (outdir / "results.json").exists():
        previous = {s["schritt"]: s for s in json.loads((outdir / "results.json").read_text(encoding="utf-8"))["steps"]}
        kept_steps = {k for k, v in previous.items() if v.get("status") in ("PASS", "INFO")
                      and k not in ("rust_toolchain", "workspace_metadata", "messumgebung")}
        ctx.telemetry_rows = load_telemetry_rows(outdir, skip_steps=set(previous) - kept_steps)
    if not args.list:
        save_worktree(ctx)
        atexit.register(restore_manifests, ctx)

    steps: list = build_plan(ctx, groups)
    by_name = {s.name: s for s in steps}

    def expand(apply: bool = True) -> None:
        extra = expand_plan(ctx, groups, apply)
        steps.extend(extra)
        by_name.update({e.name: e for e in extra})

    if args.list:  # nur Plan: einzig cargo metadata (lesend) wird ausgefuehrt, nichts wird veraendert
        if shutil.which("cargo") and step_metadata(ctx, Step("setup", "m", py=None))[0] == "PASS":
            expand(apply=False)
        else:
            print("Hinweis: ohne cargo/Toolchain ist nur der Setup-Teil des Plans bekannt.")
        for n, s in enumerate(steps):
            print(f"{n:03d} [{s.group:7s}] {s.name:58s} {' '.join(s.cmd) if s.cmd else '(Python-Schritt)'}")
        print(f"\n{len(steps)} Schritte geplant.")
        return 0

    print(f"Ausgabe: {outdir}\nPlatz frei: {free_gb(root):.1f} GiB\n")
    expanded = False
    stop_reason = ""
    saved_signals = install_signal_handlers()
    i = 0
    write_heartbeat(outdir, step_idx=0, step_name="init", status="RUNNING", final=False)
    try:
        while i < len(steps):
            s = steps[i]
            ctx.heartbeat_cb = lambda _idx=i, _name=s.name: write_heartbeat(
                outdir, step_idx=_idx, step_name=_name, status="RUNNING", final=False
            )
            prev = previous.get(s.name)
            if prev and prev["status"] in ("PASS", "INFO") and s.name not in ("rust_toolchain", "workspace_metadata", "messumgebung"):
                s.status, s.seconds, s.detail = prev["status"], prev["sekunden"], (prev["detail"] + " (uebernommen)").strip()
                s.rc = prev.get("rc")
                s.cpu_user = float(prev.get("cpu_user_s") or 0.0)
                s.cpu_sys = float(prev.get("cpu_sys_s") or 0.0)
                s.rss_mb = float(prev.get("rss_mb") or 0.0)
                s.log = str(outdir / prev["log"]) if prev["log"] else ""
                s.metrics = prev.get("metrics") or {}
                s.quality, s.validity = prev.get("quality", ""), prev.get("validitaet", "")
                s.quality_reasons = prev.get("quality_reasons") or []
                print(f"[{i + 1:03d}] {s.group:8s} {s.name} ... uebernommen")
            else:
                print(f"[{i + 1:03d}/{len(steps)}] {s.group:8s} {s.name} ...", end=" ", flush=True)
                write_heartbeat(outdir, step_idx=i, step_name=s.name, status="RUNNING", final=False)
                run_step_guarded(s, i, ctx, by_name)
                check_source_drift(s, ctx)
                maybe_prune_deep_target(ctx, steps, i)
                if s.name == "rust_toolchain":
                    ctx.cargo_ok = s.status == "PASS"
                print(f"{s.status} ({s.seconds}s) {s.detail[:110]}")
            if s.name == "messumgebung" and not expanded:
                expanded = True
                if ctx.pkgs:
                    expand()
                    ctx.source_fp = source_fingerprint(ctx.root)
                else:
                    print("Hinweis: ohne Workspace-Metadaten gibt es keine Bench-/Stress-Schritte.")
            meta["duration_min"] = round((time.time() - t_start) / 60, 1)
            write_reports(ctx, steps, meta)
            write_heartbeat(outdir, step_idx=i, step_name=s.name, status=s.status, final=False)
            if args.fail_fast and s.status in ("FAIL", "TIMEOUT") and s.group != "setup":
                stop_reason = "Abbruch durch --fail-fast nach " + s.name
                print(stop_reason)
                break
            i += 1
    except _SwapThrashAbort as swap_abort:
        stop_reason = f"Abbruch wegen Swap-Thrashing ({swap_abort})"
        print(f"\n{stop_reason}. Zwischenstand gespeichert. Fortsetzen: --resume {outdir}")
    except _LowMemoryAbort as mem_abort:
        stop_reason = f"Abbruch wegen Speicherdruck ({mem_abort})"
        print(f"\n{stop_reason}. Zwischenstand gespeichert. Fortsetzen: --resume {outdir}")
    except _ThermalAbort as th_abort:
        stop_reason = f"Abbruch wegen Thermik-Notgrenze ({th_abort})"
        print(f"\n{stop_reason}. Zwischenstand gespeichert. Fortsetzen: --resume {outdir}")
    except _SignalAbort as sig_abort:
        stop_reason = f"Abbruch durch Signal {sig_abort.signame}"
        print(f"\n{stop_reason}. Zwischenstand gespeichert. Fortsetzen: --resume {outdir}")
    except KeyboardInterrupt:
        stop_reason = "Abbruch durch Benutzer (Strg-C)"
        print(f"\nAbgebrochen. Zwischenstand gespeichert. Fortsetzen: --resume {outdir}")
    except Exception as e:  # Runner-Fehler darf Evidenz nicht verlieren
        stop_reason = f"Runner-Fehler {type(e).__name__}: {e}"
        (outdir / "runner_error.txt").write_text(traceback.format_exc())
        print(f"\nRunner-Fehler: {e} (runner_error.txt)")
    finally:
        for sig, old_handler in saved_signals:
            try:
                signal.signal(sig, old_handler)
            except (ValueError, OSError):
                pass
        untune_fehler = untune(ctx)
        if untune_fehler:
            print("WARNUNG: Systemwerte NICHT zurueckgesetzt: " + "; ".join(untune_fehler), file=sys.stderr)
            write_atomic(outdir / "untune_fehler.txt", "\n".join(untune_fehler) + "\n")
        if ctx.manifest_orig:
            write_atomic(outdir / "manifest.patch", manifest_patch_text(ctx, ctx.manifest_orig))
        restore_manifests(ctx)
        if getattr(ctx, "own_data_dir", False) and ctx.data_dir.name.startswith(("contextra-bench-", "tmp")):
            shutil.rmtree(ctx.data_dir, ignore_errors=True)
    finalize_pending_steps(steps, stop_reason)
    meta["duration_min"] = round((time.time() - t_start) / 60, 1)
    meta["abbruchgrund"] = stop_reason
    write_reports(ctx, steps, meta, final=True)
    write_failures(ctx, steps)
    archive_logs(ctx)
    red = [s for s in steps if s.status in RED]
    gaps = [s for s in steps if s.status in GAP]
    exit_code = 1 if red or (gaps and not args.gaps_ok) else 0
    write_heartbeat(outdir, step_idx=len(steps), step_name="final", status="FINISHED", final=True, stop_reason=stop_reason)
    write_final_marker(outdir, stop_reason=stop_reason, exit_code=exit_code)
    print(f"\nFertig in {meta['duration_min']} min. rot: {len(red)}  Luecken: {len(gaps)}  -> {outdir}/summary.md")
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
