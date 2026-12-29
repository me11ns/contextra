"""Plan des Laufs: Gruppen und Schritte aus den Workspace-Metadaten."""
from __future__ import annotations

import difflib
import json
import re
import shutil
import sys
from collections import defaultdict
from pathlib import Path

try:
    import tomllib
except ImportError:  # Python 3.11+
    tomllib = None

from bench_lib import classify_bench, e2e_bin_path, parse_bench_entries, unsafe_count
from bench_lib.lauf.auswertung import (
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
from bench_lib.lauf.basis import Ctx, Step, read, selected_crates, short
from bench_lib.lauf.benchziele import FSYNC_BENCH, _nur_mit_only, make_custom_bench, make_fine_bench, make_fsync_check
from bench_lib.lauf.deep import make_loom, make_miri, make_san
from bench_lib.lauf.konstanten import (
    ASAN_EXTRA_CRATES,
    BUDGETS,
    BUDGET_DEFAULT_MIN,
    CORE_STRESS,
    GROUPS,
    LOOM_CRITICAL,
    MIRI_EXTRA_CRATES,
    STRESS_PRIORITY,
    TSAN_CRATES,
)
from bench_lib.lauf.pruefungen import (
    step_clippy_per_crate,
    step_panic_surface,
    step_unsafe_inventory,
    step_zero_panic_per_crate,
)
from bench_lib.lauf.setup import (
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
from bench_lib.lauf.stress import make_stress, make_stress_build, make_stress_doc, make_stress_run
from bench_lib.lauf.umgebung import step_messumgebung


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
