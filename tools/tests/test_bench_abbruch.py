"""`bench_all.py --status`: ein hart beendeter Lauf heisst abgebrochen, nicht aktiv."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

BENCH = Path(__file__).resolve().parents[1] / "bench"
sys.path.insert(0, str(BENCH))

BANNER = "> **UNVOLLSTAENDIG:** Zwischenstand (Lauf noch aktiv) (ABGEBROCHEN: 0, PENDING: 99)\n"


def toter_prozess() -> int:
    p = subprocess.Popen([sys.executable, "-c", ""])
    p.wait()
    return p.pid


def status(outdir: Path) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, str(BENCH / "bench_all.py"), "--status", str(outdir)],
                          capture_output=True, text=True, timeout=60)


class AbbruchTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.out = Path(self.tmp.name)
        (self.out / "summary.md").write_text("# T\n\n" + BANNER + "\nRest\n")
        (self.out / "heartbeat.json").write_text(json.dumps(
            {"pid": toter_prozess(), "step_name": "stress__mcp", "final": False}))

    def test_toter_prozess_ist_abgebrochen(self):
        r = status(self.out)
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("ABGEBROCHEN", r.stdout)
        self.assertIn(f"--resume {self.out}", r.stdout)
        text = (self.out / "summary.md").read_text()
        self.assertNotIn("Lauf noch aktiv", text)
        self.assertIn("Lauf abgebrochen", text)
        self.assertIn("stress__mcp", text)
        self.assertTrue(text.endswith("\nRest\n"))

    def test_abgeschlossener_lauf_bleibt_unveraendert(self):
        (self.out / "final.json").write_text('{"exit_code": 0}')
        r = status(self.out)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("BEENDET", r.stdout)
        self.assertIn(BANNER, (self.out / "summary.md").read_text())


if __name__ == "__main__":
    unittest.main()
