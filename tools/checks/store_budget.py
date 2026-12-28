#!/usr/bin/env python3
"""Verbindliches Budget- und Architektur-Messskript für crates/contextra-store/src/.

Nur Python-Stdlib, vollständig deterministisch. Misst nach einer einheitlichen Regel:
  1. Je Bereich (lsm, erasure, (root), sstable, wal, manifest, compaction, txn, io_seam):
     - Dateianzahl (ohne tests/, tests.rs, *_tests.rs)
     - nichtleere Prod-Zeilen (inkl. Kommentare, ohne inline #[cfg(test)]-Blöcke)
     - reine Prod-Codezeilen (ohne Kommentare, ohne Leerzeilen, ohne inline #[cfg(test)])
  2. Top-15 längste Prod-Funktionen (>= 100 Zeilen) sowie Gesamtzahlen >= 100 / >= 150.
  3. Gerichtete Kanten zwischen Untermodulen (crate::X und einfache super::-Bezüge),
     bidirektionale Kantenpaare, SCC-Zyklen und Aufwärtskanten gegen die Ziel-Schichten.
  4. Tech-Debt-Metriken im reinen Prod-Code (ohne Kommentare/Strings/#[cfg(test)]):
     tokio, async fn, .await, spawn_blocking, lock_order::, RankedMutex,
     csg2/Csg2/CSG2, u64::MAX, #[allow(...)].
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import tempfile
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

STORE_REL = Path("crates/contextra-store/src")
AREAS = (
    "lsm",
    "erasure",
    "(root)",
    "sstable",
    "wal",
    "manifest",
    "compaction",
    "txn",
    "io_seam",
)

# Ziel-Schichtordnung (unten -> oben) für Aufwärtskanten-Zählung zwischen Untermodulen.
# `(root)` enthält geteilte Infrastruktur (limits, budget, file_ledger, error, ...)
# und wird daher getrennt betrachtet, nicht als künstliche oberste Schicht.
LAYER_ORDER: dict[str, int] = {
    "io_seam": 0,
    "manifest": 1,
    "sstable": 2,
    "wal": 3,
    "txn": 4,
    "compaction": 5,
    "erasure": 6,
    "lsm": 7,
}

TECH_DEBT_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("tokio", re.compile(r"\btokio\b")),
    ("async_fn", re.compile(r"\basync\s+fn\b")),
    ("dot_await", re.compile(r"\.await\b")),
    ("spawn_blocking", re.compile(r"\bspawn_blocking\b")),
    ("lock_order", re.compile(r"\block_order::")),
    ("RankedMutex", re.compile(r"\bRankedMutex\b")),
    ("csg2", re.compile(r"\b(?:csg2|Csg2|CSG2)\b")),
    ("u64_max", re.compile(r"\bu64::MAX\b")),
    ("allow_attr", re.compile(r"#\[\s*allow\s*\(")),
]

FN_DEF_RE = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?"
    r"(?:extern\s+\"[^\"]*\"\s+)?"
    r"fn\s+([A-Za-z_][A-Za-z0-9_]*)\b"
)
CFG_ATTR_RE = re.compile(r"#\[\s*cfg\s*\(")
MOD_DECL_RE = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\b"
)
CRATE_REF_RE = re.compile(r"\bcrate::([A-Za-z_][A-Za-z0-9_]*)")
USE_CRATE_GROUP_RE = re.compile(r"\buse\s+crate::\{([^}]*)\}")
SUPER_REF_RE = re.compile(r"\b((?:super::)+)([A-Za-z_][A-Za-z0-9_]*)")


@dataclass(frozen=True)
class FunctionInfo:
    path: str
    area: str
    name: str
    start_line: int
    end_line: int
    lines: int


def is_prod_rs_file(rel_to_src: Path) -> bool:
    """Prüft, ob eine Datei unter src/ als Produktions-Rust-Datei zählt."""
    if rel_to_src.suffix != ".rs":
        return False
    parts = rel_to_src.parts
    if "tests" in parts[:-1]:
        return False
    name = rel_to_src.name
    if name == "tests.rs" or name.endswith("_tests.rs"):
        return False
    return True


def area_for_file(rel_to_src: Path) -> str:
    """Ordnet eine Datei unter src/ einem der 9 Bereiche zu.

    Dateien direkt unter src/ zählen zu `(root)`, Dateien in einem Unterordner
    zu diesem Unterordner.
    """
    parts = rel_to_src.parts
    if len(parts) >= 2 and parts[0] in AREAS:
        return parts[0]
    if len(parts) == 1:
        return "(root)"
    return parts[0]


def module_for_file(rel_to_src: Path, known_top_modules: set[str]) -> str:
    """Bestimmt den Modul-Knoten einer Datei für die Kantenanalyse."""
    parts = rel_to_src.parts
    if len(parts) >= 2:
        return parts[0]
    stem = rel_to_src.stem
    if stem in known_top_modules:
        return stem
    return "(root)"


def module_parent_chain(rel_to_src: Path, known_top_modules: set[str]) -> list[str]:
    """Liefert die Modul-Pfadliste bis zum aktuellen Modul für super::-Auflösung."""
    parts = list(rel_to_src.parts)
    if len(parts) == 1:
        stem = rel_to_src.stem
        if stem == "lib":
            return []
        if stem in known_top_modules:
            return [stem]
        return [stem]
    # Verzeichnis-Modul
    stem = rel_to_src.stem
    chain = parts[:-1]
    if stem != "mod":
        chain.append(stem)
    return chain


def strip_comments_and_strings(source: str) -> str:
    """Ersetzt Kommentare durch Leerzeichen und String-/Char-Inhalte durch Leerzeichen.

    Zeilenumbrüche bleiben exakt erhalten, sodass Zeilennummern unverändert bleiben.
    Unterstützt verschachtelte Blockkommentare (/* /* */ */) und Raw-Strings (r#"..."#).
    """
    out: list[str] = []
    n = len(source)
    i = 0

    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""

        # Zeilenkommentar
        if ch == "/" and nxt == "/":
            out.append("  ")
            i += 2
            while i < n and source[i] != "\n":
                out.append(" ")
                i += 1
            continue

        # Blockkommentar (in Rust verschachtelbar)
        if ch == "/" and nxt == "*":
            out.append("  ")
            i += 2
            depth = 1
            while i < n and depth > 0:
                c = source[i]
                c2 = source[i + 1] if i + 1 < n else ""
                if c == "/" and c2 == "*":
                    out.append("  ")
                    i += 2
                    depth += 1
                elif c == "*" and c2 == "/":
                    out.append("  ")
                    i += 2
                    depth -= 1
                elif c == "\n":
                    out.append("\n")
                    i += 1
                else:
                    out.append(" ")
                    i += 1
            continue

        # Raw-String: r"...", r#"..."#, br#"..."#
        if ch in ("r", "b"):
            raw_start = i
            j = i
            if ch == "b" and nxt == "r":
                j = i + 2
            elif ch == "r":
                j = i + 1
            else:
                j = -1
            if j != -1:
                prev = source[i - 1] if i > 0 else " "
                if not (prev.isalnum() or prev == "_"):
                    k = j
                    while k < n and source[k] == "#":
                        k += 1
                    if k < n and source[k] == '"':
                        hashes = k - j
                        close = '"' + ("#" * hashes)
                        out.append('"' + (" " * (k - raw_start)))
                        i = k + 1
                        while i < n:
                            if source.startswith(close, i):
                                out.append('"' + (" " * hashes))
                                i += len(close)
                                break
                            out.append("\n" if source[i] == "\n" else " ")
                            i += 1
                        continue

        # Normaler String / Byte-String
        if ch == '"':
            out.append('"')
            i += 1
            while i < n:
                c = source[i]
                if c == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if source[i + 1] == "\n" else " ")
                    i += 2
                elif c == '"':
                    out.append('"')
                    i += 1
                    break
                elif c == "\n":
                    out.append("\n")
                    i += 1
                else:
                    out.append(" ")
                    i += 1
            continue

        # Char-Literal (nicht mit Lifetime 'a verwechseln)
        if ch == "'":
            if nxt == "\\" and i + 3 < n:
                # Escape-Char-Literal wie '\n', '\x41'
                end = source.find("'", i + 2)
                if end != -1 and end - i <= 10 and "\n" not in source[i:end]:
                    out.append("'" + (" " * (end - i - 1)) + "'")
                    i = end + 1
                    continue
            elif i + 2 < n and source[i + 2] == "'" and nxt != "\n":
                out.append("' '")
                i += 3
                continue

        out.append(ch)
        i += 1

    return "".join(out)


def _split_top_level_args(expr: str) -> list[str]:
    """Zerlegt Komma-getrennte cfg-Argumente auf oberster Klammerebene."""
    parts: list[str] = []
    depth = 0
    start = 0
    for idx, ch in enumerate(expr):
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        elif ch == "," and depth == 0:
            parts.append(expr[start:idx].strip())
            start = idx + 1
    tail = expr[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def is_cfg_test_attr(line: str) -> bool:
    """Erkennt reine Test-Module wie `#[cfg(test)]` und `#[cfg(all(test, ...))]`.

    Schließt `#[cfg(any(test, feature = "..."))]` sowie `not(test)` bewusst aus.
    """
    for m in CFG_ATTR_RE.finditer(line):
        pos = m.end()
        depth = 1
        while pos < len(line) and depth > 0:
            if line[pos] == "(":
                depth += 1
            elif line[pos] == ")":
                depth -= 1
            pos += 1
        if depth != 0:
            continue
        inner = line[m.end() : pos - 1].strip()
        if inner == "test":
            return True
        if inner.startswith("all(") and inner.endswith(")"):
            args = _split_top_level_args(inner[4:-1])
            if "test" in args:
                return True
    return False


def find_cfg_test_lines(cleaned: str) -> set[int]:
    """Findet alle 1-basierten Zeilennummern innerhalb von inline #[cfg(test)] / #[cfg(all(test, ...))] mod ...-Blöcken."""
    excluded: set[int] = set()
    lines = cleaned.splitlines()
    n = len(lines)
    i = 0

    while i < n:
        line = lines[i]
        if is_cfg_test_attr(line):
            # Suche nach dem zugehörigen mod-Item (erlaube Attribute/Leerzeilen dazwischen).
            j = i
            # Falls #[cfg(test)] und mod in derselben Zeile stehen, starte direkt bei i.
            found_mod = False
            while j < n and j <= i + 15:
                stripped = lines[j].strip()
                if not stripped:
                    j += 1
                    continue
                if stripped.startswith("#[") and "mod " not in stripped:
                    j += 1
                    continue
                if MOD_DECL_RE.search(lines[j]):
                    found_mod = True
                    break
                # Kein mod-Block (z. B. #[cfg(test)] fn helper() oder struct)
                break

            if found_mod:
                # Finde `{` oder `;` ab Zeile j
                k = j
                brace_col = -1
                brace_line = -1
                semi_line = -1
                while k < n:
                    for col, ch in enumerate(lines[k]):
                        if ch == "{":
                            brace_line = k
                            brace_col = col
                            break
                        if ch == ";":
                            semi_line = k
                            break
                    if brace_line != -1 or semi_line != -1:
                        break
                    k += 1

                if semi_line != -1:
                    for ln in range(i, semi_line + 1):
                        excluded.add(ln + 1)
                    i = semi_line + 1
                    continue

                if brace_line != -1:
                    depth = 0
                    end_line = brace_line
                    for m in range(brace_line, n):
                        start_col = brace_col if m == brace_line else 0
                        for ch in lines[m][start_col:]:
                            if ch == "{":
                                depth += 1
                            elif ch == "}":
                                depth -= 1
                                if depth == 0:
                                    end_line = m
                                    break
                        if depth == 0:
                            break
                    for ln in range(i, end_line + 1):
                        excluded.add(ln + 1)
                    i = end_line + 1
                    continue
        i += 1

    return excluded


def extract_prod_functions(
    cleaned_lines: list[str],
    excluded_lines: set[int],
    rel_path: str,
    area: str,
) -> list[FunctionInfo]:
    """Extrahiert Prod-Funktionen und ihre physische Zeilenlänge (Start- bis Endzeile)."""
    functions: list[FunctionInfo] = []
    n = len(cleaned_lines)
    i = 0

    while i < n:
        lineno = i + 1
        if lineno in excluded_lines:
            i += 1
            continue
        line = cleaned_lines[i]
        m = FN_DEF_RE.search(line)
        if not m:
            i += 1
            continue

        # Ignoriere `fn`-Schlüsselwort in Typ-Signaturen (z. B. Fn-Pointer `f: fn(...)`)
        prefix = line[: m.start()]
        if prefix.rstrip().endswith((":", "->", "<", ",")):
            i += 1
            continue

        fn_name = m.group(1)
        # Finde öffnende `{` des Funktionskörpers oder `;` (Trait-Deklaration ohne Körper).
        k = i
        brace_line = -1
        brace_col = -1
        semi_found = False
        paren_depth = 0
        bracket_depth = 0
        angle_depth = 0
        while k < n and k <= i + 40:
            if (k + 1) in excluded_lines:
                break
            text = cleaned_lines[k]
            start_col = m.end() if k == i else 0
            for col in range(start_col, len(text)):
                ch = text[col]
                if ch == "(":
                    paren_depth += 1
                elif ch == ")":
                    paren_depth = max(0, paren_depth - 1)
                elif ch == "[":
                    bracket_depth += 1
                elif ch == "]":
                    bracket_depth = max(0, bracket_depth - 1)
                elif ch == "<":
                    angle_depth += 1
                elif ch == ">":
                    # `->` nicht als schließendes Generic werten
                    prev = text[col - 1] if col > 0 else ""
                    if prev != "-":
                        angle_depth = max(0, angle_depth - 1)
                elif ch == ";" and paren_depth == 0 and bracket_depth == 0:
                    semi_found = True
                    break
                elif ch == "{" and paren_depth == 0 and bracket_depth == 0:
                    brace_line = k
                    brace_col = col
                    break
            if semi_found or brace_line != -1:
                break
            k += 1

        if brace_line == -1:
            i += 1
            continue

        depth = 0
        end_line = brace_line
        for m_idx in range(brace_line, n):
            start_col = brace_col if m_idx == brace_line else 0
            for ch in cleaned_lines[m_idx][start_col:]:
                if ch == "{":
                    depth += 1
                elif ch == "}":
                    depth -= 1
                    if depth == 0:
                        end_line = m_idx
                        break
            if depth == 0:
                break

        length = end_line - i + 1
        functions.append(
            FunctionInfo(
                path=rel_path,
                area=area,
                name=fn_name,
                start_line=lineno,
                end_line=end_line + 1,
                lines=length,
            )
        )
        i = brace_line + 1

    return functions


def extract_edges_from_text(
    prod_code: str,
    rel_to_src: Path,
    known_top_modules: set[str],
) -> list[tuple[str, str]]:
    """Extrahiert gerichtete (src_mod, dst_mod)-Referenzen aus bereinigtem Prod-Code."""
    src_mod = module_for_file(rel_to_src, known_top_modules)
    parent_chain = module_parent_chain(rel_to_src, known_top_modules)
    edges: list[tuple[str, str]] = []

    # 1. crate::X
    for m in CRATE_REF_RE.finditer(prod_code):
        target = m.group(1)
        if target in known_top_modules:
            dst_mod = target
            if src_mod != dst_mod:
                edges.append((src_mod, dst_mod))

    # 2. use crate::{a, b::c, ...}
    for m in USE_CRATE_GROUP_RE.finditer(prod_code):
        body = m.group(1)
        for item in body.split(","):
            token = item.strip().split("::")[0].strip().split()[0] if item.strip() else ""
            if token in known_top_modules:
                dst_mod = token
                if src_mod != dst_mod:
                    edges.append((src_mod, dst_mod))

    # 3. Einfache super::X / super::super::X
    for m in SUPER_REF_RE.finditer(prod_code):
        levels = m.group(1).count("super::")
        target = m.group(2)
        if len(parent_chain) >= levels:
            base = parent_chain[: len(parent_chain) - levels]
            if not base:
                # Wir sind auf Crate-Root-Ebene: super::target zeigt auf ein Top-Level-Modul.
                if target in known_top_modules and src_mod != target:
                    edges.append((src_mod, target))
            else:
                dst_mod = base[0]
                if dst_mod in known_top_modules and src_mod != dst_mod:
                    edges.append((src_mod, dst_mod))

    return edges


def tarjan_sccs(nodes: set[str], adj: dict[str, set[str]]) -> list[list[str]]:
    """Bestimmt stark zusammenhängende Komponenten (SCCs) deterministisch."""
    index = 0
    indices: dict[str, int] = {}
    lowlink: dict[str, int] = {}
    stack: list[str] = []
    on_stack: set[str] = set()
    sccs: list[list[str]] = []

    def strongconnect(v: str) -> None:
        nonlocal index
        indices[v] = index
        lowlink[v] = index
        index += 1
        stack.append(v)
        on_stack.add(v)

        for w in sorted(adj.get(v, set())):
            if w not in indices:
                strongconnect(w)
                lowlink[v] = min(lowlink[v], lowlink[w])
            elif w in on_stack:
                lowlink[v] = min(lowlink[v], indices[w])

        if lowlink[v] == indices[v]:
            comp: list[str] = []
            while True:
                w = stack.pop()
                on_stack.remove(w)
                comp.append(w)
                if w == v:
                    break
            if len(comp) >= 2:
                sccs.append(sorted(comp))

    for node in sorted(nodes):
        if node not in indices:
            strongconnect(node)

    return sorted(sccs)


def analyze_store(root: Path) -> dict[str, object]:
    """Führt die vollständige Messung auf <root>/crates/contextra-store/src/ aus."""
    src_dir = root / STORE_REL
    if not src_dir.is_dir():
        raise FileNotFoundError(f"Verzeichnis nicht gefunden: {src_dir}")

    all_files = sorted(src_dir.rglob("*.rs"))
    prod_files = [
        p for p in all_files if is_prod_rs_file(p.relative_to(src_dir))
    ]

    # Bekannte Top-Level-Module aus Unterverzeichnissen und gleichnamigen .rs-Dateien.
    known_top_modules: set[str] = set()
    for p in src_dir.iterdir():
        if p.is_dir() and p.name != "tests":
            known_top_modules.add(p.name)
    for area in AREAS:
        if area != "(root)":
            known_top_modules.add(area)

    area_stats: dict[str, dict[str, int]] = {
        area: {"files": 0, "nonempty_lines": 0, "code_lines": 0}
        for area in AREAS
    }
    all_functions: list[FunctionInfo] = []
    edge_counts: dict[tuple[str, str], int] = defaultdict(int)
    tech_debt: dict[str, int] = {name: 0 for name, _ in TECH_DEBT_PATTERNS}

    for path in prod_files:
        rel_to_src = path.relative_to(src_dir)
        rel_display = (STORE_REL / rel_to_src).as_posix()
        area = area_for_file(rel_to_src)
        if area not in area_stats:
            area_stats[area] = {"files": 0, "nonempty_lines": 0, "code_lines": 0}

        raw_text = path.read_text(encoding="utf-8", errors="replace")
        raw_lines = raw_text.splitlines()
        cleaned_text = strip_comments_and_strings(raw_text)
        cleaned_lines = cleaned_text.splitlines()
        excluded_lines = find_cfg_test_lines(cleaned_text)

        area_stats[area]["files"] += 1
        prod_code_lines_text: list[str] = []

        for idx, raw_line in enumerate(raw_lines):
            lineno = idx + 1
            if lineno in excluded_lines:
                continue
            if raw_line.strip():
                area_stats[area]["nonempty_lines"] += 1
            cleaned_line = cleaned_lines[idx] if idx < len(cleaned_lines) else ""
            if cleaned_line.strip():
                area_stats[area]["code_lines"] += 1
            prod_code_lines_text.append(cleaned_line)

        prod_code = "\n".join(prod_code_lines_text)

        # Funktionen
        all_functions.extend(
            extract_prod_functions(cleaned_lines, excluded_lines, rel_display, area)
        )

        # Kanten
        for src_mod, dst_mod in extract_edges_from_text(
            prod_code, rel_to_src, known_top_modules
        ):
            edge_counts[(src_mod, dst_mod)] += 1

        # Tech-Debt
        for key, pattern in TECH_DEBT_PATTERNS:
            tech_debt[key] += len(pattern.findall(prod_code))

    # Summen
    totals = {
        "files": sum(v["files"] for v in area_stats.values()),
        "nonempty_lines": sum(v["nonempty_lines"] for v in area_stats.values()),
        "code_lines": sum(v["code_lines"] for v in area_stats.values()),
    }

    # Funktionen >= 100 / >= 150
    funcs_ge_100 = [f for f in all_functions if f.lines >= 100]
    funcs_ge_150 = [f for f in all_functions if f.lines >= 150]
    funcs_sorted = sorted(
        funcs_ge_100, key=lambda f: (-f.lines, f.path, f.start_line, f.name)
    )
    top_15 = [
        {
            "lines": f.lines,
            "area": f.area,
            "path": f.path,
            "name": f.name,
            "start_line": f.start_line,
            "end_line": f.end_line,
        }
        for f in funcs_sorted[:15]
    ]

    # Kanten, Aufwärtskanten & Zyklen
    adj: dict[str, set[str]] = defaultdict(set)
    nodes: set[str] = set()
    upward_edges: list[dict[str, object]] = []
    edge_list: list[dict[str, object]] = []

    for (src, dst), count in sorted(edge_counts.items()):
        nodes.add(src)
        nodes.add(dst)
        adj[src].add(dst)
        is_upward = (
            src in LAYER_ORDER
            and dst in LAYER_ORDER
            and LAYER_ORDER[src] < LAYER_ORDER[dst]
        )
        entry = {"from": src, "to": dst, "count": count, "upward": is_upward}
        edge_list.append(entry)
        if is_upward:
            upward_edges.append(entry)

    bidirectional_pairs: list[dict[str, object]] = []
    seen_pairs: set[tuple[str, str]] = set()
    for (src, dst) in sorted(edge_counts.keys()):
        pair = (min(src, dst), max(src, dst))
        if pair in seen_pairs:
            continue
        if (dst, src) in edge_counts:
            seen_pairs.add(pair)
            bidirectional_pairs.append(
                {
                    "a": pair[0],
                    "b": pair[1],
                    "a_to_b": edge_counts[(pair[0], pair[1])],
                    "b_to_a": edge_counts[(pair[1], pair[0])],
                }
            )

    sccs = tarjan_sccs(nodes, adj)

    # Sortierte Bereichs-Ausgabe (feste AREAS-Reihenfolge, danach weitere alphabetisch)
    ordered_areas: list[dict[str, object]] = []
    for area in AREAS:
        if area in area_stats:
            st = area_stats[area]
            ordered_areas.append({"area": area, **st})
    for area in sorted(a for a in area_stats if a not in AREAS):
        st = area_stats[area]
        ordered_areas.append({"area": area, **st})

    return {
        "target": STORE_REL.as_posix(),
        "totals": totals,
        "areas": ordered_areas,
        "functions": {
            "count_ge_100": len(funcs_ge_100),
            "count_ge_150": len(funcs_ge_150),
            "top_15": top_15,
        },
        "dependencies": {
            "layer_order": LAYER_ORDER,
            "total_unique_edges": len(edge_list),
            "total_references": sum(e["count"] for e in edge_list),
            "upward_unique_edges": len(upward_edges),
            "upward_references": sum(e["count"] for e in upward_edges),
            "bidirectional_pairs": bidirectional_pairs,
            "scc_cycles": sccs,
            "upward_edges": upward_edges,
            "edges": edge_list,
        },
        "tech_debt": tech_debt,
    }


def format_text(report: dict[str, object]) -> str:
    """Formatiert den Bericht als kompakte, lesbare Tabelle."""
    out: list[str] = []
    out.append(f"=== Store-Budget: {report['target']} ===")
    out.append("")
    out.append("1) Zeilen & Dateien je Bereich (ohne tests/, tests.rs, *_tests.rs, #[cfg(test)])")
    out.append(f"  {'Bereich':<12} {'Dateien':>8} {'Nichtleer':>11} {'Prod-Code':>11}")
    out.append(f"  {'-' * 12} {'-' * 8} {'-' * 11} {'-' * 11}")
    for row in report["areas"]:
        out.append(
            f"  {row['area']:<12} {row['files']:>8} {row['nonempty_lines']:>11} {row['code_lines']:>11}"
        )
    tot = report["totals"]
    out.append(f"  {'-' * 12} {'-' * 8} {'-' * 11} {'-' * 11}")
    out.append(
        f"  {'GESAMT':<12} {tot['files']:>8} {tot['nonempty_lines']:>11} {tot['code_lines']:>11}"
    )

    funcs = report["functions"]
    out.append("")
    out.append(
        f"2) Prod-Funktionen: >=100 Zeilen: {funcs['count_ge_100']} | >=150 Zeilen: {funcs['count_ge_150']}"
    )
    out.append(f"  Top-15 (>= 100 Zeilen):")
    for idx, fn in enumerate(funcs["top_15"], start=1):
        out.append(
            f"  {idx:>2}. {fn['lines']:>4} Z.  {fn['name']}  ({fn['path']}:{fn['start_line']}-{fn['end_line']})"
        )

    deps = report["dependencies"]
    out.append("")
    out.append(
        "3) Modulkanten (crate::X & super::): "
        f"{deps['total_unique_edges']} Kanten ({deps['total_references']} Bezüge) | "
        f"Aufwärts: {deps['upward_unique_edges']} Kanten ({deps['upward_references']} Bezüge) | "
        f"Bidirektional: {len(deps['bidirectional_pairs'])} | "
        f"SCC-Zyklen: {len(deps['scc_cycles'])}"
    )
    if deps["upward_edges"]:
        out.append("  Aufwärtskanten (nach Ziel-Schichtordnung io_seam<manifest<sstable<wal<txn<compaction<erasure<lsm):")
        for e in deps["upward_edges"]:
            out.append(f"    {e['from']} -> {e['to']}: {e['count']}")
    if deps["bidirectional_pairs"]:
        out.append("  Bidirektionale Kantenpaare:")
        for p in deps["bidirectional_pairs"]:
            out.append(
                f"    {p['a']} <-> {p['b']} ({p['a_to_b']} / {p['b_to_a']})"
            )
    if deps["scc_cycles"]:
        out.append("  SCC-Zyklen:")
        for comp in deps["scc_cycles"]:
            out.append(f"    {' <-> '.join(comp)}")

    debt = report["tech_debt"]
    out.append("")
    out.append("4) Tech-Debt-Metriken (reiner Prod-Code ohne Kommentare/Strings/#[cfg(test)])")
    for key, val in debt.items():
        out.append(f"  {key:<16}: {val}")

    return "\n".join(out)


def self_test() -> None:
    """Prüft Kommentar-/String-Abgrenzung, #[cfg(test)]-Ausschluss, Funktionen, Debt & Kanten."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        src = root / STORE_REL
        (src / "wal").mkdir(parents=True)
        (src / "lsm").mkdir(parents=True)
        (src / "tests").mkdir(parents=True)
        (src / "io_seam").mkdir(parents=True)

        # 1. Ausgeschlossene Testdateien
        (src / "tests" / "ignored.rs").write_text(
            "fn t() { tokio::spawn(async {}); }\n" * 10, encoding="utf-8"
        )
        (src / "lsm" / "foo_tests.rs").write_text(
            "fn t() { let _ = u64::MAX; }\n", encoding="utf-8"
        )
        (src / "wal" / "tests.rs").write_text(
            "fn t() { let _ = csg2(); }\n", encoding="utf-8"
        )

        # 2. WAL: Kommentar, verschachtelter Blockkommentar, String mit Code-Tokens, Aufwärtskante zu lsm
        wal_body = "\n".join(
            [
                "// tokio::main async fn fake() { }",
                "/* outer /* inner { } */ still comment */",
                "use crate::lsm::Engine;",
                "#[allow(dead_code)]",
                "pub async fn long_fn() {",
                '    let s = "tokio .await } // not a comment";',
                "    let m = u64::MAX;",
            ]
            + ["    let x = 1;"] * 145
            + [
                "    helper().await;",
                "}",
                "#[cfg(test)]",
                "mod tests {",
                "    fn inside_test() {",
                "        let _ = tokio::runtime::Runtime::new();",
                "        let _ = Csg2::default();",
                "    }",
                "}",
                "#[cfg(all(test, not(contextra_loom)))]",
                "#[allow(clippy::unwrap_used)]",
                "mod extra_tests {",
                "    fn long_test_fn() {",
            ]
            + ["        let _ = 1;"] * 120
            + [
                "        let _ = tokio::runtime::Runtime::new();",
                "    }",
                "}",
            ]
        )
        (src / "wal" / "mod.rs").write_text(wal_body + "\n", encoding="utf-8")

        # 3. LSM: Rückkante zu wal (erzeugt Bidirektional + SCC-Zyklus)
        (src / "lsm" / "mod.rs").write_text(
            "use crate::wal::long_fn;\n"
            "use crate::io_seam::Env;\n"
            "pub fn use_wal() { let _ = RankedMutex::new(0); let _ = CSG2; }\n"
            "#[cfg(any(test, feature = \"test-hooks\"))]\n"
            "mod hooks { pub fn hook() {} }\n",
            encoding="utf-8",
        )

        # 4. io_seam: super::-Bezug auf wal (unten -> oben, nicht-existierender Testbezug)
        (src / "io_seam" / "mod.rs").write_text(
            "use super::wal::long_fn;\n"
            "pub fn seam() {}\n",
            encoding="utf-8",
        )

        report = analyze_store(root)
        tot = report["totals"]
        assert tot["files"] == 3, f"Erwartet 3 Prod-Dateien, got {tot['files']}"

        # Funktion: 1 Funktion mit >= 150 Zeilen
        funcs = report["functions"]
        assert funcs["count_ge_100"] == 1, f"Erwartet 1 fn >=100, got {funcs}"
        assert funcs["count_ge_150"] == 1, f"Erwartet 1 fn >=150, got {funcs}"
        assert funcs["top_15"][0]["name"] == "long_fn"

        # Tech-Debt: Kommentare, Strings und #[cfg(test)] dürfen NICHT gezählt werden
        debt = report["tech_debt"]
        assert debt["tokio"] == 0, f"tokio sollte 0 sein, got {debt}"
        assert debt["async_fn"] == 1, f"async_fn sollte 1 sein, got {debt}"
        assert debt["dot_await"] == 1, f"dot_await sollte 1 sein, got {debt}"
        assert debt["u64_max"] == 1, f"u64_max sollte 1 sein, got {debt}"
        assert debt["allow_attr"] == 1, f"allow_attr sollte 1 sein, got {debt}"
        assert debt["RankedMutex"] == 1, f"RankedMutex sollte 1 sein, got {debt}"
        assert debt["csg2"] == 1, f"csg2 sollte 1 sein (CSG2, nicht Csg2 im Test), got {debt}"

        # Kanten: wal -> lsm (aufwärts), lsm -> wal (abwärts), io_seam -> wal (super::, aufwärts)
        deps = report["dependencies"]
        edge_set = {(e["from"], e["to"]) for e in deps["edges"]}
        assert ("wal", "lsm") in edge_set, f"wal->lsm fehlt: {edge_set}"
        assert ("lsm", "wal") in edge_set, f"lsm->wal fehlt: {edge_set}"
        assert ("io_seam", "wal") in edge_set, f"io_seam->wal fehlt: {edge_set}"
        assert deps["upward_unique_edges"] == 2, f"Erwartet 2 Aufwärtskanten, got {deps}"
        assert deps["scc_cycles"] == [["io_seam", "lsm", "wal"]], (
            f"Erwartet SCC [io_seam, lsm, wal], got {deps['scc_cycles']}"
        )

        # is_cfg_test_attr-Grenzfälle
        assert is_cfg_test_attr("#[cfg(test)]")
        assert is_cfg_test_attr("#[cfg(all(test, not(contextra_loom)))]")
        assert not is_cfg_test_attr('#[cfg(any(test, feature = "test-hooks"))]')
        assert not is_cfg_test_attr('#[cfg(all(not(contextra_loom), any(test, feature = "test-hooks")))]')
        assert not is_cfg_test_attr("#[cfg(all(not(test), debug_assertions))]")

    print("store_budget: self-test ok")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="Maschinenlesbare JSON-Ausgabe")
    parser.add_argument("--self-test", action="store_true", help="Eingebauten Selbsttest ausführen")
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="Workspace-Wurzelverzeichnis",
    )
    args = parser.parse_args()

    if args.self_test:
        self_test()
        return 0

    report = analyze_store(args.root)
    try:
        if args.json:
            print(json.dumps(report, indent=2, ensure_ascii=False))
        else:
            print(format_text(report))
    except BrokenPipeError:
        return 0
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
