"""F4-09: Befristete Ausnahmen in deny.toml (TRANSITION) werden nach Ablauf rot."""

import datetime as dt
import re
import unittest
from pathlib import Path

_DENY = Path(__file__).resolve().parents[2] / "deny.toml"
_BIS_RE = re.compile(r"\bbis (\d{4}-\d{2}-\d{2})")


def bad_transitions(text: str, today: dt.date) -> list[str]:
    """Zeilen mit TRANSITION ohne lesbare oder mit abgelaufener Frist."""
    bad = []
    for line in text.splitlines():
        if "TRANSITION" not in line:
            continue
        found = _BIS_RE.search(line)
        if not found or dt.date.fromisoformat(found.group(1)) < today:
            bad.append(line.strip())
    return bad


class DenyDeadlineTest(unittest.TestCase):
    def test_transition_entries_are_not_expired(self):
        bad = bad_transitions(_DENY.read_text(encoding="utf-8"), dt.date.today())
        self.assertEqual(bad, [], "TRANSITION-Frist abgelaufen oder fehlt: Ausnahme entfernen")

    def test_expired_and_undated_entries_are_found(self):
        text = "a # TRANSITION X, bis 2000-01-01\nb # TRANSITION Y\nc # TRANSITION Z, bis 2999-01-01\n"
        self.assertEqual(len(bad_transitions(text, dt.date(2026, 1, 1))), 2)


if __name__ == "__main__":
    unittest.main()
