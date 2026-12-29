"""Tests im Release-Modus je Crate mit Flake-, Hang- und Crash-Erkennung."""
from __future__ import annotations

import json
import re
import shutil
from collections import defaultdict
from pathlib import Path
from typing import Callable, Optional

from bench_lib import (
    E2E_BIN_CMD,
    E2E_CRATE,
    compute_safe_build_jobs,
    e2e_bin_path,
    required_features,
    testparse,
    thermal_cooldown,
)
from bench_lib.lauf.basis import (
    Ctx,
    Step,
    _check_run_aborts,
    _invoke_run_proc,
    diagnose,
    dynamic_cargo_env,
    first_errors,
    mem_available_mb,
    put_data,
    read_from,
    run_proc,
    short,
    test_features,
    test_targets,
    wait_quiet,
)
from bench_lib.lauf.konstanten import BUILD_TIMEOUT, CORE_STRESS, EXKLUSIVE_TESTS, TEST_TIMEOUT
from bench_lib.testparse import RUNNING, parse_failures, parse_tests


def stress_isolation_env(ctx: Ctx, env: dict, fast_build: bool) -> dict:
    """LTO=off nur in einem eigenen Target-Verzeichnis: die Harness-Binaries bleiben LTO-Builds."""
    if fast_build:
        env["CARGO_PROFILE_RELEASE_LTO"] = "off"
        env["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"] = "4"
        env["CARGO_TARGET_DIR"] = str(ctx.target_dir / "stress-fast")
    return env


def ohne_exklusive(crate: str, use_nextest: bool) -> list:
    """Argumente, mit denen der `ign`-Lauf die getrennt laufenden Tests auslaesst."""
    names = EXKLUSIVE_TESTS.get(short(crate), ())
    if not names:
        return []
    if use_nextest:
        return ["-E", "not (" + " | ".join(f"test(/(^|::){n}$/)" for n in names) + ")"]
    return [a for n in names for a in ("--skip", n)]


def exklusiv_lauf(ctx: Ctx, step: Step, s_env: dict, fh, crate: str, args: list) -> tuple:
    """`EXKLUSIVE_TESTS` einzeln: erst abkuehlen und auf Ruhe warten; Wanduhr-Tests ohne SIGSTOP-Pause.

    Liefert (Tests, Fehlermeldungen, sauber, Luecken)."""
    tests, messages, sauber, luecken = [], {}, True, []
    for name, pause in EXKLUSIVE_TESTS[short(crate)].items():
        thermal_cooldown(ctx.args.cool_target_c, 0.0 if ctx.smoke else ctx.args.cool_wait_sec)
        wait_quiet(ctx, 0 if ctx.smoke else ctx.args.quiet_wait_min)
        cmd = ["cargo", "test", "--release", "-p", crate, "--locked", "--no-fail-fast"] + args
        cmd += ["--", "--ignored", "--test-threads=1", name]
        fh.write(f"\n##### ign (exklusiv): {' '.join(cmd)}\n")
        fh.flush()
        pos = fh.tell()
        r = _invoke_run_proc(
            ctx, cmd, ctx.root, s_env, fh, int(TEST_TIMEOUT * ctx.args.timeout_faktor),
            mem_limit_mb=ctx.mem_limit_mb, sample_sensors=True, allow_thermal_pause=pause,
        )
        fh.flush()
        step.cpu_user += r.user
        step.cpu_sys += r.sys
        step.rss_mb = max(step.rss_mb, r.rss_mb)
        _check_run_aborts(r, ctx)
        chunk = read_from(Path(step.log), pos)
        neu = parse_tests(chunk)[0]
        tests += neu
        messages.update(parse_failures(chunk))
        sauber = sauber and r.rc == 0 and not r.timeout and not r.mem_exceeded
        if r.timeout or r.mem_exceeded or (r.rc != 0 and not any(s == "FAILED" for _, _, s in neu)):
            luecken.append(f"ign (exklusiv) {name}: kein Ergebnis (rc={r.rc}, Zeitgrenze={r.timeout})")
    return tests, messages, sauber, luecken


