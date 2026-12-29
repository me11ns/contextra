"""Nachbearbeitung der Schrittausgaben (Bench, Recall, Harness, Fuzz)."""
from __future__ import annotations

import datetime as dt
import json
import re
import shutil
import statistics
from collections import defaultdict
from pathlib import Path
from typing import Callable, Optional

from bench_lib import testparse
from bench_lib.lauf.basis import Ctx, Step, flatten, parse_kv_lines, put_data, read
from bench_lib.lauf.konstanten import CRASH_MIN_ACKED, RED
from bench_lib.stats import NOISY_CV, criterion_collect, parse_custom_bench_metrics, scale_findings, wilson


def noisy_fraction(acc: list) -> float:
    by = defaultdict(list)
    for r in acc:
        by[r["benchmark"]].append(r["median_ns"])
    cvs = []
    for v in by.values():
        if len(v) > 1 and statistics.mean(v) > 0:
            cvs.append(statistics.stdev(v) / statistics.mean(v) * 100)
    return sum(1 for c in cvs if c > NOISY_CV) / len(cvs) if cvs else 0.0


def _merge_acc_rows(acc: list, new_rows: list) -> list:
    """Fuegt Criterion-Messzeilen ohne Duplikate nach (step, run, benchmark) zusammen."""
    by_key = {(r.get("step"), r.get("run"), r.get("benchmark")): r for r in acc}
    for r in new_rows:
        by_key[(r.get("step"), r.get("run"), r.get("benchmark"))] = r
    return list(by_key.values())


def _merge_recall_rows(rows: list, new_rows: list) -> list:
    """Fuegt Recall-Zeilen ohne Duplikate nach (datei, lauf, label, k) zusammen."""
    by_key = {}
    for r in rows:
        k = (r.get("datei"), r.get("lauf"), r.get("label"), r.get("k"), r.get("recall"), r.get("wert"))
        by_key[k] = r
    for r in new_rows:
        k = (r.get("datei"), r.get("lauf"), r.get("label"), r.get("k"), r.get("recall"), r.get("wert"))
        by_key[k] = r
    return list(by_key.values())


def post_bench(step: Step, text: str, ctx: Ctx, run: int) -> None:
    home = step.crit_base / f"run{run + 1}"
    collected = []
    for r in criterion_collect(home, step.name):
        r["run"], r["step"] = run + 1, step.name
        collected.append(r)
    step.acc = _merge_acc_rows(step.acc, collected)
    backend_report = home / "backend.json"
    if backend_report.exists():
        report = json.loads(read(backend_report))
        if (not isinstance(report, dict) or not report.get("simd_auto_backend")
                or not report.get("vector_public_backend")):
            step.force_fail = True
            raise ValueError(f"unvollstaendiger SIMD-Backend-Bericht: {backend_report}")
        step.metrics["vector_public_backend"] = report["vector_public_backend"]
        step.metrics["simd_auto_backend"] = report["simd_auto_backend"]
        step.metrics["rustflags"] = report.get("rustflags", "")
        step.metrics["distance_dimensions"] = report.get("dimensions", [])
    put_data(ctx.outdir, "bench", step.name, step.acc)
    # Recall-Export (Plan D5): recall*.json im CRITERION_HOME oder (Rust-Seite ohne CRITERION_HOME) im Standardpfad
    new_recalls = []
    for base in (home, ctx.target_dir / "criterion"):
        if not base.is_dir():
            continue
        for f in base.rglob("recall*.json"):
            if base != home and f.stat().st_mtime < step.t0 - 2:
                continue
            try:
                d = json.loads(read(f))
                new_recalls.append(dict(datei=str(f.relative_to(base)), lauf=run + 1,
                                        **(d if isinstance(d, dict) else {"wert": d})))
            except ValueError:
                continue
    if new_recalls:
        step.recall_rows = _merge_recall_rows(step.recall_rows, new_recalls)
    post_recall(step, text, ctx, run)


