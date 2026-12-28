#!/usr/bin/env python3
"""
dead_code_pruner.py - Symbole in crates/*/src ohne produktiven Nutzer (`ctx.py toter-code`).

Nutzer zaehlen im ganzen Workspace (crates, benchmarks, tests, tools, examples, fuzz). Drei Gruppen:
ohne Nutzer, nur von Tests/Benches genutzt, nur re-exportiert.

Abgleich nur ueber Namen, ohne Typaufloesung: gleichnamige Symbole verdecken sich gegenseitig, die Liste
ist also eher zu kurz als zu lang. Jeder Treffer ist ein Kandidat, kein Loeschbeweis (Makros, FFI,
oeffentliche API fuer Fremdnutzer).
"""

from __future__ import annotations

import argparse
import json
import re
from collections import Counter
from pathlib import Path

GRUPPEN = ("ohne_nutzer", "nur_tests", "nur_reexport")
WURZELN = ("crates", "benchmarks", "tests", "tools")
TESTORDNER = {"tests", "benches", "fuzz", "examples"}

# Kommentare und Literale in einem Durchgang, damit `b'"'` oder `//` in Strings nichts verschlucken.
LITERAL = re.compile(r'//[^\n]*|/\*.*?\*/|\bb?r(#*)".*?"\1|b?"(?:\\.|[^"\\])*"|b?\'(?:\\.|[^\\\'\n])\'', re.S)
# Namen, die nur in Strings stehen und trotzdem Aufrufe sind: serde-Attribute und `format!("{NAME}")`.
ATTR_REF = re.compile(r'\b(?:default|with|serialize_with|deserialize_with|skip_serializing_if)\s*=\s*"([\w:]+)"')
FORMAT_REF = re.compile(r"\{([A-Za-z_]\w*)[:}]")
TEST_ATTR = re.compile(r"#\[(?:cfg\((?:all\()?test\b|(?:\w+::)?test\b|bench\b)[^\]]*\]|\bproptest!")
DECL = re.compile(r"\b(?:fn|struct|enum|trait|type|static(?:\s+mut)?|const(?!\s+fn\b))\s+([A-Za-z_]\w*)")
USE = re.compile(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?use\s[^;]*;", re.M)
IMPL = re.compile(r"^[ \t]*(?:unsafe\s+)?impl\b[^{;]*", re.M)
WORT = re.compile(r"\b[A-Za-z_]\w*")


def block_end(code: str, start: int) -> int:
    """Ende des Elements ab `start`: passende Klammer des ersten Blocks oder das erste `;` davor."""
    depth, nested, inner = 0, False, 0
    for i in range(start, len(code)):
        c = code[i]
        if c in "([":
            inner += 1
        elif c in ")]":
            inner -= 1
        elif c == "{":
            depth, nested = depth + 1, True
        elif c == "}":
            depth -= 1
            if nested and depth == 0:
                return i + 1
        elif c == ";" and not nested and inner == 0:
            return i + 1
    return len(code)


def spans(code: str, pattern: re.Pattern) -> list:
    return [(m.start(), block_end(code, m.end())) for m in pattern.finditer(code)]


def inside(pos: int, ranges: list) -> bool:
    return any(a <= pos < b for a, b in ranges)


def analyze(root: Path) -> dict:
    files, strings_refs = {}, Counter()
    for top in WURZELN:
        for path in sorted((root / top).rglob("*.rs")):
            rel = path.relative_to(root)
            if any(part.startswith("target") for part in rel.parts):
                continue
            text = path.read_text(encoding="utf-8", errors="ignore")
            strings_refs.update(n.split("::")[-1] for n in ATTR_REF.findall(text))

            def blank(m: re.Match) -> str:
                if not m[0].startswith("/"):
                    strings_refs.update(FORMAT_REF.findall(m[0]))
                return re.sub(r"[^\n]", " ", m[0])

            files[rel] = LITERAL.sub(blank, text)

    test_files = set()
    for rel, code in files.items():
        if TESTORDNER & set(rel.parts) or re.search(r"(^|_)tests?\.rs$", rel.name) or "#![cfg(test)]" in code:
            test_files.add(rel)
        # `#[cfg(test)] mod x;` macht die ganze Datei x zu Testcode.
        for name in re.findall(r"#\[cfg\((?:all\()?test\b[^\]]*\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;", code):
            base = rel.parent if rel.name in ("lib.rs", "main.rs", "mod.rs") else rel.parent / rel.stem
            test_files.update(r for r in files if r == base / f"{name}.rs" or (base / name) in r.parents)

    uses = {"prod": Counter(), "test": Counter(), "reexport": Counter()}
    decls = []
    for rel, code in files.items():
        tests = spans(code, TEST_ATTR)
        imports = [m.span() for m in USE.finditer(code)]
        headers = [m.span() for m in IMPL.finditer(code)]
        trait_impls = [(m.start(), block_end(code, m.start())) for m in IMPL.finditer(code)
                       if re.search(r"\bfor\b", m[0])]
        own = {}
        for m in DECL.finditer(code):
            own[m.start(1)] = m[1]
            crate = rel.parts[1] if rel.parts[0] == "crates" and len(rel.parts) > 3 and rel.parts[2] == "src" else None
            attrs = code[max(code.rfind("}", 0, m.start()), code.rfind(";", 0, m.start())) + 1:m.start()]
            if (crate and rel not in test_files and len(m[1]) > 2 and not m[1].startswith("_") and m[1] != "main"
                    and "no_mangle" not in attrs and not inside(m.start(), tests)
                    and not inside(m.start(), trait_impls)):
                decls.append((crate, m[1], str(rel), code.count("\n", 0, m.start()) + 1))
        for m in WORT.finditer(code):
            pos = m.start()
            if pos in own:
                continue
            # `impl Name` und `impl X for Name` sind keine Nutzung von Name.
            if inside(pos, headers) and re.search(r"(?:\bimpl(?:<[^{]*?>)?|\bfor)\s+(?:\w+::)*$", code[max(0, pos - 120):pos]):
                continue
            kind = "test" if rel in test_files or inside(pos, tests) else "reexport" if inside(pos, imports) else "prod"
            # Ein Import im Test oder ein privates `use` im Produktcode ist selbst noch kein Aufruf.
            uses[kind][m[0]] += 1
    uses["prod"].update(strings_refs)

    result: dict = {}
    for crate, name, file, line in decls:
        if uses["prod"][name]:
            continue
        group = "nur_tests" if uses["test"][name] else "nur_reexport" if uses["reexport"][name] else "ohne_nutzer"
        result.setdefault(crate, {g: [] for g in GRUPPEN})[group].append({"name": name, "file": file, "line": line})
    return result


def main() -> None:
    ap = argparse.ArgumentParser(description="Symbole ohne produktiven Nutzer, je Crate in drei Gruppen")
    ap.add_argument("--workspace", default=".", help="Workspace-Wurzel")
    ap.add_argument("--crate", help="nur dieses Crate ausgeben (Nutzer zaehlen weiter im ganzen Workspace)")
    ap.add_argument("--json", action="store_true", help="JSON auf stdout")
    ap.add_argument("--output-dir", default="target/reports/diagnostics")
    args = ap.parse_args()

    root = Path(args.workspace).resolve()
    result = analyze(root)
    if args.crate:
        result = {k: v for k, v in result.items() if k == args.crate}
    out = root / args.output_dir
    out.mkdir(parents=True, exist_ok=True)
    (out / "dead_code_analysis.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    table = ["| Crate | ohne Nutzer | nur Tests/Benches | nur Re-Export |", "|---|---:|---:|---:|"]
    details = []
    for crate, groups in sorted(result.items()):
        table.append(f"| `{crate}` | " + " | ".join(str(len(groups[g])) for g in GRUPPEN) + " |")
        details += [f"\n## `{crate}`"] + [f"- {g}: `{c['name']}` ({c['file']}:{c['line']})"
                                         for g in GRUPPEN for c in groups[g]]
    (out / "DEAD_CODE_ANALYSIS.md").write_text("\n".join(["# Symbole ohne produktiven Nutzer", ""] + table + details) + "\n",
                                               encoding="utf-8")
    print(json.dumps(result, indent=2) if args.json else "\n".join(table + [f"\nListen: {out / 'DEAD_CODE_ANALYSIS.md'}"]))


if __name__ == "__main__":
    main()