def make_stress(crate: str) -> Callable:
    def fn(ctx: Ctx, step: Step):
        pkg = ctx.pkgs[crate]
        req = required_features(pkg)
        unresolved = sorted(f for f in req if "/" not in f and not f.startswith("dep:") and f not in pkg["features"])
        feats = test_features(pkg)

        s_env = dict(ctx.env)
        if not getattr(ctx.args, "jobs", None):
            s_env["CARGO_BUILD_JOBS"] = str(compute_safe_build_jobs(ctx.ncpu, mem_available_mb() / 1024.0))
        fast_build_arg = getattr(ctx.args, "stress_fast_build", None)
        fast_build = bool(ctx.prof.get("stress_fast_build", False)) if fast_build_arg is None else bool(fast_build_arg)
        # Nur fuer Stress-Testkompilierung: verhindert 3600s-Link-Timeouts bei kleinem RAM
        stress_isolation_env(ctx, s_env, fast_build)

        runner_pref = getattr(ctx.args, "stress_runner", "auto")
        has_nextest = shutil.which("cargo-nextest", path=s_env.get("PATH")) is not None
        use_nextest = (runner_pref == "nextest") or (runner_pref == "auto" and has_nextest)

        base = ["cargo", "test", "--release", "-p", crate, "--locked", "--no-fail-fast"]
        feat_args = ["--features", ",".join(feats)] if feats else []
        excluded: set = set()
        feature_fallback_fail = False
        ursache = ""
        known = testparse.known_red_tests(pkg["dir"])
        acc = defaultdict(list)
        fail_msgs: dict = {}
        hangs, timeouts, bins_all, rc_bad = [], 0, [], 0
        executed, run_clean = [], {}
        incomplete: list = []
        with open(step.log, "w") as fh:
            # 0) e2e braucht das Release-Binary des aktuellen Stands; ohne frischen Build kein Testlauf
            if crate == E2E_CRATE:
                fh.write(f"\n$ {' '.join(E2E_BIN_CMD)}\n")
                fh.flush()
                rb = run_proc(E2E_BIN_CMD, ctx.root, s_env, fh, int(TEST_TIMEOUT * ctx.args.timeout_faktor))
                if rb.timeout or rb.rc != 0:
                    return ("TIMEOUT" if rb.timeout else "FAIL"), f"Build des Binaries contextra fehlgeschlagen (rc={rb.rc}); e2e nicht ausgefuehrt"
                s_env["CONTEXTRA_BIN"] = str(e2e_bin_path(Path(s_env.get("CARGO_TARGET_DIR", ctx.target_dir))))
            # 1) Kompilierung mit Isolierung kaputter Test-Ziele und Feature-Fallback
            build_timeout = int(BUILD_TIMEOUT * ctx.args.timeout_faktor)
            for _ in range(8):
                sel = test_targets(pkg, excluded)
                if not sel:
                    return "SKIPPED", "LUECKE: keine Testziele (oder alle nicht kompilierbar)"
                cmd_build = base + feat_args + ["--no-run"] + sel
                fh.write(f"\n$ {' '.join(cmd_build)}\n")
                fh.flush()
                pos = fh.tell()
                r = run_proc(cmd_build, ctx.root, s_env, fh, build_timeout)
                step.cpu_user += r.user
                step.cpu_sys += r.sys
                step.rss_mb = max(step.rss_mb, r.rss_mb)
                if r.rc == 0:
                    break
                fh.flush()
                chunk = read_from(Path(step.log), pos)
                bad = set(re.findall(r'could not compile `[^`]+` \(test "([^"]+)"\)', chunk))
                if not bad and feat_args and "could not compile" in chunk:
                    # FB-16: Nur als Feature-Defekt zurückfallen, wenn ein optionales Feature
                    # nicht selbst wegen eines fehlgeschlagenen Abhängigkeits-Builds scheiterte.
                    if "error[E" in chunk or "required-features" in chunk:
                        return "FAIL", "Build der Tests fehlgeschlagen: " + (first_errors(chunk) or "unbekannt") + \
                            (f" | {diagnose(chunk, r.rc)}" if diagnose(chunk, r.rc) else "")
                    feature_fallback_fail = True
                    ursache = first_errors(chunk) or "unbekannt"
                    fh.write("\n# FEATURE_BUILD_FAIL: Fallback auf Default-Features fuer Stresslauf\n")
                    fh.flush()
                    feat_args = []
                    excluded |= {t["name"] for t in pkg["targets"] if "test" in t["kind"] and t.get("req")}
                    continue
                if r.timeout or not (bad - excluded):
                    grund = (first_errors(chunk) or (f"Zeitgrenze {build_timeout} s ueberschritten" if r.timeout
                                                     else "unbekannt")) + \
                        (f" | {diagnose(chunk, r.rc)}" if diagnose(chunk, r.rc) else "")
                    if ursache:
                        grund = f"{ursache} (Rueckfall auf Default-Features ebenfalls rot, siehe Log)"
                    return "FAIL", "Build der Tests fehlgeschlagen: " + grund
                excluded |= bad

            runs = ctx.prof["stress_runs"]
            if crate.removeprefix("contextra-") in CORE_STRESS and not ctx.smoke:
                runs = max(runs, ctx.args.core_stress_runs or ctx.prof["core_stress_runs"])
            if ctx.args.stress_runs:
                runs = ctx.args.stress_runs
            t2n_threads = ctx.prof.get("stress_max_threads") or (2 * ctx.ncpu)
            modes = [("par", []), ("t1", ["--test-threads=1"]), ("t2n", [f"--test-threads={t2n_threads}"])]
            variants = [(f"{modes[i % 3][0]}#{i + 1}", modes[i % 3][1]) for i in range(runs)]
            if ctx.prof["ignored"] or ctx.args.include_ignored:
                variants.append(("ign", ["--include-ignored", "--test-threads=1"]))
            labels_main = [v[0] for v in variants if v[0] != "ign"]

            for label, margs in variants:
                if use_nextest:
                    cmd = ["cargo", "nextest", "run", "--release", "-p", crate, "--locked", "--no-fail-fast", "--retries", "0",
                           "--color", "never", "--status-level", "pass", "--no-tests", "pass"] + feat_args + test_targets(pkg, excluded)
                    if label == "ign":
                        cmd += ["--run-ignored", "all", "--test-threads", "1"] + ohne_exklusive(crate, True)
                    elif label.startswith("t1#"):
                        cmd += ["--test-threads", "1"]
                    elif label.startswith("t2n#"):
                        cmd += ["--test-threads", str(t2n_threads)]
                else:
                    cmd = base + feat_args + test_targets(pkg, excluded) + ["--"] + margs
                    if label == "ign":
                        cmd += ohne_exklusive(crate, False)
                fh.write(f"\n##### {label}: {' '.join(cmd)}\n")
                fh.flush()
                pos = fh.tell()
                r = _invoke_run_proc(
                    ctx,
                    cmd,
                    ctx.root,
                    s_env,
                    fh,
                    int(TEST_TIMEOUT * ctx.args.timeout_faktor),
                    mem_limit_mb=ctx.mem_limit_mb,
                    allow_thermal_pause=True,
                )
                fh.flush()
                step.cpu_user += r.user
                step.cpu_sys += r.sys
                step.rss_mb = max(step.rss_mb, r.rss_mb)
                _check_run_aborts(r, ctx)
                chunk = read_from(Path(step.log), pos)
                if use_nextest:
                    nx = testparse.parse_nextest(chunk)
                    tests, bins, open_ = nx["tests"], nx["binaries"], None
                    messages = nx["messages"]
                    for b_to, t_to in nx.get("timeouts", []):
                        timeouts += 1
                        hangs.append(f"{label}: TIMEOUT {b_to}::{t_to}")
                    for b_ab, t_ab, st_ab in nx.get("aborts", []):
                        hangs.append(f"{label}: {st_ab} {b_ab}::{t_ab}")
                    if nx["planned"] is None:
                        if r.rc != 0:
                            incomplete.append(f"{label}: kein Testlauf (rc={r.rc})")
                    elif len(tests) < nx["planned"]:
                        incomplete.append(f"{label}: nur {len(tests)} von {nx['planned']} Tests mit Ergebnis")
                else:
                    tests, bins, open_ = parse_tests(chunk)
                    messages = parse_failures(chunk)
                    if not tests and r.rc != 0:
                        incomplete.append(f"{label}: kein Testergebnis erkannt (rc={r.rc})")
                ex_tests, ex_clean = [], True
                if label == "ign" and EXKLUSIVE_TESTS.get(short(crate)):
                    ex_tests, ex_msgs, ex_clean, luecken = exklusiv_lauf(
                        ctx, step, s_env, fh, crate, feat_args + test_targets(pkg, excluded))
                    messages = {**messages, **ex_msgs}
                    incomplete += luecken
                for b, t, s in tests + ex_tests:
                    acc[(b, t)].append((label, s))
                for t, msg in messages.items():
                    fail_msgs.setdefault(t, f"{label}: {msg}")
                bins_all += [(label,) + b for b in bins]
                executed.append(label)
                excused = only_known_red(r, tests, bins, chunk, known, nx if use_nextest else None)
                run_clean[label] = ex_clean and (excused or (r.rc == 0 and not r.timeout and not r.mem_exceeded))
                if r.mem_exceeded:
                    hangs.append(f"{label}: Speicherlimit {ctx.mem_limit_mb / 1024:.1f} GiB ueberschritten "
                                 f"(Peak {r.rss_mb / 1024:.1f} GiB)")
                elif r.timeout:
                    timeouts += 1
                    hangs.append(f"{label}: " + (f"{open_[0]}::{open_[1]}" if open_ else "unbekannter Test"))
                elif r.rc != 0 and not excused:
                    rc_bad += 1
                    if r.rc is not None and r.rc < 0:
                        hangs.append(f"{label}: ABSTURZ durch Signal {-r.rc}" + (f" in {open_[0]}::{open_[1]}" if open_ else ""))
            # nextest fuehrt keine Doctests aus: einmal separat, sonst bleiben sie ungemessen
            if use_nextest and any("lib" in t["kind"] or "rlib" in t["kind"] for t in pkg["targets"]):
                cmd = ["cargo", "test", "--release", "-p", crate, "--locked", "--no-fail-fast", "--doc"] + feat_args
                fh.write(f"\n##### doc: {' '.join(cmd)}\n")
                fh.flush()
                pos = fh.tell()
                r = _invoke_run_proc(
                    ctx,
                    cmd,
                    ctx.root,
                    s_env,
                    fh,
                    int(TEST_TIMEOUT * ctx.args.timeout_faktor),
                    mem_limit_mb=ctx.mem_limit_mb,
                    allow_thermal_pause=True,
                )
                fh.flush()
                _check_run_aborts(r, ctx)
                tests, bins, _ = parse_tests(read_from(Path(step.log), pos))
                for b, t, s in tests:
                    acc[("doc", t)].extend((l, s) for l in labels_main)
                if r.rc != 0:
                    rc_bad += 1
                    incomplete.append(f"doc: Doctests rot (rc={r.rc})")
        for key, res in acc.items():
            present = {l for l, _ in res}
            for l in executed:
                if l not in present and not run_clean.get(l, True):
                    res.append((l, "MISSING"))
        rows, flaky, red, absicht = [], 0, 0, []
        for (b, t), res in sorted(acc.items()):
            msg = fail_msgs.get(t.split("::")[-1], "") or fail_msgs.get(t, "")
            kind = testparse.classify_runs(res, labels_main, t.split("::")[-1] in known)
            if kind:
                flaky += kind == "flaky"
                red += kind == "rot"
                if kind == "absicht-rot":
                    absicht.append(t)
                rows.append([crate, b, t, ";".join(f"{l}:{s}" for l, s in res), kind, msg])
        rows += [[crate, "", "", h, "hang", ""] for h in hangs]
        rows += [[crate, "", "", i, "unvollstaendig", ""] for i in incomplete]
        put_data(ctx.outdir, "flake", step.name, rows)
        put_data(ctx.outdir, "tests", step.name, [[crate, b, t, ";".join(f"{l}:{s}" for l, s in res)]
                                                  for (b, t), res in sorted(acc.items())])
        put_data(ctx.outdir, "testbins", step.name, [[crate] + list(b) for b in bins_all])
        step.metrics.update(tests=len(acc), rot=red, flaky=flaky, hangs=len(hangs), timeouts=timeouts,
                            laeufe=len(executed), ausgeschlossene_ziele=",".join(sorted(excluded)),
                            feature_build_fail=int(feature_fallback_fail), unvollstaendig=len(incomplete),
                            absicht_rot=len(absicht))
        detail = (f"{len(acc)} Tests, {red} rot, {flaky} flaky, {len(hangs)} Hang/Timeout/Crash, {len(executed)} Laeufe"
                  + (f" [{ 'nextest' if use_nextest else 'cargo' }{' +fast-build' if fast_build else ''}]")
                  + (", FEATURE_BUILD_FAIL (Fallback lief)" if feature_fallback_fail else "")
                  + (f", nicht kompilierbare Ziele: {sorted(excluded)}" if excluded else "")
                  + (f", Features {feats}" if feat_args and feats else "")
                  + (f", FEATURE-LUECKE: {unresolved} nicht definiert" if unresolved else "")
                  + (f", UNVOLLSTAENDIG: {'; '.join(incomplete)}" if incomplete else "")
                  + (f", {len(absicht)} bekannt rot (Absicht): {', '.join(absicht)}" if absicht else "")
                  + (f", {rc_bad} Lauf/Laeufe mit Exit-Code != 0 (Log)" if rc_bad else ""))
        bad = red or flaky or hangs or rc_bad or excluded or unresolved or feature_fallback_fail or incomplete or not acc
        return ("FAIL" if bad else "PASS"), detail
    return fn


