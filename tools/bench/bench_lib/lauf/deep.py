"""Gruppe deep: Loom, Miri, Sanitizer."""
from __future__ import annotations

import json
import re
import time
from pathlib import Path
from typing import Callable, Optional

from bench_lib import required_features, src_files, testparse, thermal_cooldown
from bench_lib.lauf.basis import (
    Ctx,
    Step,
    _check_mem_avail_before_step,
    _check_run_aborts,
    _invoke_run_proc,
    diagnose,
    dynamic_cargo_env,
    first_errors,
    mem_available_mb,
    put_data,
    read,
    read_from,
    test_features,
    test_targets,
)
from bench_lib.lauf.konstanten import MIRI_MAX_SKIPS
from bench_lib.lauf.pruefungen import uses_fs
from bench_lib.testparse import parse_tests


def make_loom(crate: str) -> Callable:
    def fn(ctx: Ctx, step: Step):
        pkg = ctx.pkgs[crate]
        d = pkg["dir"]
        loom_tests = [t for t in pkg["targets"] if "test" in t["kind"] and t["name"].startswith("loom")]
        lib_models, lib_copies = testparse.loom_models({str(p.relative_to(d)): read(p) for p in src_files(d)})
        lib_has = bool(lib_models)
        # Modelle in Testdateien ausserhalb eines loom*-Ziels laufen nie (z. B. cfg(not(..)) im Sammelziel).
        loom_srcs = {Path(t["src"]).resolve() for t in loom_tests}
        stray, _ = testparse.loom_models({str(p.relative_to(d)): read(p) for p in sorted((d / "tests").rglob("*.rs"))
                                          if p.resolve() not in loom_srcs})
        if not loom_tests and not lib_has and stray:
            return "FAIL", f"Loom-Modelle werden nie ausgefuehrt (kein loom*-Testziel): {stray}"
        if not loom_tests and not lib_has:
            return "SKIPPED", "LUECKE: keine Loom-Modelle (kein tests/loom_*.rs, kein `loom::model` in src); Concurrency nur per Stress/TSan"
        mod = crate.replace("-", "_")
        fakes = [f"{f}: modelliert nachgebaute Typen statt der produktiven" for f in lib_copies]
        for t in loom_tests:
            src = read(Path(t["src"]))
            if not testparse.loom_models({t["name"]: src})[0]:
                fakes.append(f"{t['name']}: heisst Loom-Test, enthaelt aber kein loom::model")
            has_prod = bool(re.search(rf"\b{mod}::|\bcrate::", src))
            if not has_prod:
                fakes.append(f"{t['name']}: importiert keinen Produktionscode ({mod})")
            if re.search(r"\bstruct\s+Mock\w+", src) or (
                not has_prod and re.search(r"\bstruct\s+\w*Model\w*", src)
            ):
                fakes.append(f"{t['name']}: definiert Mock-/Model-Struktur statt echter Typen")
        env = dynamic_cargo_env(ctx)
        # E-44: mvcc/sync schalten auf contextra_loom (--cfg loom kippt tokio, E0432);
        # alle anderen Crates haben noch eigene cfg(loom)-Pfade.
        loom_cfg = testparse.loom_cfg(d)
        env["RUSTFLAGS"] = (env.get("RUSTFLAGS", "") + f" --cfg {loom_cfg}").strip()
        env["CARGO_TARGET_DIR"] = str(ctx.target_dir / "loom")
        env["LOOM_MAX_PREEMPTIONS"] = str(ctx.args.loom_preemptions or ctx.prof["loom_preempt"])
        feats = sorted(required_features(pkg, ("test",)))
        feat = ["--features", ",".join(feats)] if feats else []
        runs = []
        if lib_has:
            runs.append(("lib", ["--lib", "--", "loom"]))
        runs += [(t["name"], ["--test", t["name"]]) for t in loom_tests]  # einzeln: jedes Ziel muss laufen
        n_ok, empty = 0, []
        with open(step.log, "w") as fh:
            for label, args in runs:
                _check_mem_avail_before_step(ctx, step)
                cmd = ["cargo", "test", "--release", "-p", crate, "--locked", "--no-fail-fast"] + feat + args
                fh.write(f"\n##### {label}: LOOM_MAX_PREEMPTIONS={env['LOOM_MAX_PREEMPTIONS']} {' '.join(cmd)}\n")
                fh.flush()
                pos = fh.tell()
                r = _invoke_run_proc(
                    ctx, cmd, ctx.root, env, fh, ctx.prof["loom_to"] * 60,
                    mem_limit_mb=ctx.mem_limit_mb, sample_sensors=True, allow_thermal_pause=True,
                )
                fh.flush()
                step.cpu_user += r.user
                step.cpu_sys += r.sys
                step.rss_mb = max(step.rss_mb, r.rss_mb)
                _check_run_aborts(r, ctx)
                chunk = read_from(Path(step.log), pos)
                tests, bins, _ = parse_tests(chunk)
                ran = sum(b[1] for b in bins)
                n_ok += ran
                if ran == 0:
                    empty.append(label)
                if r.timeout:
                    return "TIMEOUT", f"Zeitlimit {ctx.prof['loom_to']} min ({label}); Modell zu gross/Preemption-Bound senken"
                if r.rc != 0:
                    return "FAIL", (first_errors(chunk) or f"rc={r.rc}") + f" ({n_ok} ok, {label})"
        step.metrics.update(loom_tests=n_ok, attrappen=len(fakes))
        gaps = ([f"nie ausgefuehrte Modelle: {stray}"] if stray else []) + ([f"0 Tests in: {empty}"] if empty else [])
        if gaps:
            return "FAIL", f"LOOM-LUECKE ({n_ok} ok): " + "; ".join(gaps) + (f"; ATTRAPPE: {' | '.join(fakes)}" if fakes else "")
        if fakes:
            return "FAIL", f"ATTRAPPE: {n_ok} Loom-Tests gruen, pruefen aber nicht den Produktionscode: " + " | ".join(fakes)
        return ("FAIL", "Loom-Modelle vorhanden, aber 0 Tests ausgefuehrt (cfg-Name/Filter pruefen)") if n_ok == 0 else ("PASS", f"{n_ok} Loom-Tests ok")
    return fn