def post_recall(step: Step, text: str, ctx: Ctx, run: int) -> None:
    new_std = [dict(datei="stdout", lauf=run + 1, **r) for r in testparse.parse_recall_lines(text)]
    if new_std:
        step.recall_rows = _merge_recall_rows(step.recall_rows, new_std)
    if step.recall_rows:
        put_data(ctx.outdir, "recall", step.name, step.recall_rows)
    if not step.criterion:
        cm, crows = parse_custom_bench_metrics(step.name, text)
        if cm:
            step.metrics.update(cm)
        if crows:
            put_data(ctx.outdir, "custom_bench", step.name, crows)
            summary_bits = [f"{r['case']}:{r['metrik']}={r['wert']}{r['einheit']}" for r in crows[:4]]
            step.detail = (step.detail + " " + " ".join(summary_bits)).strip()


def post_build_size(step: Step, text: str, ctx: Ctx, run: int) -> None:
    for b in ("contextra-bench", "scale-100k", "compare-baseline"):
        p = ctx.target_dir / "release" / b
        if p.exists():
            step.metrics[f"bin_mb_{b}"] = round(p.stat().st_size / 1048576, 2)


def apply_post(step: Step, label: str, fn: Callable, *args) -> bool:
    """Ein Auswertungsfehler macht den Schritt rot: ohne Auswertung gibt es keinen Messwert."""
    try:
        fn(*args)
        return True
    except Exception as e:
        step.force_fail = True
        step.detail += f" | {label} fehlgeschlagen: {type(e).__name__}: {e}"
        return False


def post_ann(step: Step, text: str, ctx: Ctx, run: int) -> None:
    found = parse_kv_lines(text)
    if not found:
        step.force_fail = True
        step.detail = "keine Kennzahlen in der Ausgabe"
        return
    step.metrics.update(found)
    keep = [f"{k}={v}" for k, v in list(step.metrics.items())[:6]]
    step.detail = " ".join(keep)