def _stress_env(ctx: Ctx, crate: str) -> tuple[dict, bool]:
    s_env = dynamic_cargo_env(ctx)
    fast_build_arg = getattr(ctx.args, "stress_fast_build", None)
    fast_build = bool(ctx.prof.get("stress_fast_build", False)) if fast_build_arg is None else bool(fast_build_arg)
    stress_isolation_env(ctx, s_env, fast_build)
    tdir = Path(s_env.get("CARGO_TARGET_DIR", ctx.target_dir))
    if crate == E2E_CRATE and e2e_bin_path(tdir).exists():
        s_env["CONTEXTRA_BIN"] = str(e2e_bin_path(tdir))
    return s_env, fast_build


def _load_stress_meta(ctx: Ctx, crate: str) -> tuple[set, bool]:
    if crate in ctx.stress_excluded:
        return set(ctx.stress_excluded[crate]), bool(ctx.stress_feat_fail.get(crate, False))
    meta_file = ctx.outdir / "data" / f"stress_meta__{short(crate)}.json"
    if meta_file.exists():
        try:
            d = json.loads(meta_file.read_text())
            return set(d.get("excluded") or []), bool(d.get("feature_fallback_fail", False))
        except (OSError, ValueError):
            pass
    return set(), False


def make_stress_build(crate: str) -> Callable:
    """Feingranularer Build-Schritt fuer Stress-Tests eines Crates (--no-run)."""
    def fn(ctx: Ctx, step: Step):
        pkg = ctx.pkgs[crate]
        feats = test_features(pkg)
        s_env, fast_build = _stress_env(ctx, crate)
        base = ["cargo", "test", "--release", "-p", crate, "--locked", "--no-fail-fast"]
        feat_args = ["--features", ",".join(feats)] if feats else []
        excluded: set = set()
        feature_fallback_fail = False
        ursache = ""
        with open(step.log, "w") as fh:
            if crate == E2E_CRATE:
                fh.write(f"\n$ {' '.join(E2E_BIN_CMD)}\n")
                fh.flush()
                rb = _invoke_run_proc(
                    ctx, E2E_BIN_CMD, ctx.root, s_env, fh, int(TEST_TIMEOUT * ctx.args.timeout_faktor),
                    sample_sensors=True, allow_thermal_pause=True,
                )
                step.cpu_user += rb.user
                step.cpu_sys += rb.sys
                step.rss_mb = max(step.rss_mb, rb.rss_mb)
                _check_run_aborts(rb, ctx)
                if rb.timeout or rb.rc != 0:
                    return ("TIMEOUT" if rb.timeout else "FAIL"), f"Build des Binaries contextra fehlgeschlagen (rc={rb.rc}); e2e nicht ausgefuehrt"
                tdir = Path(s_env.get("CARGO_TARGET_DIR", ctx.target_dir))
                s_env["CONTEXTRA_BIN"] = str(e2e_bin_path(tdir))
            build_timeout = int(BUILD_TIMEOUT * ctx.args.timeout_faktor)
            for _ in range(8):
                sel = test_targets(pkg, excluded)
                if not sel:
                    return "SKIPPED", "LUECKE: keine Testziele (oder alle nicht kompilierbar)"
                cmd_build = base + feat_args + ["--no-run"] + sel
                fh.write(f"\n$ {' '.join(cmd_build)}\n")
                fh.flush()
                pos = fh.tell()
                r = _invoke_run_proc(
                    ctx, cmd_build, ctx.root, s_env, fh, build_timeout,
                    sample_sensors=True, allow_thermal_pause=True,
                )
                step.cpu_user += r.user
                step.cpu_sys += r.sys
                step.rss_mb = max(step.rss_mb, r.rss_mb)
                _check_run_aborts(r, ctx)
                if r.rc == 0:
                    break
                fh.flush()
                chunk = read_from(Path(step.log), pos)
                bad = set(re.findall(r'could not compile `[^`]+` \(test "([^"]+)"\)', chunk))
                if not bad and feat_args and "could not compile" in chunk:
                    # FB-16: Nur als Feature-Defekt zurückfallen, wenn ein optionales Feature
                    # nicht selbst wegen eines fehlgeschlagenen Abhängigkeits-Builds scheiterte.
                    if "error[E" in chunk or "required-features" in chunk:
                        return "FAIL", "Build der Tests fehlgeschlagen: " + (first_errors(chunk) or "unbekannt") + \
                            (f" | {diagnose(chunk, r.rc)}" if diagnose(chunk, r.rc) else "")
                    feature_fallback_fail = True
                    ursache = first_errors(chunk) or "unbekannt"
                    fh.write("\n# FEATURE_BUILD_FAIL: Fallback auf Default-Features fuer Stresslauf\n")
                    fh.flush()
                    feat_args = []
                    excluded |= {t["name"] for t in pkg["targets"] if "test" in t["kind"] and t.get("req")}
                    continue
                if r.timeout or not (bad - excluded):
                    grund = (first_errors(chunk) or (f"Zeitgrenze {build_timeout} s ueberschritten" if r.timeout
                                                     else "unbekannt")) + \
                        (f" | {diagnose(chunk, r.rc)}" if diagnose(chunk, r.rc) else "")
                    if ursache:
                        grund = f"{ursache} (Rueckfall auf Default-Features ebenfalls rot, siehe Log)"
                    return "FAIL", "Build der Tests fehlgeschlagen: " + grund
                excluded |= bad
        ctx.stress_excluded[crate] = excluded
        ctx.stress_feat_fail[crate] = feature_fallback_fail
        put_data(ctx.outdir, "stress_meta", short(crate),
                 {"excluded": sorted(excluded), "feature_fallback_fail": feature_fallback_fail})
        detail = ("Test-Build ok" + (" [+fast-build]" if fast_build else "")
                  + (f", Features {feats}" if feat_args and feats else "")
                  + (", FEATURE_BUILD_FAIL (Fallback)" if feature_fallback_fail else "")
                  + (f", nicht kompilierbare Ziele: {sorted(excluded)}" if excluded else ""))
        return ("FAIL" if (excluded or feature_fallback_fail) else "PASS"), detail
    return fn


