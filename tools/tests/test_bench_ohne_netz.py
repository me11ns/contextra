"""cargo deny/audit ohne Netz ist eine Luecke (nicht messbar), weder FAIL noch PASS."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bench"))

from bench_lib.lauf.ausfuehrung import nicht_messbar  # noqa: E402
from bench_lib.lauf.konstanten import GAP  # noqa: E402

DENY = """[ERROR] failed to fetch advisory database https://github.com/RustSec/advisory-db with cli: failed to fetch
fatal: unable to access 'https://github.com/RustSec/advisory-db/': Could not resolve host: github.com
"""
AUDIT = """error: couldn't fetch advisory database: git operation failed: failed to prepare fetch
  -> error sending request for url (https://github.com/RustSec/advisory-db.git/info/refs)
"""


class OhneNetzTest(unittest.TestCase):
    def test_fehlendes_netz_ist_luecke(self):
        for name, text in (("deny", DENY), ("audit", AUDIT)):
            with self.subTest(name):
                status, detail = nicht_messbar(name, 1, text)
                self.assertIn(status, GAP)
                self.assertIn("nicht messbar", detail)

    def test_befunde_und_andere_schritte_bleiben(self):
        self.assertIsNone(nicht_messbar("deny", 1, "error[banned]: crate openssl is banned\n"))
        self.assertIsNone(nicht_messbar("audit", 1, "error: 1 vulnerability found!\n"))
        self.assertIsNone(nicht_messbar("fmt", 1, DENY))
        self.assertIsNone(nicht_messbar("deny", 0, DENY))


if __name__ == "__main__":
    unittest.main()
