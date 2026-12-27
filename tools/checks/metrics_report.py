#!/usr/bin/env python3
"""Monatliche Kernmetriken (3 Zahlen):

1. Produktcode-Zeilen ohne Testkit, Benchmarks, tests/, benches/ und fuzz/
2. Anzahl Produktcode-Dateien über 1.000 Zeilen
3. Offene Befunde zur Löschkette in BACKLOG.md (Abschnitt „Löschkette“ / AP0–AP8)
"""
from __future__ import annotations

import json
import re
import sys
from pathlib import Path

SKIP_DIRS = {"tests", "benches", "fuzz"}
SKIP_CRATES = {"contextra-testkit", "contextra-bench"}


def measure_code(root: Path) -> tuple[int, int]:
    total_lines = 0
    over_1000 = 0
    for path in sorted(root.glob("crates/*/src/**/*.rs")):
        rel = path.relative_to(root)
        parts = rel.parts
        if parts[1] in SKIP_CRATES:
            continue
        if any(p in SKIP_DIRS for p in parts[3:-1]):
            continue
        if rel.name == "tests.rs" or rel.name.endswith("_tests.rs"):
            continue
        with path.open("r", encoding="utf-8", errors="replace") as fh:
            lines = sum(1 for _ in fh)
        total_lines += lines
        if lines > 1000:
            over_1000 += 1
    return total_lines, over_1000


def count_open_erasure_findings(root: Path) -> int:
    backlog = root / "BACKLOG.md"
    if not backlog.exists():
        return -1
    text = backlog.read_text(encoding="utf-8")
    # Zeilen F1..F9 in der Tabelle „Löschkette“ zählen, sofern nicht vollständig erledigt
    in_section = False
    open_count = 0
    for line in text.splitlines():
        if line.startswith("## Löschkette"):
            in_section = True
            continue
        if in_section and line.startswith("## "):
            break
        if in_section and re.match(r"^\|\s*F\d+\s*\|", line):
            lower = line.lower()
            if "erledigt" in lower and "offen" not in lower and "rest " not in lower and "ungeprüft" not in lower:
                continue
            open_count += 1
    return open_count


def main() -> int:
    root = Path(__file__).resolve().parents[2]
    total_lines, over_1000 = measure_code(root)
    open_erasure = count_open_erasure_findings(root)
    data = {
        "prod_loc_ohne_testkit_bench": total_lines,
        "dateien_ueber_1000_zeilen": over_1000,
        "offene_befunde_loeschkette": open_erasure,
    }
    if "--json" in sys.argv:
        print(json.dumps(data, indent=2, ensure_ascii=False))
    else:
        print(f"Produktcode-Zeilen (ohne Testkit/Benchmarks/Tests): {total_lines}")
        print(f"Produktcode-Dateien > 1.000 Zeilen:                 {over_1000}")
        print(f"Offene Befunde Löschkette (BACKLOG.md F-Tabelle):   {open_erasure}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