def only_known_red(r, tests: list, bins: list, chunk: str, known: set, nx: Optional[dict] = None) -> bool:
    """Exit != 0 allein durch absichtlich rote Tests; jedes Testbinary hat dabei vollstaendig gemeldet."""
    failed = [t for _, t, s in tests if s == "FAILED"]
    if not r.rc or r.rc < 0 or r.timeout or r.mem_exceeded or not failed:
        return False
    if any(t.split("::")[-1] not in known for t in failed):
        return False
    if nx is not None:
        return nx["planned"] is not None and len(tests) >= nx["planned"]
    gestartet = sum(1 for line in chunk.splitlines() if RUNNING.match(line))
    return gestartet == len(bins)


def rebuild_crate_stress_aggregates(outdir: Path, crate: str) -> dict:
    """Kombiniert alle feingranularen `stress_run__<crate>__*.json` zu Cross-Run-Flakes, Tests und Slowest."""
    sc = short(crate)
    d = outdir / "data"
    if not d.is_dir():
        return {}
    runs_data = []
    for f in sorted(d.glob(f"stress_run__{re.sub(r'[^A-Za-z0-9_.-]', '_', sc)}__*.json")):
        try:
            runs_data.append(json.loads(f.read_text()))
        except (OSError, ValueError):
            continue
    if not runs_data:
        return {}
    acc = defaultdict(list)
    durations: dict = {}
    fail_msgs: dict = {}
    hangs, incomplete, bins_all = [], [], []
    executed, run_clean = [], {}
    labels_main = []
    known: set = set()
    for rd in runs_data:
        known.update(rd.get("known_red") or [])
        lbl = rd.get("label", "?")
        executed.append(lbl)
        if lbl not in ("ign", "doc"):
            labels_main.append(lbl)
        run_clean[lbl] = bool(rd.get("clean", False))
        for b, t, s in rd.get("tests") or []:
            acc[(b, t)].append((lbl, s))
        for key_str, sec in (rd.get("durations") or {}).items():
            durations[key_str] = max(durations.get(key_str, 0.0), float(sec))
        for t, msg in (rd.get("messages") or {}).items():
            fail_msgs.setdefault(t, f"{lbl}: {msg}")
        hangs.extend(rd.get("hangs") or [])
        incomplete.extend(rd.get("incomplete") or [])
        bins_all.extend(rd.get("binaries") or [])
    for _key, res in acc.items():
        present = {l for l, _ in res}
        for l in executed:
            if l not in present and not run_clean.get(l, True):
                res.append((l, "MISSING"))
    rows, flaky, red = [], 0, 0
    for (b, t), res in sorted(acc.items()):
        msg = fail_msgs.get(t.split("::")[-1], "") or fail_msgs.get(t, "")
        kind = testparse.classify_runs(res, labels_main, t.split("::")[-1] in known)
        if kind:
            flaky += kind == "flaky"
            red += kind == "rot"
            rows.append([crate, b, t, ";".join(f"{l}:{s}" for l, s in res), kind, msg])
    rows += [[crate, "", "", h, "hang", ""] for h in hangs]
    rows += [[crate, "", "", inc, "unvollstaendig", ""] for inc in incomplete]
    agg_step = f"stress__{sc}"
    put_data(outdir, "flake", agg_step, rows)
    put_data(outdir, "tests", agg_step, [[crate, b, t, ";".join(f"{l}:{s}" for l, s in res)]
                                         for (b, t), res in sorted(acc.items())])
    if bins_all:
        put_data(outdir, "testbins", agg_step, [[crate] + list(b) for b in bins_all])
    if durations:
        slow_rows = [[crate, k, round(v, 3)] for k, v in sorted(durations.items(), key=lambda kv: -kv[1])[:30]]
        put_data(outdir, "slowest_tests", agg_step, slow_rows)
    return {"tests": len(acc), "rot": red, "flaky": flaky, "hangs": len(hangs),
            "incomplete": len(incomplete), "runs": len(executed)}


