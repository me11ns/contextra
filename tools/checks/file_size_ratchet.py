#!/usr/bin/env python3
"""CI-Gate: Dateigrößen-Ratsche für Rust-Produktcode.

Neue Dateien unter ``crates/*/src/**/*.rs`` (ohne ``contextra-testkit`` und reine
``*_tests.rs``/``tests.rs``-Dateien) dürfen höchstens ``MAX_NEW_FILE_LINES`` Zeilen haben.
Bereits größere Bestandsdateien stehen in ``tools/checks/file_size_baseline.txt`` und dürfen
nicht weiter wachsen. Das Limit darf nur schrumpfen.
"""
from __future__ import annotations

import argparse
import sys
import tempfile
from pathlib import Path

MAX_NEW_FILE_LINES = 1000
EXCLUDED_CRATES = {"contextra-testkit"}
BASELINE_NAME = "tools/checks/file_size_baseline.txt"


def is_checked_file(rel: Path) -> bool:
    """Prüft, ob eine relative Datei der Dateigrößen-Ratsche unterliegt."""
    parts = rel.parts
    if len(parts) < 4 or parts[0] != "crates" or parts[2] != "src":
        return False
    if parts[1] in EXCLUDED_CRATES:
        return False
    if rel.suffix != ".rs":
        return False
    if "tests" in parts[3:-1]:
        return False
    if rel.name == "tests.rs" or rel.name.endswith("_tests.rs"):
        return False
    return True


def count_lines(path: Path) -> int:
    with path.open("r", encoding="utf-8", errors="replace") as fh:
        return sum(1 for _ in fh)


def load_baseline(baseline_path: Path) -> dict[str, int]:
    entries: dict[str, int] = {}
    if not baseline_path.exists():
        return entries
    for raw in baseline_path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        limit_str, rel_path = line.split(None, 1)
        entries[rel_path] = int(limit_str)
    return entries


def collect_sizes(root: Path) -> dict[str, int]:
    sizes: dict[str, int] = {}
    for path in sorted(root.glob("crates/*/src/**/*.rs")):
        rel = path.relative_to(root)
        if not is_checked_file(rel):
            continue
        sizes[rel.as_posix()] = count_lines(path)
    return sizes


def check(root: Path, baseline_path: Path, max_new: int = MAX_NEW_FILE_LINES) -> list[str]:
    sizes = collect_sizes(root)
    if not sizes:
        raise SystemExit(f"Gate-Fehler: keine Quelldateien unter {root}")
    baseline = load_baseline(baseline_path)
    violations: list[str] = []

    for rel, lines in sorted(sizes.items()):
        if rel in baseline:
            limit = baseline[rel]
            if lines > limit:
                violations.append(
                    f"{rel}: {lines} Zeilen > Ratschen-Limit {limit} (+{lines - limit})"
                )
        elif lines > max_new:
            violations.append(
                f"{rel}: {lines} Zeilen > Limit für neue Dateien ({max_new})"
            )

    return violations


def write_baseline(root: Path, baseline_path: Path, max_new: int = MAX_NEW_FILE_LINES) -> int:
    sizes = collect_sizes(root)
    oversized = sorted(
        ((lines, rel) for rel, lines in sizes.items() if lines > max_new),
        key=lambda item: (-item[0], item[1]),
    )
    out = [
        "# Dateigrößen-Ratsche (Produktcode ohne contextra-testkit und *_tests.rs/tests.rs).",
        f"# Neue Dateien: max. {max_new} Zeilen. Bestehende Einträge dürfen nur schrumpfen.",
    ]
    for lines, rel in oversized:
        out.append(f"{lines} {rel}")
    baseline_path.write_text("\n".join(out) + "\n", encoding="utf-8")
    return len(oversized)


def self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        src = root / "crates" / "demo" / "src"
        src.mkdir(parents=True)
        baseline = root / "baseline.txt"

        # Grün: kleine neue Datei
        (src / "small.rs").write_text("fn a() {}\n" * 10, encoding="utf-8")
        # Grün: Testdatei darf groß sein
        (src / "big_tests.rs").write_text("fn t() {}\n" * 1200, encoding="utf-8")
        # Grün: Bestandsdatei innerhalb des Limits
        (src / "legacy.rs").write_text("fn l() {}\n" * 1100, encoding="utf-8")
        baseline.write_text("1100 crates/demo/src/legacy.rs\n", encoding="utf-8")
        assert check(root, baseline) == [], "Erwartet grün"

        # Rot: Bestandsdatei wächst
        (src / "legacy.rs").write_text("fn l() {}\n" * 1101, encoding="utf-8")
        errs = check(root, baseline)
        assert len(errs) == 1 and "legacy.rs" in errs[0], f"Erwartet rot für legacy: {errs}"

        # Rot: neue Datei überschreitet Limit
        (src / "legacy.rs").write_text("fn l() {}\n" * 1100, encoding="utf-8")
        (src / "new_huge.rs").write_text("fn n() {}\n" * 1001, encoding="utf-8")
        errs = check(root, baseline)
        assert len(errs) == 1 and "new_huge.rs" in errs[0], f"Erwartet rot für new_huge: {errs}"

    print("file_size_ratchet: self-test ok (grün + rot verifiziert)")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="Selbsttest (grün + rot) ausführen")
    parser.add_argument("--update-baseline", action="store_true", help="Baseline neu schreiben")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--baseline", type=Path, default=None)
    args = parser.parse_args()

    if args.self_test:
        self_test()
        return 0

    baseline = args.baseline or (args.root / BASELINE_NAME)
    if args.update_baseline:
        count = write_baseline(args.root, baseline)
        print(f"Baseline aktualisiert: {count} Dateien > {MAX_NEW_FILE_LINES} Zeilen in {baseline}")
        return 0

    violations = check(args.root, baseline)
    if violations:
        print("Dateigrößen-Ratsche gerissen:", file=sys.stderr)
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        return 1
    print(f"file_size_ratchet: ok (Limit neue Dateien: {MAX_NEW_FILE_LINES} Zeilen)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
