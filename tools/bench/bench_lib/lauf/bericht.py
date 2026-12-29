"""Berichte, Aggregation, Vergleich und Laufzustand."""
from __future__ import annotations

import csv
import datetime as dt
import json
import os
import re
import sys
import tarfile
import time
from collections import defaultdict
from pathlib import Path

from bench_lib import hygiene, read_meminfo, read_memory_pressure, sanitize_paths, write_atomic, write_csv_atomic
from bench_lib.lauf.basis import Ctx, cell, get_data, read, short, table, write_csv
from bench_lib.lauf.konstanten import GAP, GROUPS, RED, STATUS_ORDER, STRESS_PRIORITY
from bench_lib.stats import NOISY_CV, aggregate_criterion_rows, comparability_conflict, fmt_ns, only_one_side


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
        reason = meta.get("abbruchgrund") or ("Zwischenstand (Lauf laeuft oder wurde hart beendet; pruefen: bench_all.py --status <Verzeichnis>)" if not final else "Schritte nicht abgeschlossen")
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


def _lauf_lebt(pid: int) -> bool:
    """PID lebt und ist noch `bench_all.py` (PIDs werden nach einem Neustart neu vergeben)."""
    try:
        return b"bench_all" in Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return False


def pruefe_status(outdir: Path) -> int:
    """Meldet BEENDET (0), AKTIV (0) oder ABGEBROCHEN (1) und korrigiert dann `summary.md`.

    Nach SIGKILL, OOM oder Stromausfall schreibt niemand mehr; nur ein spaeterer Aufruf kann das feststellen.
    """
    if (outdir / "final.json").is_file():
        print(f"BEENDET: {outdir}/summary.md")
        return 0
    try:
        hb = json.loads((outdir / "heartbeat.json").read_text(encoding="utf-8"))
        pid, schritt = int(hb["pid"]), str(hb.get("step_name") or "?")
    except (OSError, ValueError, KeyError) as e:
        print(f"UNBEKANNT: {outdir}/heartbeat.json nicht lesbar ({e})")
        return 2
    if _lauf_lebt(pid):
        print(f"AKTIV: Prozess {pid}, Schritt {schritt}")
        return 0
    grund = f"Lauf abgebrochen (Prozess {pid} beendet ohne Abschluss, letzter Schritt `{schritt}`)"
    summary = outdir / "summary.md"
    if summary.is_file():
        alt = summary.read_text(encoding="utf-8")
        neu = re.sub(r"(?m)^(> \*\*UNVOLLSTAENDIG:\*\* ).*?( \(ABGEBROCHEN: \d+, PENDING: \d+\))$",
                     lambda m: m.group(1) + grund + m.group(2), alt, count=1)
        if neu != alt:
            write_atomic(summary, neu)
    print(f"ABGEBROCHEN: {grund}\nFortsetzen (gleicher Quellstand wie der Lauf): "
          f"python3 tools/bench/bench_all.py --resume {outdir}")
    return 1