def make_stress_run(crate: str, label: str, margs: list) -> Callable:
    """Feingranularer einzelner Stress-Lauf fuer ein Crate (par/t1/t2n/ign)."""
    def fn(ctx: Ctx, step: Step):
        pkg = ctx.pkgs[crate]
        req = required_features(pkg)
        unresolved = sorted(f for f in req if "/" not in f and not f.startswith("dep:") and f not in pkg["features"])
        feats = test_features(pkg)
        excluded, feature_fallback_fail = _load_stress_meta(ctx, crate)
        s_env, fast_build = _stress_env(ctx, crate)
        runner_pref = getattr(ctx.args, "stress_runner", "auto")
        has_nextest = shutil.which("cargo-nextest", path=s_env.get("PATH")) is not None
        use_nextest = (runner_pref == "nextest") or (runner_pref == "auto" and has_nextest)
        feat_args = ["--features", ",".join(feats)] if (feats and not feature_fallback_fail) else []
        sel = test_targets(pkg, excluded)
        if not sel:
            return "SKIPPED", "LUECKE: keine Testziele"
        t2n_threads = ctx.prof.get("stress_max_threads") or (2 * ctx.ncpu)
        if use_nextest:
            cmd = ["cargo", "nextest", "run", "--release", "-p", crate, "--locked", "--no-fail-fast", "--retries", "0",
                   "--color", "never", "--status-level", "pass", "--no-tests", "pass"] + feat_args + sel
            if label == "ign":
                cmd += ["--run-ignored", "all", "--test-threads", "1"] + ohne_exklusive(crate, True)
            elif label.startswith("t1#"):
                cmd += ["--test-threads", "1"]
            elif label.startswith("t2n#"):
                cmd += ["--test-threads", str(t2n_threads)]
        else:
            run_margs = list(margs)
            if label.startswith("t2n#"):
                run_margs = [f"--test-threads={t2n_threads}"]
            cmd = ["cargo", "test", "--release", "-p", crate, "--locked", "--no-fail-fast"] + feat_args + sel + ["--"] + run_margs
            if label == "ign":
                cmd += ohne_exklusive(crate, False)
        acc = defaultdict(list)
        fail_msgs: dict = {}
        durations: dict = {}
        hangs, timeouts, bins_all, rc_bad = [], 0, [], 0
        incomplete: list = []
        known = testparse.known_red_tests(pkg["dir"])
        with open(step.log, "w") as fh:
            fh.write(f"\n##### {label}: {' '.join(cmd)}\n")
            fh.flush()
            pos = fh.tell()
            r = _invoke_run_proc(
                ctx, cmd, ctx.root, s_env, fh, int(TEST_TIMEOUT * ctx.args.timeout_faktor),
                mem_limit_mb=ctx.mem_limit_mb, sample_sensors=True, allow_thermal_pause=True,
            )
            fh.flush()
            step.cpu_user += r.user
            step.cpu_sys += r.sys
            step.rss_mb = max(step.rss_mb, r.rss_mb)
            _check_run_aborts(r, ctx)
            chunk = read_from(Path(step.log), pos)
            if use_nextest:
                nx = testparse.parse_nextest(chunk)
                tests, bins, open_ = nx["tests"], nx["binaries"], None
                messages = nx["messages"]
                durations = {f"{b}::{t}": sec for (b, t), sec in (nx.get("seconds") or {}).items()}
                for b_to, t_to in nx.get("timeouts", []):
                    timeouts += 1
                    hangs.append(f"{label}: TIMEOUT {b_to}::{t_to}")
                for b_ab, t_ab, st_ab in nx.get("aborts", []):
                    hangs.append(f"{label}: {st_ab} {b_ab}::{t_ab}")
                if nx["planned"] is None:
                    if r.rc != 0:
                        incomplete.append(f"{label}: kein Testlauf (rc={r.rc})")
                elif len(tests) < nx["planned"]:
                    incomplete.append(f"{label}: nur {len(tests)} von {nx['planned']} Tests mit Ergebnis")
            else:
                tests, bins, open_ = parse_tests(chunk)
                messages = parse_failures(chunk)
                if not tests and r.rc != 0:
                    incomplete.append(f"{label}: kein Testergebnis erkannt (rc={r.rc})")
            ex_tests, ex_clean = [], True
            if label == "ign" and EXKLUSIVE_TESTS.get(short(crate)):
                ex_tests, ex_msgs, ex_clean, luecken = exklusiv_lauf(ctx, step, s_env, fh, crate, feat_args + sel)
                messages = {**messages, **ex_msgs}
                incomplete += luecken
            for b, t, s in tests + ex_tests:
                acc[(b, t)].append((label, s))
            for t, msg in messages.items():
                fail_msgs.setdefault(t, f"{label}: {msg}")
            bins_all += [(label,) + b for b in bins]
            excused = only_known_red(r, tests, bins, chunk, known, nx if use_nextest else None)
            if r.mem_exceeded:
                hangs.append(f"{label}: Speicherlimit {ctx.mem_limit_mb / 1024:.1f} GiB ueberschritten (Peak {r.rss_mb / 1024:.1f} GiB)")
            elif r.timeout:
                timeouts += 1
                hangs.append(f"{label}: " + (f"{open_[0]}::{open_[1]}" if open_ else "unbekannter Test"))
            elif r.rc != 0 and not excused:
                rc_bad += 1
                if r.rc is not None and r.rc < 0:
                    hangs.append(f"{label}: ABSTURZ durch Signal {-r.rc}")
        clean = ex_clean and (excused or (r.rc == 0 and not r.timeout and not r.mem_exceeded))
        put_data(
            ctx.outdir,
            "stress_run",
            f"{short(crate)}__{label.replace('#', '_')}",
            {
                "crate": crate,
                "label": label,
                "clean": clean,
                "known_red": sorted(known),
                "tests": tests + ex_tests,
                "durations": durations,
                "messages": messages,
                "hangs": hangs,
                "incomplete": incomplete,
                "binaries": [(label,) + b for b in bins],
            },
        )
        agg_info = rebuild_crate_stress_aggregates(ctx.outdir, crate)
        absicht = sorted(t for (_, t), res in acc.items()
                         if t.split("::")[-1] in known and any(s == "FAILED" for _, s in res))
        red = sum(1 for (_, t), res in acc.items()
                  if t.split("::")[-1] not in known and {s for _, s in res if s != "ignored"} == {"FAILED"})
        flaky_total = agg_info.get("flaky", 0)
        step.metrics.update(tests=len(acc), rot=red, flaky=flaky_total, hangs=len(hangs), timeouts=timeouts,
                            laeufe=1, unvollstaendig=len(incomplete), absicht_rot=len(absicht), thermal_pauses=getattr(r, "thermal_pauses", 0))
        detail = (f"{len(acc)} Tests ({label}), {red} rot, {flaky_total} flaky gesamt, {len(hangs)} Hang/Timeout/Crash"
                  + (f" [{'nextest' if use_nextest else 'cargo'}{' +fast-build' if fast_build else ''}]")
                  + (f", UNVOLLSTAENDIG: {'; '.join(incomplete)}" if incomplete else "")
                  + (f", {len(absicht)} bekannt rot (Absicht): {', '.join(absicht)}" if absicht else "")
                  + (f", {r.thermal_pauses} Waermepause(n): Zeitgrenzen in Tests nicht wertbar"
                     if getattr(r, "thermal_pauses", 0) else ""))
        # excluded/feature_fallback_fail: Ziele liefen in diesem Lauf nicht; wie in make_stress als FAIL werten (sonst stille Luecke).
        bad = (red or hangs or rc_bad or unresolved or incomplete or excluded or feature_fallback_fail
               or (not acc and label != "ign"))
        return ("FAIL" if bad else "PASS"), detail
    return fn


