"""Gruppe check: unsafe-Inventar, Clippy, Zero-Panic, Panic-Flaeche."""
from __future__ import annotations

import json
import re
from pathlib import Path

from bench_lib import (
    mask_rust_noise,
    panic_surface,
    src_files,
    testparse,
    thermal_cooldown,
    unsafe_count,
    write_csv_atomic,
)
from bench_lib.lauf.basis import (
    Ctx,
    Step,
    _check_mem_avail_before_step,
    _check_run_aborts,
    _invoke_run_proc,
    dynamic_cargo_env,
    first_errors,
    put_data,
    read,
    read_from,
    selected_crates,
    short,
    test_features,
)
from bench_lib.lauf.konstanten import UNSAFE_ISLANDS


def audit_unsafe_crate(pkgdir: Path, crate_name: str) -> dict:
    """Prueft Produktions- und Test-unsafe, `// SAFETY:`-Nachweise und `#![forbid(unsafe_code)]`."""
    forbid_pat = re.compile(r"#!\[(?:deny|forbid)\(unsafe_code\)\]")
    unsafe_pat = re.compile(r"\bunsafe(?:\s*\{|\s+(?:fn|trait|impl)\b)")
    root_forbid = False
    for cand in (pkgdir / "src" / "lib.rs", pkgdir / "src" / "main.rs"):
        if cand.is_file() and forbid_pat.search(read(cand)):
            root_forbid = True
            break
    prod_count = 0
    prod_missing_safety = []
    for path, txt in testparse.production_sources(pkgdir):
        raw_lines = read(path).splitlines()
        clean_lines = mask_rust_noise(txt).splitlines()
        for idx, cl in enumerate(clean_lines):
            hits = unsafe_pat.findall(cl)
            if not hits:
                continue
            prod_count += len(hits)
            start_back = max(0, idx - 5)
            window = "\n".join(raw_lines[start_back:idx + 1])
            if not ("// SAFETY:" in window or "/// # Safety" in window or "/// # Invariant" in window):
                prod_missing_safety.append(f"{path.name}:{idx + 1}")
    test_count = 0
    for sub in ("src", "tests"):
        d = pkgdir / sub
        if not d.is_dir():
            continue
        for f in sorted(d.rglob("*.rs")):
            clean = mask_rust_noise(read(f))
            test_count += len(unsafe_pat.findall(clean))
    test_only = max(0, test_count - prod_count)
    return {
        "crate": crate_name,
        "short": short(crate_name),
        "is_allowed_island": crate_name in UNSAFE_ISLANDS,
        "root_forbid_unsafe": root_forbid,
        "prod_unsafe": prod_count,
        "test_unsafe": test_only,
        "missing_safety": prod_missing_safety,
    }


def uses_fs(pkgdir: Path) -> bool:
    pat = re.compile(r"std::fs|tempfile|OpenOptions|File::(?:open|create)|temp_dir\(")
    return any(pat.search(read(f)) for f in src_files(pkgdir))


def step_unsafe_inventory(ctx: Ctx, step: Step):
    rows = {short(c): unsafe_count(p["dir"]) for c, p in sorted(ctx.pkgs.items())}
    audits = {short(c): audit_unsafe_crate(p["dir"], c) for c, p in sorted(ctx.pkgs.items())}
    put_data(ctx.outdir, "unsafe", "unsafe_inventar", rows)
    put_data(ctx.outdir, "unsafe_audit", "unsafe_audit", audits)
    step.metrics.update({f"unsafe_{k}": v for k, v in rows.items() if v})
    tot = {k: v for k, v in rows.items() if v}
    violations = [a["short"] for a in audits.values() if not a["is_allowed_island"] and a["prod_unsafe"] > 0]
    Path(step.log).write_text(json.dumps({"counts": rows, "audit": audits, "island_violations": violations}, indent=1))
    summary = ", ".join(f"{k}={v}" for k, v in sorted(tot.items(), key=lambda kv: -kv[1]))
    if violations:
        return "FAIL", f"UNSAFE-INSEL VERLETZT in {violations} (nur {sorted(UNSAFE_ISLANDS)} erlaubt): {summary}"
    return "PASS", f"{sum(tot.values())} unsafe in {len(tot)} Crates (nur Inseln; Miri/ASan-Status siehe Abdeckungsmatrix): {summary}"


