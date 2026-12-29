#!/usr/bin/env python3
"""
zero_panic_analyzer.py - Mikrofeingranulare Analyse von Panik- und Abbruchmustern in Rust-Code.

Untersucht Produktiv- und Testpfade auf:
- unwrap(), expect()
- panic!(), todo!(), unimplemented!(), unreachable!(), assert!()

Unterstützt automatisches Speichern von Berichten (Markdown und JSON) für Coding-Agenten.
"""

import os
import sys
import re
import json
import argparse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bench"))
from bench_lib.testparse import test_only_modules  # noqa: E402
from bench_lib.workspace import mask_rust_noise  # noqa: E402

PANIC_PATTERNS = {
    "unwrap": re.compile(r'\.unwrap\s*\('),
    "expect": re.compile(r'\.expect\s*\('),
    "panic": re.compile(r'\bpanic!\s*\('),
    "todo": re.compile(r'\btodo!\s*\('),
    "unimplemented": re.compile(r'\bunimplemented!\s*\('),
    "unreachable": re.compile(r'\bunreachable!\s*\('),
    "assert": re.compile(r'\b(assert|assert_eq|assert_ne)!\s*\('),
}

# Nur im Testbuild uebersetzt (`cfg(any(test, ..))` zaehlt bewusst als Produktion).
TEST_ATTR = re.compile(r'#\[(?:test\]|cfg\(\s*(?:all\(\s*)?test\b[^\]]*\])')
# Zur Compilezeit ausgewertet, kann nie zur Laufzeit paniken.
CONST_ASSERT = re.compile(r'\bconst\s+_\s*:\s*\(\)\s*=|\bconst\s*(?=\{)')


def item_end(code: str, start: int) -> int:
    """Ende des Items ab `start` in maskiertem Code: erstes `;` auf Tiefe 0 oder schliessende `}`."""
    depth = braces = 0
    for i in range(start, len(code)):
        c = code[i]
        if c in "([":
            depth += 1
        elif c in ")]":
            depth -= 1
        elif c == "{":
            braces += 1
        elif c == "}":
            braces -= 1
            if braces <= 0 and depth == 0:
                # `const _: () = { .. };` und `use a::{..};` enden erst am Semikolon.
                return i + 1
        elif c == ";" and depth == 0 and braces == 0:
            return i + 1
    return len(code)


def spans(code: str, pattern: re.Pattern) -> list:
    return [(m.start(), item_end(code, m.end())) for m in pattern.finditer(code)]

def is_test_or_mock_path(filepath: str) -> bool:
    norm = filepath.replace("\\", "/")
    parts = norm.split("/")
    if "tests" in parts or "benches" in parts or "examples" in parts or "fuzz" in parts:
        return True
    if parts[-1] == "tests.rs" or norm.endswith("_test.rs") or norm.endswith("_tests.rs") or norm.endswith("test_util.rs") or norm.endswith("mock.rs"):
        return True
    return False

def scan_rust_file(filepath: Path, test_only: frozenset = frozenset()):
    rel_path = str(filepath)
    is_test_file = is_test_or_mock_path(rel_path) or filepath in test_only or any(p in test_only for p in filepath.parents)

    findings = []
    try:
        with open(filepath, "r", encoding="utf-8", errors="ignore") as f:
            code = mask_rust_noise(f.read())
    except Exception as e:
        return {"file": rel_path, "error": str(e), "findings": []}

    test_spans = spans(code, TEST_ATTR)
    const_spans = spans(code, CONST_ASSERT)
    offset = 0
    for line_num, line in enumerate(code.split("\n"), 1):
        for kind, pat in PANIC_PATTERNS.items():
            match = pat.search(line)
            if not match:
                continue
            pos = offset + match.start()
            if any(a <= pos < b for a, b in const_spans):
                continue
            findings.append({
                "line": line_num,
                "kind": kind,
                "pattern": match.group(0),
                "code_snippet": line.strip()[:120],
                "in_test_context": is_test_file or any(a <= pos < b for a, b in test_spans),
            })
        offset += len(line) + 1

    return {
        "file": rel_path,
        "is_test_file": is_test_file,
        "findings": findings,
    }

def analyze_crate(crate_dir: Path):
    crate_name = crate_dir.name
    src_dir = crate_dir / "src"
    if not src_dir.exists():
        return None

    results = {
        "crate": crate_name,
        "path": str(crate_dir),
        "total_files": 0,
        "prod_files": 0,
        "findings_prod": [],
        "findings_test": [],
        "summary": {
            "prod_unwrap": 0,
            "prod_expect": 0,
            "prod_panic": 0,
            "prod_todo": 0,
            "prod_unimplemented": 0,
            "prod_unreachable": 0,
            "prod_assert": 0,
            "test_panics": 0,
        }
    }

    test_only = frozenset(test_only_modules(sorted(src_dir.rglob("*.rs"))))
    for rs_file in crate_dir.rglob("*.rs"):
        # Skip target/
        if "target" in rs_file.parts:
            continue
        results["total_files"] += 1
        res = scan_rust_file(rs_file, test_only)
        if not res["is_test_file"]:
            results["prod_files"] += 1

        for f in res["findings"]:
            entry = {
                "file": res["file"],
                "line": f["line"],
                "kind": f["kind"],
                "code": f["code_snippet"]
            }
            if f["in_test_context"]:
                results["findings_test"].append(entry)
                results["summary"]["test_panics"] += 1
            else:
                results["findings_prod"].append(entry)
                key = f"prod_{f['kind']}"
                if key in results["summary"]:
                    results["summary"][key] += 1

    return results