def post_storebench(step: Step, text: str, ctx: Ctx, run: int) -> None:
    out_json = Path(step.env.get("_STOREBENCH_OUT", ""))
    try:
        d = json.loads(out_json.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        step.force_fail = True
        step.detail = f"storebench JSON nicht lesbar ({out_json}): {exc}"
        return
    issues = []
    hyg = d.get("hygiene")
    if isinstance(hyg, dict):
        if "valid" in hyg:
            step.metrics["hygiene_valid"] = int(bool(hyg["valid"]))
        h_inv = [str(x) for x in (hyg.get("invalid_reasons") or []) if x]
        if hyg.get("valid") is False or h_inv:
            issues.append("hygiene ungueltig" + (": " + "; ".join(h_inv) if h_inv else " (valid=false)"))
    env_doc = d.get("environment") if isinstance(d.get("environment"), dict) else {}
    pc_mode = d.get("page_cache_mode") or env_doc.get("page_cache_mode") or (hyg.get("page_cache_mode") if isinstance(hyg, dict) else None)
    if pc_mode is not None:
        step.metrics["page_cache_mode"] = pc_mode
    rule_eval = d.get("rule_evaluation")
    decisive_val: Optional[bool] = None
    if isinstance(rule_eval, dict) and "decisive" in rule_eval:
        decisive_val = bool(rule_eval["decisive"])
        step.metrics["decisive"] = int(decisive_val)
        if not decisive_val and not getattr(ctx, "smoke", False):
            rec = rule_eval.get("recommendation")
            issues.append("rule_evaluation.decisive=false" + (f" ({rec})" if rec else ""))
    stages = d.get("stages")
    if isinstance(stages, list):
        for idx, st in enumerate(stages):
            if not isinstance(st, dict):
                continue
            st_lbl = f"stage[{st.get('count', idx)}]"
            if st.get("error"):
                issues.append(f"{st_lbl}: {st['error']}")
            if st.get("errors"):
                errs = st["errors"]
                issues.append(f"{st_lbl}: " + ("; ".join(str(x) for x in errs) if isinstance(errs, list) else str(errs)))
            if st.get("status") in RED:
                issues.append(f"{st_lbl}: status={st['status']}")
            for bk in ("contextra", "sqlite"):
                bd = st.get(bk)
                if not isinstance(bd, dict):
                    continue
                beh = bd.get("erasure_hits") or {}
                bmax = (beh.get("data") or {}).get("max") if isinstance(beh, dict) and beh.get("status") == "ok" else None
                if isinstance(bmax, (int, float)) and bmax > 0:
                    issues.append(f"{st_lbl}.{bk}: erasure_hits max={bmax:g}")
                bcr = bd.get("crash") or {}
                if isinstance(bcr, dict) and bcr.get("status") == "ok":
                    bcd = bcr.get("data") or {}
                    for fk in ("lost_acked_writes", "partial_states", "open_failures"):
                        fv = bcd.get(fk, 0)
                        if isinstance(fv, (int, float)) and fv > 0:
                            issues.append(f"{st_lbl}.{bk}: crash.{fk}={fv:g}")
    c = d.get("contextra") or {}
    bs = c.get("build_stats") or {}
    if bs:  # fsync_count ist dort nur angenommen (= Dokumentzahl, B-1103) und wird nicht uebernommen
        step.metrics["build_commits_per_sec"] = round(float(bs.get("commits_per_sec", 0.0)), 1)
    missing = []
    for key in ("cold_start_total_ms", "search_1t_p50_ms", "write_docs_per_sec"):
        m = c.get(key) or {}
        median = (m.get("data") or {}).get("median") if m.get("status") == "ok" else None
        if median is not None:
            step.metrics[key] = round(float(median), 3)
        else:
            ev = m.get("evidence_dir")
            missing.append(f"{key}: {m.get('reason') or 'fehlt im Bericht'}" + (f" [Beweis: {ev}]" if ev else ""))
    # Loeschnachweis: zaehlt das Maximum ueber alle Wiederholungen (wie storebench report.rs max_of).
    # Ein Median kaschiert einzelne Treffer; ein Treffer in einem Lauf ist FAIL.
    em = c.get("erasure_hits") or {}
    erasure_max = (em.get("data") or {}).get("max") if em.get("status") == "ok" else None
    if erasure_max is not None:
        step.metrics["erasure_hits"] = round(float(erasure_max), 3)
    else:
        ev = em.get("evidence_dir")
        missing.append(f"erasure_hits: {em.get('reason') or 'Maximum fehlt im Bericht'}" + (f" [Beweis: {ev}]" if ev else ""))
    need = {"search_under_load": (), "crash": ("lost_acked_writes", "partial_states", "open_failures",
                                               "total_acked_writes")}
    for key, fields in need.items():
        m = c.get(key) or {}
        if m.get("status") != "ok":
            missing.append(f"{key}: {m.get('reason') or 'fehlt im Bericht'}")
            continue
        absent = [f for f in fields if f not in (m.get("data") or {})]
        if absent:
            missing.append(f"{key}: Felder fehlen ({', '.join(absent)})")
    if missing:
        step.force_fail = True
        step.detail = "nicht gemessen: " + "; ".join(missing + issues)
        return
    if step.metrics["erasure_hits"] > 0:
        step.force_fail = True
        step.detail = f"Geloeschte Daten noch lesbar: {step.metrics['erasure_hits']:g} Treffer"
        return
    sul = c.get("search_under_load") or {}
    if sul.get("status") == "ok":
        sd = sul.get("data") or {}
        step.metrics["load_overloaded"] = int(bool(sd.get("overloaded")))
        if not sd.get("overloaded") and sd.get("p99_9_ms") is not None:
            step.metrics["load_p99_9_ms"] = round(float(sd["p99_9_ms"]), 3)
        step.metrics["load_over_30ms"] = int(sd.get("over_30ms", 0))
        step.metrics["load_write_docs_per_sec"] = round(float(sd.get("write_rate_docs_per_sec", 0.0)), 1)
    cr = c.get("crash") or {}
    if cr.get("status") == "ok":
        cd = cr.get("data") or {}
        lost = int(cd.get("lost_acked_writes", 0))
        open_f = int(cd.get("open_failures", 0))
        partial = int(cd.get("partial_states", 0))
        acked = int(cd.get("total_acked_writes", 0))
        step.metrics["crash_acked"] = acked
        step.metrics["crash_lost"] = lost
        step.metrics["crash_partial"] = partial
        step.metrics["crash_open_failures"] = open_f
        if lost > 0 or partial > 0 or open_f > 0:
            step.force_fail = True
            first = cd.get("first_open_failure") or ""
            step.detail = f"Crash-Verlust: lost={lost}, partial={partial}, open_failures={open_f} {first}".rstrip()
            return
        if acked < CRASH_MIN_ACKED and not ctx.smoke:
            step.validity = "; ".join(x for x in (step.validity, f"Absturznachweis nur {acked} Bestaetigungen (< {CRASH_MIN_ACKED})") if x)
    reps = int(d.get("repeats", 0))
    step.metrics["repeats"] = reps
    if issues:
        step.force_fail = True
        step.detail = "storebench Befunde: " + "; ".join(issues)
        return
    step.detail = (
        f"storebench n={d.get('corpus_chunks', 0)} "
        f"cold={step.metrics.get('cold_start_total_ms', '?')}ms "
        f"p50={step.metrics.get('search_1t_p50_ms', '?')}ms "
        + ("load=ueberlastet " if step.metrics.get("load_overloaded")
           else f"load_p99.9={step.metrics.get('load_p99_9_ms', '?')}ms ")
        + f"bei {step.metrics.get('load_write_docs_per_sec', '?')} Schreibungen/s "
        f"SIGKILL: {step.metrics.get('crash_acked', 0)} bestaetigt, 0 verloren"
        + (f" | {reps} Wiederholung(en): nicht entscheidungsfaehig" if reps < 5 else "")
        + (" | decisive=false" if decisive_val is False else "")
    )


def post_min_tests(step: Step, text: str, ctx: Ctx, run: int) -> None:
    """Ein Testfilter ohne Treffer endet mit rc=0. Das ist kein Nachweis."""
    passed = sum(int(m.group(1)) for m in re.finditer(r"^test result: \w+\. (\d+) passed", text, re.M))
    step.metrics["tests_ok"] = passed
    if passed == 0:
        step.force_fail = True
        step.detail = "kein einziger Test lief (Filter ohne Treffer?)"


def post_r1_measure(step: Step, text: str, ctx: Ctx, run: int) -> None:
    out_json = Path(step.env.get("_R1_OUT", ""))
    try:
        d = json.loads(out_json.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        step.force_fail = True
        step.detail = f"r1_measure JSON nicht lesbar ({out_json}): {exc}"
        return
    if step.env.get("_R1_EXPECT_WAL_REST") == "1" and int(d.get("wal_rest_bytes", 0)) <= 0:
        step.force_fail = True
        step.detail = "--mit-wal-rest hatte wal_rest_bytes=0"
        return
    # Ungueltige Laeufe (gedrosselt, swappend, Positivkontrolle verfehlt) duerfen nie PASS werden.
    if "invalid_reasons" not in d or not isinstance(d.get("invalid_reasons"), list):
        step.force_fail = True
        step.detail = "r1_measure: invalid_reasons fehlt im Bericht, Gueltigkeit nicht pruefbar"
        return
    gruende = [str(g) for g in d["invalid_reasons"]]
    if gruende:
        step.force_fail = True
        step.detail = "UNGUELTIG (r1_measure): " + "; ".join(gruende)
        return
    if not isinstance(d.get("r1_confirmed"), bool):
        step.force_fail = True
        step.detail = "r1_measure: r1_confirmed fehlt im Bericht, Bestaetigungsstatus nicht pruefbar"
        return
    step.metrics["r1_confirmed"] = int(d["r1_confirmed"])
    pc_dropped = d.get("page_cache_dropped")
    if isinstance(pc_dropped, bool):
        step.metrics["page_cache_dropped"] = int(pc_dropped)
    if d.get("page_cache_mode") is not None:
        step.metrics["page_cache_mode"] = d["page_cache_mode"]
    if d.get("files_advised") is not None:
        step.metrics["files_advised"] = d["files_advised"]
    for m in d.get("metrics") or []:
        if isinstance(m, dict) and "name" in m and "value" in m:
            step.metrics[str(m["name"])] = round(float(m["value"]), 3)
    if not any(isinstance(m, dict) and "name" in m and "value" in m for m in d.get("metrics") or []):
        step.force_fail = True
        step.detail = "r1_measure lieferte keine Metriken"
        return
    status_r1 = "R1-bestaetigt" if d["r1_confirmed"] else "NICHT R1-bestaetigt (kein R1-Referenzwert)"
    step.detail = (
        f"r1 {status_r1} docs={d.get('docs', 0)} wal_rest={d.get('wal_rest_bytes', 0)}B "
        f"cold={step.metrics.get('kaltstart_bis_erste_suche', '?')}s "
        f"(open={step.metrics.get('oeffnen_ms', '?')}ms) "
        f"wa={step.metrics.get('write_amplification', '?')}x "
        f"pss_anon={step.metrics.get('pss_anon_nach_oeffnen', '?')}MiB "
        f"p95={step.metrics.get('bm25_p95', '?')}ms "
        f"recall={step.metrics.get('recall_at_10', '?')}"
        + (" | page_cache nicht geleert" if pc_dropped is False else "")
    )


TS_KEYS = re.compile(r"(timestamp|generated|created|date|time)", re.I)


def walk_json(obj, path=""):
    if isinstance(obj, dict):
        yield path, obj
        for k, v in obj.items():
            yield from walk_json(v, f"{path}.{k}" if path else str(k))
    elif isinstance(obj, list):
        for i, v in enumerate(obj[:64]):
            yield from walk_json(v, f"{path}[{i}]")


def validate_retrieval(step: Step, ctx: Ctx, docs: list) -> list:
    """Erkennt statisches Fixture, zu kleine Stichprobe, nie ausgefuehrtes Szenario; Wilson-Intervalle (Plan D7)."""
    probs, rows, skipped = [], [], []
    today = dt.datetime.now(dt.timezone.utc).date()
    for f, doc in docs:
        try:
            if f.stat().st_mtime < step.t0 - 2:
                probs.append(f"{f.name}: Datei aelter als der Lauf (statisches Fixture)")
        except OSError:
            pass
        for path, d in walk_json(doc):
            for k, v in d.items():
                if isinstance(v, str) and TS_KEYS.search(k):
                    m = re.match(r"(\d{4})-(\d{2})-(\d{2})", v)
                    if m:
                        day = dt.date(int(m.group(1)), int(m.group(2)), int(m.group(3)))
                        if abs((today - day).days) > 1:
                            probs.append(f"{f.name}: Zeitstempel {v[:19]} liegt nicht im Lauf (Fixture?)")
            n = d.get("total_queries")
            if isinstance(n, (int, float)) and not isinstance(n, bool):
                n = int(n)
                if n == 0:
                    skipped.append(path or f.name)
                    probs.append(f"{f.name}:{path or '.'} total_queries=0: Szenario nicht ausgefuehrt")
                    rows.append(dict(datei=f.name, pfad=path, n=0, notiz="SZENARIO NIE AUSGEFUEHRT (kein Messwert, nicht 0 %)"))
                    continue
                if n < ctx.args.min_queries:
                    probs.append(f"{f.name}:{path or '.'} n={n} < {ctx.args.min_queries} Abfragen")
                for k, v in d.items():
                    if re.search(r"recall|ndcg|mrr|precision|hit", k, re.I) and isinstance(v, (int, float)) \
                            and not isinstance(v, bool):
                        p = v / 100 if v > 1 else v
                        lo, hi = wilson(round(p * n), n)
                        rows.append(dict(datei=f.name, pfad=path, n=n, metrik=k, wert=round(p, 4),
                                         ci_low=round(lo, 4), ci_high=round(hi, 4)))
    for sp in skipped:
        for k in list(step.metrics):
            if sp and (k == sp or k.startswith(sp + ".") or k.startswith(sp + "[")):
                del step.metrics[k]
    if not any("n" in r and r.get("n") for r in rows) and not skipped:
        probs.append("kein total_queries-Feld: Stichprobengroesse nicht pruefbar")
    put_data(ctx.outdir, "retrieval", step.name, rows)
    return sorted(set(probs))


def post_synthetic(step: Step, text: str, ctx: Ctx, run: int) -> None:
    src = step.cwd / "benchmarks" / "results"
    dest = ctx.outdir / "harness" / "synthetic"
    n, docs = 0, []
    if src.is_dir():
        dest.mkdir(parents=True, exist_ok=True)
        for f in sorted(src.rglob("*")):
            if f.is_file():
                shutil.copy2(f, dest / f.name)
                n += 1
                if f.suffix == ".json":
                    try:
                        doc = json.loads(f.read_text())
                        step.metrics.update(flatten(doc))
                        docs.append((f, doc))
                    except (OSError, ValueError):
                        pass
    probs = validate_retrieval(step, ctx, docs)
    step.detail = f"DIAGNOSE, keine Qualitaetsaussage (Abfragen aus Zieldokumenten abgeleitet); {n} Ergebnisdateien"
    if not docs:
        step.force_fail = True
        step.detail = f"keine lesbare JSON-Ergebnisdatei ({n} Dateien)"
        return
    if probs:
        # total_queries == 0 oder fehlend: Stichprobe nicht pruefbar bzw. Szenario nie ausgefuehrt = FAIL.
        if any("total_queries" in p for p in probs):
            step.force_fail = True
        step.validity = "; ".join(probs)
        step.detail += " | " + "; ".join(probs)[:300]


def post_de_mini(step: Step, text: str, ctx: Ctx, run: int) -> None:
    f = step.cwd / "benchmarks" / "results" / "beir_results.json"
    try:
        d = json.loads(f.read_text())
    except (OSError, ValueError):
        step.force_fail = True
        step.detail = "keine Ausgabedatei"
        return
    step.metrics.update(flatten(d))
    step.detail = (f"nur BM25 (keine Embeddings), synthetischer Korpus: NDCG@10={d['ndcg_at_10']:.3f} "
                   f"Recall@10={d['recall_at_10']:.3f} n={d['num_queries']}")
    if d["ndcg_at_10"] >= 0.999:
        step.detail = "GESAETTIGT (Korpus trennt nicht, keine Qualitaetsaussage): " + step.detail


def post_scale(step: Step, text: str, ctx: Ctx, run: int) -> None:
    out = Path(step.env["_SCALE_OUT"])
    try:
        d = json.loads(out.read_text())
    except (OSError, ValueError):
        step.detail = "keine Ausgabedatei"
        step.force_fail = True
        return
    iv = d.get("intervals", [])
    put_data(ctx.outdir, "scale", step.name, {"intervals": iv, "reopen": d.get("reopen")})
    metrics, problems = scale_findings(d, getattr(ctx.args, "min_recall", 0.90))
    step.metrics.update(metrics)
    step.detail = f"{len(iv)} Intervalle, erreicht={metrics.get('docs_reached')}"
    if problems:
        step.force_fail = True
        step.detail += " | " + " | ".join(problems)


def post_fuzz(step: Step, text: str, ctx: Ctx, run: int) -> None:
    last = None
    for m in re.finditer(r"^#(\d+)\s+\w+\s+cov: (\d+) ft: (\d+) corp: (\d+)/\S+.*?exec/s: (\d+)", text, re.M):
        last = m
    if last:
        step.metrics.update(execs=int(last.group(1)), cov=int(last.group(2)), exec_per_s=int(last.group(5)))
        step.detail = f"execs={last.group(1)} cov={last.group(2)} exec/s={last.group(5)}"
    if re.search(r"Test unit written to|SUMMARY: (libFuzzer|AddressSanitizer)", text):
        step.force_fail = True
        step.detail += " | ABSTURZ GEFUNDEN"
