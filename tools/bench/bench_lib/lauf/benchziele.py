"""Bench-Ziele: Criterion-Einheiten, eigene Harnesse, fsync-Nachweis."""
from __future__ import annotations

import json
import re
import shutil
import time
from collections import defaultdict
from pathlib import Path
from typing import Callable, Optional

from bench_lib import thermal_cooldown, wrap_command
from bench_lib.lauf.auswertung import apply_post, noisy_fraction, post_bench, post_recall
from bench_lib.lauf.basis import (
    Ctx,
    Step,
    _check_mem_avail_before_step,
    _check_run_aborts,
    _invoke_run_proc,
    capture,
    diagnose,
    dynamic_cargo_env,
    first_errors,
    put_data,
    read,
    read_from,
)
from bench_lib.stats import evaluate_fsync_trace


def _resolve_bench_executable(ctx: Ctx, crate: str, bench_name: str, req_features: list) -> Optional[str]:
    """Ermittelt den Pfad des kompilierten Bench-Binaries ohne Neubau-Overhead."""
    key = f"{crate}::{bench_name}"
    cached = getattr(ctx, "bench_bins", {}).get(key)
    if isinstance(cached, str) and Path(cached).is_file():
        return cached
    feat = ["--features", ",".join(req_features)] if req_features else []
    cmd = ["cargo", "bench", "-p", crate, "--bench", bench_name, "--locked"] + feat + ["--no-run", "--message-format=json"]
    rc, out, _ = capture(cmd, ctx.root, dynamic_cargo_env(ctx), 300)
    if rc != 0:
        return None
    for line in out.splitlines():
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get("reason") == "compiler-artifact" and m.get("executable") and m.get("target", {}).get("name") == bench_name:
            exe = m["executable"]
            if Path(exe).is_file():
                if hasattr(ctx, "bench_bins"):
                    ctx.bench_bins[key] = exe
                return exe
    return None


def _discover_criterion_units(
    ctx: Ctx,
    exec_prefix: list,
    is_exe: bool,
    granularity: str,
    user_filter: Optional[str] = None,
) -> tuple[list[tuple[str, list[str]]], int, bool]:
    """Ermittelt feingranulare Benchmark-Einheiten via `--list`.

    Returns: ([(unit_id, criterion_filter_args)], total_discovered_benchmarks, filter_applied_in_python)
    """
    list_cmd = exec_prefix + (["--list"] if is_exe else ["--", "--list"])
    rc, out, _ = capture(list_cmd, ctx.root, dynamic_cargo_env(ctx), 60)
    if rc != 0 or not out:
        flt = [user_filter] if user_filter else []
        return [("ALL", flt)], 0, False
    bids: list[str] = []
    for line in out.splitlines():
        if not line.endswith(": benchmark"):
            continue
        bid = line[:-len(": benchmark")].strip()
        if bid:
            bids.append(bid)
    total_found = len(bids)
    if user_filter:
        try:
            rx = re.compile(user_filter)
            bids = [b for b in bids if rx.search(b)]
        except re.error:
            bids = [b for b in bids if user_filter in b]
        if not bids:
            return [], total_found, True
    if not bids:
        return [("ALL", [])], total_found, True
    if granularity == "benchmark":
        return [(bid, [f"^{re.escape(bid)}$"]) for bid in bids], total_found, True
    if granularity == "group":
        grouped: dict[str, list[str]] = defaultdict(list)
        order: list[str] = []
        for bid in bids:
            grp = bid.split("/", 1)[0]
            if grp not in grouped:
                order.append(grp)
            grouped[grp].append(bid)
        units: list[tuple[str, list[str]]] = []
        for grp in order:
            members = grouped[grp]
            if any("/" in m for m in members):
                # Exakt Gruppe mit Slash oder flacher Name ohne Slash
                pat = f"^{re.escape(grp)}/" if all("/" in m for m in members) else f"^{re.escape(grp)}(?:/|$)"
            else:
                pat = f"^{re.escape(grp)}$"
            units.append((grp, [pat]))
        return units, total_found, True
    return [("ALL", [user_filter] if user_filter else [])], total_found, True


def _nur_mit_only(S: list, group: str, names: list, grund: str, crate: str = "") -> None:
    """Haengt Schritte an, die wegen --only nicht gewaehlt sind: sie erscheinen als SKIPPED mit Grund, nicht still als fehlend."""
    for nm in names:
        s = Step(group, nm, cargo=False, crate=crate)
        s.skip_grund = grund
        S.append(s)