def step_clippy_per_crate(ctx: Ctx, step: Step):
    """Lintet jedes ausgewaehlte Crate isoliert (--no-deps), mit Resume & Sofortsicherung."""
    crates = selected_crates(ctx)
    prog_file = ctx.outdir / "data" / "clippy_progress.json"
    prev_rows: dict[str, list] = {}
    if getattr(ctx.args, "resume", None) and prog_file.is_file():
        try:
            for r_row in json.loads(prog_file.read_text(encoding="utf-8")).get("rows") or []:
                if isinstance(r_row, list) and len(r_row) >= 5 and r_row[1] == "PASS":
                    prev_rows[str(r_row[0])] = r_row
        except (OSError, ValueError):
            prev_rows = {}
    bad_crates, ok_crates, clippy_rows = [], [], []
    log_mode = "a" if (prev_rows and Path(step.log).is_file()) else "w"
    with open(step.log, log_mode) as fh:
        for idx_c, c in enumerate(crates):
            sc = short(c)
            if sc in prev_rows:
                ok_crates.append(sc)
                clippy_rows.append(prev_rows[sc])
                ctx.clippy_rows = clippy_rows
                continue
            _check_mem_avail_before_step(ctx, step)
            if idx_c > 0 and ctx.fine_grained and not getattr(ctx.args, "no_cooldown", False):
                thermal_cooldown(getattr(ctx.args, "cool_target_c", 82.0), 20.0)
            feats = test_features(ctx.pkgs[c])
            cmd = (["cargo", "clippy", "-p", c, "--no-deps", "--all-targets", "--locked"]
                   + (["--features", ",".join(feats)] if feats else []) + ["--", "-D", "warnings"])
            fh.write(f"\n$ {' '.join(cmd)}\n")
            fh.flush()
            pos = fh.tell()
            r = _invoke_run_proc(
                ctx, cmd, ctx.root, dynamic_cargo_env(ctx), fh, 1800,
                sample_sensors=True, allow_thermal_pause=True,
            )
            fh.flush()
            step.cpu_user += r.user
            step.cpu_sys += r.sys
            step.rss_mb = max(step.rss_mb, r.rss_mb)
            _check_run_aborts(r, ctx)
            chunk = read_from(Path(step.log), pos)
            errs = len(re.findall(r"^error(?:\[\w+\])?:", chunk, re.M))
            st = "PASS" if r.rc == 0 else "FAIL"
            if r.rc == 0:
                ok_crates.append(sc)
            else:
                bad_crates.append(f"{sc}({errs or r.rc})")
            clippy_rows.append([sc, st, errs, round(r.wall, 1), first_errors(chunk) if r.rc != 0 else "ok"])
            ctx.clippy_rows = clippy_rows
            put_data(ctx.outdir, "clippy_progress", "clippy", {"rows": clippy_rows})
            write_csv_atomic(ctx.outdir / "clippy_by_crate.csv", ["crate", "status", "fehler", "sekunden", "detail"], clippy_rows, root=ctx.root)
            cb = getattr(ctx, "save_progress_cb", None)
            if cb:
                try:
                    cb()
                except Exception:
                    pass
    if bad_crates:
        return "FAIL", f"{len(ok_crates)}/{len(crates)} Crates gruen; rot: {', '.join(bad_crates[:10])}"
    return "PASS", f"alle {len(ok_crates)} Crates ohne Clippy-Fehler (--no-deps)"


ZERO_PANIC_LINTS = tuple(f"clippy::{n}" for n in (
    "unwrap_used", "expect_used", "panic", "indexing_slicing", "todo", "unimplemented", "unreachable",
    "await_holding_lock", "await_holding_refcell_ref", "string_slice"))


