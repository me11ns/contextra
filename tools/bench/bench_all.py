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
  python3 bench_all.py --status evidence/bench-...    # laeuft, beendet oder abgebrochen?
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

Aufbau: diese Datei enthaelt nur Aufruf und Ablauf; die Abschnitte liegen in `bench_lib/lauf/` (B-1085).

Grenzen (ehrlich): Der Runner veraendert keinen Rust-Quellcode. Bench-Implementierungen und ein statisches
Criterion-Harness-Gate liegen im Workspace; der Runner prueft, baut und misst diese Ziele. Nicht Teil des
Benchmark-Runners sind Loom-Modelle gegen Produktionscode und ein Crash-Konsistenz-Harness. Nur Python-
Standardbibliothek (3.9+), Linux (macOS eingeschraenkt).
"""
from __future__ import annotations

import argparse
import atexit
import datetime as dt
import json
import shutil
import signal
import subprocess
import sys
import time
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from bench_lib import repo_root, write_atomic  # noqa: E402
from bench_lib.hardware import FSYNC_MIN_US  # noqa: E402
from bench_lib.lauf.ausfuehrung import maybe_prune_deep_target, run_step_guarded  # noqa: E402
from bench_lib.lauf.basis import (  # noqa: E402
    Ctx,
    Step,
    _LowMemoryAbort,
    _SwapThrashAbort,
    _ThermalAbort,
    add_cargo_to_path,
    finalize_pending_steps,
    free_gb,
    read,
    sh,
)
from bench_lib.lauf.bericht import (  # noqa: E402
    archive_logs,
    compare_runs,
    load_telemetry_rows,
    pruefe_status,
    write_failures,
    write_final_marker,
    write_heartbeat,
    write_reports,
)
from bench_lib.lauf.konstanten import GAP, GROUPS, MIN_FREE_GB, PROFILES, RED, REPO_URL  # noqa: E402
from bench_lib.lauf.plan import build_plan, expand_plan, manifest_patch_text, restore_manifests  # noqa: E402
from bench_lib.lauf.setup import step_metadata  # noqa: E402
from bench_lib.lauf.umgebung import (  # noqa: E402
    check_clean_worktree,
    check_source_drift,
    collect_meta,
    maybe_reexec_in_memory_scope,
    resume_conflict,
    save_worktree,
    source_fingerprint,
    untune,
)
from bench_lib.proc import SignalAbort as _SignalAbort, install_signal_handlers  # noqa: E402


# ---------------------------------------------------------------------------------------------
# Messwurzel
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
# main
# ---------------------------------------------------------------------------------------------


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
    ap.add_argument("--status", metavar="VERZ", help="Lauf pruefen; ein toter Prozess wird als abgebrochen vermerkt")
    ap.add_argument("--out-dir", help="Explizites Ausgabeverzeichnis")
    ap.add_argument("--vergleich", nargs=2, metavar=("A", "B"))
    ap.add_argument("--root", help="Repo-Wurzel (Standard: das Repo, zu dem dieses Skript gehoert)")
    ap.add_argument("--klonen", action="store_true", help="Fehlt der Workspace, den Stand von --repo-url klonen und den Klon messen")
    ap.add_argument("--repo-url", default=REPO_URL)
    args = ap.parse_args()
    if args.vergleich:
        return compare_runs(Path(args.vergleich[0]), Path(args.vergleich[1]))
    if args.status:
        return pruefe_status(Path(args.status).resolve())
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