def ohne_metrik(ctx: Ctx, msg: str) -> tuple:
    """Bench-Lauf ohne auswertbare Metrik ist FAIL (kein Messnachweis). INFO nur, wenn der Nutzer --filter ausdruecklich setzt."""
    if getattr(ctx.args, "filter", None):
        return "INFO", f"{msg} (Nutzerfilter --filter {ctx.args.filter!r} gesetzt)"
    return "FAIL", f"{msg}: kein Messnachweis (kein --filter gesetzt)"


def make_custom_bench(crate: str, bench_name: str, base_cmd: list, req_features: list,
                      timeout: int, mem_mb: Optional[float]) -> Callable:
    """Fuehrt Nicht-Criterion-Bench-Targets (custom/libtest) direkt ueber das gebaute Binary mit Guards aus."""
    def fn(ctx: Ctx, step: Step):
        exe = _resolve_bench_executable(ctx, crate, bench_name, req_features)
        exec_cmd = [exe] if exe else list(base_cmd)
        if bench_name == "recovery_sigkill" and not getattr(ctx, "smoke", False):
            exec_cmd = exec_cmd + (["--bench"] if exe else ["--", "--bench"])
        cmd = wrap_command(exec_cmd, cpu_affinity=getattr(ctx.args, "cpu_affinity", None))
        env = dynamic_cargo_env(ctx)
        for k, v in step.env.items():
            if not k.startswith("_"):
                env[k] = v
        mem = mem_mb if mem_mb is not None else ctx.mem_limit_mb
        with open(step.log, "w") as fh:
            fh.write(f"$ {' '.join(cmd)}\n# cwd={ctx.root} timeout={timeout}s speicherlimit={mem / 1024:.1f}GiB TMPDIR={env.get('TMPDIR', '')}\n\n")
            fh.flush()
            pos = fh.tell()
            r = _invoke_run_proc(
                ctx, cmd, ctx.root, env, fh, timeout, mem_limit_mb=mem,
                sample_sensors=True, allow_thermal_pause=False,
            )
            fh.flush()
        step.cpu_user += r.user
        step.cpu_sys += r.sys
        step.rss_mb = max(step.rss_mb, r.rss_mb)
        if getattr(r, "temp_peak_c", None) is not None:
            prev_t = step.metrics.get("temp_peak_c")
            step.metrics["temp_peak_c"] = r.temp_peak_c if prev_t is None else max(prev_t, r.temp_peak_c)
        chunk = read_from(Path(step.log), pos)
        evaluated = apply_post(step, "Auswertung", post_recall, step, chunk, ctx, 0)
        try:
            for p in ctx.data_dir.iterdir():
                shutil.rmtree(p, ignore_errors=True) if p.is_dir() else p.unlink()
        except OSError:
            pass
        _check_run_aborts(r, ctx)
        if r.timeout:
            return "TIMEOUT", f">{timeout}s"
        if r.mem_exceeded:
            return "FAIL", f"Speicherlimit {mem / 1024:.1f} GiB ueberschritten (Peak {r.rss_mb / 1024:.1f} GiB)"
        if r.rc != 0:
            return "FAIL", (first_errors(chunk) or f"rc={r.rc}") + (" | " + diagnose(chunk, r.rc) if diagnose(chunk, r.rc) else "")
        if not evaluated:
            return "FAIL", step.detail.strip(" |")
        if bench_name == "recovery_sigkill":
            if step.metrics.get("recovery_invalid_reasons"):
                return "FAIL", f"recovery_sigkill UNGUELTIG: {step.metrics['recovery_invalid_reasons']}"
            if not any(k.startswith("reopen_") and k.endswith("_ms") for k in step.metrics):
                return "FAIL", "recovery_sigkill: kein gueltiges JSON mit reopen_ms"
        if step.metrics or step.recall_rows:
            return "PASS", step.detail or f"{len(step.metrics)} Metriken gemessen"
        return ohne_metrik(ctx, "ohne Criterion; keine Metrik aus der Ausgabe (Rohausgabe im Log)")
    return fn