def prod_count(report):
    return sum(v for k, v in report["summary"].items() if k.startswith("prod_"))


def check_baseline(path, reports, write):
    """Panic-Ratchet: je Crate darf die Zahl der Produktivtreffer nur sinken."""
    baseline = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}
    if write:
        for rep in reports:
            baseline[rep["crate"]] = prod_count(rep)
        path.write_text(json.dumps(baseline, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        return 0
    failed = 0
    for rep in reports:
        allowed = baseline.get(rep["crate"], 0)
        actual = prod_count(rep)
        if actual > allowed:
            failed = 1
            print(f"[FAIL] Panic-Ratchet {rep['crate']}: {actual} > {allowed}")
            for f in rep["findings_prod"]:
                print(f"  {f['file']}:{f['line']} {f['kind']}")
        else:
            print(f"ok: Panic-Ratchet {rep['crate']}: {actual} <= {allowed}")
    return failed


def main():
    parser = argparse.ArgumentParser(description="Zero-Panic Analyzer for Rust Codebase")
    parser.add_argument("--workspace", default=".", help="Workspace root")
    parser.add_argument("--crate", default=None, help="Specific crate to check")
    parser.add_argument("--json", action="store_true", help="Output JSON directly to stdout")
    parser.add_argument("--output-dir", default="target/reports/diagnostics", help="Output directory for reports")
    parser.add_argument("--fail-on-prod", action="store_true", help="Exit code 1 if production panics found")
    parser.add_argument("--baseline", default=None, help="Ratchet: fail if a crate exceeds its recorded count")
    parser.add_argument("--write-baseline", action="store_true", help="Record current counts in --baseline")
    args = parser.parse_args()

    workspace_root = Path(args.workspace).resolve()
    crates_dir = workspace_root / "crates"
    output_dir = workspace_root / args.output_dir

    target_crates = []
    if args.crate:
        target_crates.append(crates_dir / args.crate)
    else:
        target_crates = sorted([p for p in crates_dir.iterdir() if p.is_dir() and (p / "Cargo.toml").exists()])

    all_reports = []
    total_prod_violations = 0

    for c in target_crates:
        res = analyze_crate(c)
        if res:
            all_reports.append(res)
            total_prod_violations += sum(res["summary"][k] for k in res["summary"] if k.startswith("prod_"))

    if args.baseline:
        sys.exit(check_baseline(workspace_root / args.baseline, all_reports, args.write_baseline))

    # Write Markdown Document
    output_dir.mkdir(parents=True, exist_ok=True)
    md_path = output_dir / "ZERO_PANIC_AUDIT.md"
    json_path = output_dir / "zero_panic_audit.json"

    with open(json_path, "w", encoding="utf-8") as jf:
        json.dump(all_reports, jf, indent=2)

    with open(md_path, "w", encoding="utf-8") as mf:
        mf.write("# Zero-Panic Audit Report\n\n")
        mf.write(f"> Generiert automatisch durch `tools/audit/zero_panic_analyzer.py`.\n")
        mf.write(f"> Workspace Root: `{workspace_root}`\n")
        mf.write(f"> Gesamte gefundene Produktivcode-Verletzungen: **{total_prod_violations}**\n\n")

        mf.write("## Crate Übersicht (Produktivpfade)\n\n")
        mf.write("| Crate | Prod unwrap | Prod expect | Prod panic | Prod todo | Prod assert | Test Findings |\n")
        mf.write("|---|---|---|---|---|---|---|\n")
        for rep in all_reports:
            s = rep["summary"]
            mf.write(f"| `{rep['crate']}` | {s['prod_unwrap']} | {s['prod_expect']} | {s['prod_panic']} | {s['prod_todo']} | {s['prod_assert']} | {s['test_panics']} |\n")

        if total_prod_violations > 0:
            mf.write("\n## Detaillierte Produktiv-Fundstellen\n\n")
            for rep in all_reports:
                if rep["findings_prod"]:
                    mf.write(f"### `{rep['crate']}`\n\n")
                    for finding in rep["findings_prod"]:
                        mf.write(f"- `{finding['file']}:{finding['line']}` [{finding['kind']}]: `{finding['code']}`\n")

    if args.json:
        print(json.dumps(all_reports, indent=2))
    else:
        print(f"Zero-Panic Audit abgeschlossen:")
        print(f" - Geprüfte Crates: {len(all_reports)}")
        print(f" - Prod-Verstöße: {total_prod_violations}")
        print(f" - Markdown-Report: {md_path}")
        print(f" - JSON-Daten: {json_path}")

    if args.fail_on_prod and total_prod_violations > 0:
        sys.exit(1)

if __name__ == "__main__":
    main()