# Miri-Partition aus P3: Tests mit diesem Namenspraefix. Hook vorbereitet, Verdrahtung erst nach P3-Bericht.
def make_miri(crate: str, mode: str, test: Optional[str] = None, name_filter: Optional[str] = None) -> Callable:
    """name_filter beschraenkt Miri auf passende Testnamen; None = alle."""
    def fn(ctx: Ctx, step: Step):
        pkg = ctx.pkgs[crate]
        env = dynamic_cargo_env(ctx)
        env["CARGO_TARGET_DIR"] = str(ctx.target_dir / "miri")
        env["PROPTEST_CASES"] = "4"
        fl = ["-Zmiri-strict-provenance"]
        if mode == "sb":
            fl += ["-Zmiri-symbolic-alignment-check", "-Zmiri-backtrace=full"]
        elif mode == "tb":
            fl.append("-Zmiri-tree-borrows")
        elif mode == "seeds":
            fl.append(f"-Zmiri-many-seeds=0..{ctx.prof['seeds']}")
        if uses_fs(pkg["dir"]):
            fl.append("-Zmiri-disable-isolation")
        env["MIRIFLAGS"] = " ".join(fl)
        feats = test_features(pkg)
        feat = ["--features", ",".join(feats)] if feats else []
        tgt = ["--test", test] if test else ["--lib"]
        skips, unsupported, n_ok = [], [], 0
        # Jede Ausnahme startet Miri neu; das Zeitlimit gilt fuer alle Versuche zusammen.
        t_end = time.monotonic() + ctx.prof["miri_to"] * 60 * float(getattr(ctx.args, "timeout_faktor", 1.0))
        with open(step.log, "w") as fh:
            for _attempt in range(MIRI_MAX_SKIPS + 1):
                _check_mem_avail_before_step(ctx, step)
                cmd = ["cargo", f"+{ctx.nightly}", "miri", "test", "-p", crate, "--locked", "--no-fail-fast"] + feat + tgt
                cmd += ["--", "--test-threads=1"] + ([name_filter] if name_filter else []) + [x for s in skips for x in ("--skip", s)]
                fh.write(f"\n$ MIRIFLAGS='{env['MIRIFLAGS']}' {' '.join(cmd)}\n")
                fh.flush()
                pos = fh.tell()
                r = _invoke_run_proc(
                    ctx, cmd, ctx.root, env, fh, max(1, int(t_end - time.monotonic())), mem_limit_mb=ctx.mem_limit_mb,
                    sample_sensors=True, allow_thermal_pause=True,
                )
                fh.flush()
                step.cpu_user += r.user
                step.cpu_sys += r.sys
                step.rss_mb = max(step.rss_mb, r.rss_mb)
                t_end += getattr(r, "thermal_pause_sec", 0.0)
                _check_run_aborts(r, ctx)
                chunk = read_from(Path(step.log), pos)
                tests, bins, open_ = parse_tests(chunk)
                n_ok = sum(b[1] for b in bins)
                if r.timeout:
                    n_done = sum(1 for _b, _t, st in tests if st == "ok")
                    step.metrics.update(miri_ok=n_done, miri_ausgelassen=len(skips))
                    return ("PARTIAL" if n_done else "TIMEOUT"), (
                        f"Zeitlimit {ctx.prof['miri_to']} min, {n_done} Tests ok, {len(skips)} ausgelassen "
                        "(Iterationen per cfg!(miri) kuerzen)")
                if r.mem_exceeded:
                    return "FAIL", f"Speicherlimit {ctx.mem_limit_mb / 1024:.1f} GiB ueberschritten (Peak {r.rss_mb / 1024:.1f} GiB)"
                if r.rc == 0:
                    break
                ub = re.search(r"Undefined Behavior: ([^\n]+)", chunk)
                if ub:
                    return "FAIL", "UB: " + ub.group(1)[:200] + (f" in {open_[1]}" if open_ else "")
                um = re.search(r"unsupported operation: ([^\n]+)", chunk)
                if um and open_ and open_[1] not in skips:
                    skips.append(open_[1])
                    unsupported.append(f"{open_[1]}: {um.group(1)[:90]}")
                    continue
                return "FAIL", (first_errors(chunk) or f"rc={r.rc}") + f" ({n_ok} ok)"
            else:
                return "FAIL", f"mehr als {MIRI_MAX_SKIPS} nicht unterstuetzte Tests; Miri-Abdeckung ungenuegend"
        step.metrics.update(miri_ok=n_ok, miri_ausgelassen=len(skips))
        put_data(ctx.outdir, "miri_exceptions", step.name, unsupported)
        if skips:
            return "PARTIAL", f"{n_ok} ok, {len(skips)} Tests von Miri nicht ausfuehrbar (Luecke): " + " | ".join(unsupported)[:600]
        return ("SKIPPED", "LUECKE: 0 Tests ausgefuehrt") if n_ok == 0 else ("PASS", f"{n_ok} Tests ok unter Miri ({mode})")
    return fn