def make_fine_bench(crate: str, bench_name: str, base_cmd: list, crit_flags: list,
                    timeout: int, repeat: int, adaptive: bool, mem_mb: Optional[float],
                    req_features: Optional[list] = None) -> Callable:
    """Fuehrt Criterion-Benchmarks feingranular (je Benchmark/Gruppe) aus, mit Cooldown, Resume & Sofortsicherung."""
    def fn(ctx: Ctx, step: Step):
        exe = _resolve_bench_executable(ctx, crate, bench_name, req_features or [])
        is_exe = exe is not None
        exec_prefix = [exe, "--bench"] if is_exe else base_cmd
        user_filter = getattr(ctx.args, "filter", None)
        gran = getattr(ctx, "bench_granularity", "benchmark")
        if gran == "auto":
            gran = "group" if getattr(ctx, "fine_grained", False) else "target"
        units, total_found, py_filtered = _discover_criterion_units(ctx, exec_prefix, is_exe, gran, user_filter)
        if not units:
            if user_filter:
                return "INFO", f"0/{total_found} Benchmarks passen zu --filter {user_filter!r}"
            return "FAIL", f"0 Benchmarks gefunden ({total_found} gelistet) ohne --filter: kein Messnachweis"
        base_flags = list(crit_flags)
        if py_filtered and user_filter and user_filter in base_flags:
            base_flags = [f for f in base_flags if f != user_filter]
        env = dynamic_cargo_env(ctx)
        for k, v in step.env.items():
            if not k.startswith("_"):
                env[k] = v
        mem = mem_mb if mem_mb is not None else ctx.mem_limit_mb
        total = max(1, repeat)
        adaptive_left = adaptive and 2 <= total < 5
        completed: set[tuple[int, str]] = set()
        prog_name = re.sub(r"[^A-Za-z0-9_.-]", "_", step.name)
        prog_file = ctx.outdir / "data" / f"fine_bench_progress__{prog_name}.json"
        resuming = (bool(getattr(ctx.args, "resume", None)) or step.retrying) and prog_file.is_file()
        if resuming:
            try:
                pd = json.loads(prog_file.read_text(encoding="utf-8"))
                completed = {(int(r_i), str(u_i)) for r_i, u_i in (pd.get("completed") or [])}
                total = max(total, int(pd.get("total", total)))
                adaptive_left = bool(pd.get("adaptive_left", adaptive_left))
            except (OSError, ValueError, TypeError):
                completed = set()
            bench_file = ctx.outdir / "data" / f"bench__{prog_name}.json"
            if bench_file.is_file():
                try:
                    step.acc = json.loads(bench_file.read_text(encoding="utf-8"))
                except (OSError, ValueError):
                    pass
            recall_file = ctx.outdir / "data" / f"recall__{prog_name}.json"
            if recall_file.is_file():
                try:
                    step.recall_rows = json.loads(recall_file.read_text(encoding="utf-8"))
                except (OSError, ValueError):
                    pass
        post_errors = 0
        run = 0
        t_runs_start = time.monotonic()
        rc_last = 0
        timed_out = mem_hit = False
        log_mode = "a" if (resuming and Path(step.log).is_file()) else "w"
        with open(step.log, log_mode) as fh:
            while run < total:
                if step.crit_base:
                    env["CRITERION_HOME"] = str(step.crit_base / f"run{run + 1}")
                for u_idx, (uid, flt) in enumerate(units):
                    if (run, uid) in completed:
                        continue
                    _check_mem_avail_before_step(ctx, step)
                    if not ctx.smoke and not getattr(ctx.args, "no_cooldown", False) and (run > 0 or u_idx > 0):
                        thermal_cooldown(getattr(ctx.args, "cool_target_c", 82.0),
                                         min(60.0, getattr(ctx.args, "cool_wait_sec", 90.0)))
                    cmd = wrap_command(exec_prefix + ([] if is_exe else ["--"]) + base_flags + flt,
                                       cpu_affinity=getattr(ctx.args, "cpu_affinity", None))
                    fh.write(f"\n##### Lauf {run + 1}/{total} Einheit={uid}: {' '.join(cmd)}\n")
                    fh.flush()
                    pos = fh.tell()
                    r = _invoke_run_proc(
                        ctx, cmd, ctx.root, env, fh, timeout, mem_limit_mb=mem,
                        sample_sensors=True, allow_thermal_pause=False,
                    )
                    fh.flush()
                    step.cpu_user += r.user
                    step.cpu_sys += r.sys
                    step.rss_mb = max(step.rss_mb, r.rss_mb)
                    if getattr(r, "temp_peak_c", None) is not None:
                        prev_t = step.metrics.get("temp_peak_c")
                        step.metrics["temp_peak_c"] = r.temp_peak_c if prev_t is None else max(prev_t, r.temp_peak_c)
                    chunk = read_from(Path(step.log), pos)
                    evaluated = apply_post(step, f"Auswertung ({uid})", post_bench, step, chunk, ctx, run)
                    post_errors += not evaluated
                    try:
                        for p in ctx.data_dir.iterdir():
                            shutil.rmtree(p, ignore_errors=True) if p.is_dir() else p.unlink()
                    except OSError:
                        pass
                    if evaluated and r.rc == 0 and not r.timeout and not r.mem_exceeded and not getattr(r, "low_mem_abort", False) and not getattr(r, "thermal_abort", False) and not getattr(r, "swap_thrash_abort", False):
                        completed.add((run, uid))
                        put_data(ctx.outdir, "fine_bench_progress", step.name, {
                            "completed": sorted([r_i, u_i] for r_i, u_i in completed),
                            "total": total,
                            "adaptive_left": adaptive_left,
                        })
                    cb = getattr(ctx, "save_progress_cb", None)
                    if cb:
                        try:
                            cb()
                        except Exception:
                            pass
                    _check_run_aborts(r, ctx)
                    if r.timeout:
                        timed_out = True
                        break
                    if r.mem_exceeded:
                        mem_hit = True
                        break
                    if r.rc != 0:
                        rc_last = r.rc or 1
                        break
                if timed_out or mem_hit or rc_last != 0:
                    break
                run += 1
                if run == total and adaptive_left and step.acc and noisy_fraction(step.acc) > 0:
                    per_run = (time.monotonic() - t_runs_start) / max(1, run)
                    if per_run <= 600:
                        total, adaptive_left = 5, False
                        step.metrics["adaptiv_aufgestockt"] = 1
                        put_data(ctx.outdir, "fine_bench_progress", step.name, {
                            "completed": sorted([r_i, u_i] for r_i, u_i in completed),
                            "total": total,
                            "adaptive_left": adaptive_left,
                        })
        step.metrics["gruppen"] = len(units)
        step.metrics["granularity"] = gran
        step.metrics["laeufe"] = run
        n_b = len({r["benchmark"] for r in step.acc})
        if timed_out:
            return ("PARTIAL" if step.acc else "TIMEOUT"), f">{timeout}s je Einheit ({n_b} Benchmarks gesichert)"
        if mem_hit:
            return ("PARTIAL" if step.acc else "FAIL"), f"Speicherlimit {mem / 1024:.1f} GiB ueberschritten ({n_b} Benchmarks gesichert)"
        if rc_last != 0:
            return ("PARTIAL" if step.acc else "FAIL"), f"rc={rc_last} ({n_b} Benchmarks gesichert)"
        if not step.acc:
            return "FAIL", "Criterion lieferte keine Daten"
        if post_errors:
            return "PARTIAL", step.detail.strip(" |")
        return "PASS", f"{n_b} Benchmarks x {run} Lauf/Laeufe ({len(units)} Einheiten, {gran})"
    return fn