def step_zero_panic_per_crate(ctx: Ctx, step: Step):
    """Prueft Zero-Panic-Gate (SPEC R-1, -F verbietet #[allow]) je Crate isoliert, mit Resume & CSV."""
    crates = selected_crates(ctx)
    prog_file = ctx.outdir / "data" / "zero_panic_progress.json"
    prev_rows: dict[str, list] = {}
    if getattr(ctx.args, "resume", None) and prog_file.is_file():
        try:
            for r_row in json.loads(prog_file.read_text(encoding="utf-8")).get("rows") or []:
                if isinstance(r_row, list) and len(r_row) >= 5 and r_row[1] == "PASS":
                    prev_rows[str(r_row[0])] = r_row
        except (OSError, ValueError):
            prev_rows = {}
    bad_crates, ok_crates, zp_rows = [], [], []
    log_mode = "a" if (prev_rows and Path(step.log).is_file()) else "w"
    with open(step.log, log_mode) as fh:
        for idx_c, c in enumerate(crates):
            if not any("lib" in t["kind"] or "bin" in t["kind"] or "rlib" in t["kind"]
                       for t in ctx.pkgs[c]["targets"]):
                continue
            sc = short(c)
            if sc in prev_rows:
                ok_crates.append(sc)
                zp_rows.append(prev_rows[sc])
                continue
            _check_mem_avail_before_step(ctx, step)
            if idx_c > 0 and ctx.fine_grained and not getattr(ctx.args, "no_cooldown", False):
                thermal_cooldown(getattr(ctx.args, "cool_target_c", 82.0), 20.0)
            cmd = ["cargo", "clippy", "-p", c, "--lib", "--bins", "--locked", "-q", "--"]
            cmd += [a for lint in ZERO_PANIC_LINTS for a in ("-F", lint)]
            fh.write(f"\n$ {' '.join(cmd)}\n")
            fh.flush()
            pos = fh.tell()
            r = _invoke_run_proc(
                ctx, cmd, ctx.root, dynamic_cargo_env(ctx), fh, 1800,
                sample_sensors=True, allow_thermal_pause=True,
            )
            fh.flush()
            step.cpu_user += r.user
            step.cpu_sys += r.sys
            step.rss_mb = max(step.rss_mb, r.rss_mb)
            _check_run_aborts(r, ctx)
            chunk = read_from(Path(step.log), pos)
            errs = len(re.findall(r"^error(?:\[\w+\])?:", chunk, re.M))
            if r.rc == 0:
                ok_crates.append(sc)
                zp_rows.append([sc, "PASS", 0, round(r.wall, 1), "ok"])
            else:
                bad_crates.append(f"{sc}({first_errors(chunk) or r.rc})")
                zp_rows.append([sc, "FAIL", errs, round(r.wall, 1), first_errors(chunk) or f"rc={r.rc}"])
            put_data(ctx.outdir, "zero_panic_progress", "zero_panic", {"rows": zp_rows})
            write_csv_atomic(ctx.outdir / "zero_panic_by_crate.csv", ["crate", "status", "fehler", "sekunden", "detail"], zp_rows, root=ctx.root)
            cb = getattr(ctx, "save_progress_cb", None)
            if cb:
                try:
                    cb()
                except Exception:
                    pass
    if bad_crates:
        return "FAIL", f"{len(ok_crates)} Crates gruen; rot: {', '.join(bad_crates[:6])}"
    return "PASS", f"Zero-Panic-Gate fuer alle {len(ok_crates)} Crates gruen"


def step_panic_surface(ctx: Ctx, step: Step):
    rows = {short(c): panic_surface(p["dir"]) for c, p in sorted(ctx.pkgs.items())}
    put_data(ctx.outdir, "panic", "panic_flaeche", rows)
    Path(step.log).write_text(json.dumps(rows, indent=1))
    tot = {k: sum(v.values()) for k, v in rows.items() if sum(v.values())}
    step.metrics.update({f"panic_{k}": v for k, v in tot.items()})
    return "PASS", f"{sum(tot.values())} unwrap/expect/panic!/todo im Produktionscode (Slice-Indexierung: siehe clippy): " + \
        ", ".join(f"{k}={v}" for k, v in sorted(tot.items(), key=lambda kv: -kv[1])[:8])