def make_san(crate: str, kind: str) -> Callable:
    def fn(ctx: Ctx, step: Step):
        pkg = ctx.pkgs[crate]
        san = "address" if kind == "asan" else "thread"
        cap = 1 if (ctx.profile_name in ("laptop", "eco", "smoke") and mem_available_mb() < 5120) else 2
        env = dynamic_cargo_env(ctx, max_cap=cap)
        env["CARGO_INCREMENTAL"] = "0"
        env["RUSTFLAGS"] = (env.get("RUSTFLAGS", "") + f" -Zsanitizer={san}").strip()
        env["CARGO_TARGET_DIR"] = str(ctx.target_dir / kind)
        if kind == "asan":
            env["ASAN_OPTIONS"] = (
                "detect_stack_use_after_return=1:quarantine_size_mb=16:detect_leaks=1"
            )
        else:
            env["TSAN_OPTIONS"] = "halt_on_error=0:second_deadlock_stack=1"
        feats = test_features(pkg)
        feat = ["--features", ",".join(feats)] if feats else []
        targets: list[tuple[str, list[str]]] = []
        for t in pkg["targets"]:
            k = t["kind"]
            if "lib" in k or "rlib" in k or "proc-macro" in k:
                targets.append(("lib", ["--lib"]))
            elif "bin" in k:
                targets.append((f"bin:{t['name']}", ["--bin", t["name"]]))
            elif "test" in k:
                targets.append((f"test:{t['name']}", ["--test", t["name"]]))
        if not targets:
            return "INFO", "keine Tests"
        to = ctx.prof["san_to"] * 60
        t_threads = ["--test-threads=2"] if ctx.profile_name in ("laptop", "eco", "smoke") else []
        prog_name = re.sub(r"[^A-Za-z0-9_.-]", "_", step.name)
        prog_file = ctx.outdir / "data" / f"san_progress__{prog_name}.json"
        completed: dict[str, int] = {}
        resuming = (bool(getattr(ctx.args, "resume", None)) or step.retrying) and prog_file.is_file()
        if resuming:
            try:
                completed = {str(k): int(v) for k, v in (json.loads(prog_file.read_text(encoding="utf-8")).get("passed") or {}).items()}
            except (OSError, ValueError, TypeError):
                completed = {}
        n_total = sum(completed.values())
        hits: list[str] = []
        fail_msg = ""
        timed_out = mem_hit = False
        log_mode = "a" if (resuming and Path(step.log).is_file()) else "w"
        with open(step.log, log_mode) as fh:
            if len(completed) < len(targets):
                _check_mem_avail_before_step(ctx, step)
                build_cmd = ["cargo", f"+{ctx.nightly}", "test", "-p", crate, "--locked", "--no-fail-fast",
                             "--target", ctx.host_triple(), "-Zbuild-std", "--no-run"] + feat + test_targets(pkg, set())
                fh.write(f"\n$ RUSTFLAGS='{env['RUSTFLAGS']}' {' '.join(build_cmd)}\n")
                fh.flush()
                pos = fh.tell()
                rb = _invoke_run_proc(
                    ctx, build_cmd, ctx.root, env, fh, to, mem_limit_mb=ctx.mem_limit_mb,
                    sample_sensors=True, allow_thermal_pause=True,
                )
                fh.flush()
                step.cpu_user += rb.user
                step.cpu_sys += rb.sys
                step.rss_mb = max(step.rss_mb, rb.rss_mb)
                _check_run_aborts(rb, ctx)
                if rb.timeout:
                    return "TIMEOUT", f"Build-Zeitlimit {ctx.prof['san_to']} min"
                if rb.mem_exceeded:
                    return "FAIL", f"Build-Speicherlimit {ctx.mem_limit_mb / 1024:.1f} GiB ueberschritten"
                if rb.rc != 0:
                    btxt = read_from(Path(step.log), pos)
                    return "FAIL", (first_errors(btxt) or f"Build rc={rb.rc}") + " " + diagnose(btxt, rb.rc)
            for idx_t, (label, targs) in enumerate(targets):
                if label in completed:
                    continue
                _check_mem_avail_before_step(ctx, step)
                if idx_t > 0 and ctx.fine_grained and not getattr(ctx.args, "no_cooldown", False):
                    thermal_cooldown(getattr(ctx.args, "cool_target_c", 82.0), 25.0)
                cmd = ["cargo", f"+{ctx.nightly}", "test", "-p", crate, "--locked", "--no-fail-fast",
                       "--target", ctx.host_triple(), "-Zbuild-std"] + feat + targs + (["--"] + t_threads if t_threads else [])
                fh.write(f"\n##### {label}: {' '.join(cmd)}\n")
                fh.flush()
                pos = fh.tell()
                r = _invoke_run_proc(
                    ctx, cmd, ctx.root, env, fh, to, mem_limit_mb=ctx.mem_limit_mb,
                    sample_sensors=True, allow_thermal_pause=True,
                )
                fh.flush()
                step.cpu_user += r.user
                step.cpu_sys += r.sys
                step.rss_mb = max(step.rss_mb, r.rss_mb)
                _check_run_aborts(r, ctx)
                chunk = read_from(Path(step.log), pos)
                hit = re.search(r"(ERROR: AddressSanitizer[^\n]*|WARNING: ThreadSanitizer[^\n]*|SUMMARY: (?:Address|Thread)Sanitizer[^\n]*)", chunk)
                _, bins, _ = parse_tests(chunk)
                n_ran = sum(b[1] for b in bins)
                if hit:
                    hits.append(f"{label}: {hit.group(1)[:180]}")
                    break
                if r.timeout:
                    timed_out = True
                    fail_msg = f"{label}: Zeitlimit {ctx.prof['san_to']} min"
                    break
                if r.mem_exceeded:
                    mem_hit = True
                    fail_msg = f"{label}: Speicherlimit {ctx.mem_limit_mb / 1024:.1f} GiB ueberschritten"
                    break
                if r.rc != 0:
                    fail_msg = f"{label}: " + (first_errors(chunk) or f"rc={r.rc}") + f" ({n_ran} ok) " + diagnose(chunk, r.rc)
                    break
                n_total += n_ran
                completed[label] = n_ran
                put_data(ctx.outdir, "san_progress", step.name, {"passed": completed})
                cb = getattr(ctx, "save_progress_cb", None)
                if cb:
                    try:
                        cb()
                    except Exception:
                        pass
        step.metrics.update(san_tests=n_total, san_targets_done=len(completed), san_targets_total=len(targets))
        if hits:
            return "FAIL", f"Sanitizer-Fund: {hits[0]}"
        if timed_out:
            return ("PARTIAL" if n_total else "TIMEOUT"), fail_msg
        if mem_hit or fail_msg:
            return "FAIL", fail_msg
        return ("SKIPPED", "LUECKE: 0 Tests ausgefuehrt") if n_total == 0 else ("PASS", f"{n_total} Tests ohne {san.capitalize()}Sanitizer-Fund ({len(targets)} Ziele)")
    return fn
