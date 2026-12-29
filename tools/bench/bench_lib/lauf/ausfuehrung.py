"""Ausfuehrung eines Schritts: Gueltigkeit, Telemetrie, Abbrueche, Wiederholung."""
from __future__ import annotations

import re
import shutil
import time
import traceback
from pathlib import Path
from typing import Optional

from bench_lib import TelemetryWindow, fsync_is_effective, fsync_probe, grade_quality, thermal_cooldown, wrap_command
from bench_lib.lauf.auswertung import apply_post, noisy_fraction
from bench_lib.lauf.basis import (
    Ctx,
    RUN_ABORTS,
    Step,
    _LowMemoryAbort,
    _SwapThrashAbort,
    _ThermalAbort,
    _check_mem_avail_before_step,
    diagnose,
    dynamic_cargo_env,
    first_errors,
    free_gb,
    read,
    read_from,
    run_proc,
    swap_used_mb,
    wait_quiet,
)
from bench_lib.lauf.benchziele import ohne_metrik
from bench_lib.lauf.konstanten import (
    DURABILITY_CRATES,
    MEASURING_HARNESS,
    NO_DISK_HARNESS,
    THERMAL_COOL_MAX_SEC,
    THERMAL_RETRIES,
)


_KEIN_NETZ = re.compile(r"Could not resolve host|error sending request|Network is unreachable|"
                        r"Temporary failure in name resolution|failed to prepare fetch")


def nicht_messbar(name: str, rc: Optional[int], text: str) -> Optional[tuple]:
    """deny/audit ohne Advisory-Datenbank haben nichts geprueft: Luecke (SKIPPED), nie PASS."""
    if name not in ("deny", "audit") or not rc or not _KEIN_NETZ.search(text):
        return None
    if not re.search(r"(?:failed to|couldn't) fetch advisory database", text):
        return None
    return "SKIPPED", "LUECKE: nicht messbar, Advisory-Datenbank nicht abrufbar (kein Netz)"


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
    if step.status == "FAIL" and (luecke := nicht_messbar(step.name, step.rc, text)):
        step.status, step.detail = luecke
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