def make_stress_doc(crate: str) -> Callable:
    """Feingranularer Doctest-Lauf fuer ein Crate."""
    def fn(ctx: Ctx, step: Step):
        pkg = ctx.pkgs[crate]
        feats = test_features(pkg)
        _, feature_fallback_fail = _load_stress_meta(ctx, crate)
        s_env, _ = _stress_env(ctx, crate)
        feat_args = ["--features", ",".join(feats)] if (feats and not feature_fallback_fail) else []
        cmd = ["cargo", "test", "--release", "-p", crate, "--locked", "--no-fail-fast", "--doc"] + feat_args
        acc = defaultdict(list)
        with open(step.log, "w") as fh:
            fh.write(f"\n##### doc: {' '.join(cmd)}\n")
            fh.flush()
            pos = fh.tell()
            r = _invoke_run_proc(
                ctx, cmd, ctx.root, s_env, fh, int(TEST_TIMEOUT * ctx.args.timeout_faktor),
                mem_limit_mb=ctx.mem_limit_mb, sample_sensors=True, allow_thermal_pause=True,
            )
            fh.flush()
            step.cpu_user += r.user
            step.cpu_sys += r.sys
            step.rss_mb = max(step.rss_mb, r.rss_mb)
            _check_run_aborts(r, ctx)
            tests, _, _ = parse_tests(read_from(Path(step.log), pos))
            for _, t, s in tests:
                acc[("doc", t)].append(("doc", s))
        red = sum(1 for res in acc.values() if any(s == "FAILED" for _, s in res))
        put_data(ctx.outdir, "tests", step.name, [[crate, b, t, ";".join(f"{l}:{s}" for l, s in res)]
                                                  for (b, t), res in sorted(acc.items())])
        step.metrics.update(tests=len(acc), rot=red, laeufe=1)
        return ("FAIL" if (r.rc != 0 or r.timeout or red) else "PASS"), f"{len(acc)} Doctests, {red} rot (rc={r.rc})"
    return fn