# Abgeschlossene Aufrufe aus `strace -f -T`: vollstaendige Zeilen und "<... X resumed>"-Fortsetzungen.
FSYNC_BENCH = "lsm_commit_probe_bench"
FSYNC_FILTER = "single_writer_1put_per_commit"


def make_fsync_check(crate: str, bench: str) -> Callable:
    """Plan 0.1: strace-Nachweis, dass pro Append wirklich fsync/fdatasync aufgerufen wird, plus Latenz je Aufruf."""
    def fn(ctx: Ctx, step: Step):
        if not shutil.which("strace"):
            return "SKIPPED", "LUECKE: strace fehlt (apt install strace); fsync-Syscall nicht nachgewiesen"
        exe = _resolve_bench_executable(ctx, crate, bench, [])
        if not exe:
            return "FAIL", f"Bench-Binary nicht gefunden ({crate}::{bench})"
        trace = ctx.outdir / "logs" / "strace_fsync.txt"
        trace.unlink(missing_ok=True)  # nie die Spur eines frueheren Laufs auswerten
        env = dict(ctx.env, LC_ALL="C")
        cmd = ["strace", "-f", "-T", "-o", str(trace), "-e", "trace=fsync,fdatasync,sync_file_range", exe, "--bench",
               FSYNC_FILTER, "--warm-up-time", "0.3", "--measurement-time", "1", "--sample-size", "10", "--noplot"]
        rc, o, e = capture(cmd, ctx.root, env, 600)
        txt = read(trace)
        Path(step.log).write_text(f"$ {' '.join(cmd)}\nrc={rc}\n{o[-2000:]}\n{e[-2000:]}\n\n{txt}")
        if rc == 0 and FSYNC_FILTER not in o + e:
            return "FAIL", f"HARNESS-DEFEKT: Filter '{FSYNC_FILTER}' trifft keinen Benchmark in {bench}"
        status, msg, metrics = evaluate_fsync_trace(rc, txt, e, ctx.args.fsync_min_us)
        step.metrics.update(metrics)
        return status, msg
    return fn
