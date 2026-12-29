"""Protokoll-Leser, Bewertung und Sicherungen des Blockgerät-Prüfstands (ohne root)."""
import io
import os
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

CRASH = Path(__file__).resolve().parents[1] / "crash"
sys.path.insert(0, str(CRASH))
import lauf  # noqa: E402
import logwrites  # noqa: E402


def protokoll(eintraege, groesse=512):
    """Baut ein dm-log-writes-Abbild: (sektor, flags, daten, marke)."""
    aus = io.BytesIO()
    aus.write(logwrites.SUPER.pack(logwrites.MAGIC, 1, len(eintraege), groesse).ljust(groesse, b"\0"))
    for sektor, flags, daten, marke in eintraege:
        anzahl = len(daten) // groesse
        text = marke.encode()
        aus.write((logwrites.ENTRY.pack(sektor, anzahl, flags, len(text)) + text).ljust(groesse, b"\0"))
        if not flags & logwrites.DISCARD:
            aus.write(daten)
    return aus


class LogWrites(unittest.TestCase):
    def setUp(self):
        self.log = protokoll([
            (0, 0, b"a" * 512, ""),
            (1, logwrites.FUA, b"b" * 512, ""),
            (0, logwrites.MARK, b"", "a-0"),
            (0, logwrites.FLUSH, b"", ""),
            (0, 0, b"c" * 512, ""),
        ])

    def test_liest_marken_und_grenzen(self):
        e = logwrites.lies(self.log)
        self.assertEqual([x.marke for x in e], ["", "", "a-0", "", ""])
        self.assertEqual(logwrites.grenzen(e), [1, 3])

    def test_stand_ist_praefix(self):
        e = logwrites.lies(self.log)
        ziel = io.BytesIO(bytes(1024))
        logwrites.anwenden(self.log, ziel, e, 0, 4)
        self.assertEqual(ziel.getvalue(), b"a" * 512 + b"b" * 512)
        logwrites.anwenden(self.log, ziel, e, 4, 5)
        self.assertEqual(ziel.getvalue()[:512], b"c" * 512)

    def test_discard_nullt_und_hat_keine_daten(self):
        log = protokoll([(0, 0, b"a" * 512, ""), (0, logwrites.DISCARD, b"x" * 512, ""), (1, 0, b"z" * 512, "")])
        ziel = io.BytesIO(bytes(1024))
        logwrites.anwenden(log, ziel, logwrites.lies(log), 0, 3)
        self.assertEqual(ziel.getvalue(), bytes(512) + b"z" * 512)

    def test_lehnt_fremdes_abgeschnittenes_und_ueberlaufendes_ab(self):
        with self.assertRaises(ValueError):
            logwrites.lies(io.BytesIO(struct.pack("<QQQI", 1, 1, 0, 512)))
        with self.assertRaises(ValueError):
            logwrites.lies(io.BytesIO(self.log.getvalue()[:-1]))
        with self.assertRaises(ValueError):
            logwrites.anwenden(self.log, io.BytesIO(bytes(512)), logwrites.lies(self.log), 0, 2)

    def test_ziel_muss_regulaere_datei_sein(self):
        with tempfile.NamedTemporaryFile() as f:
            f.write(self.log.getvalue())
            f.flush()
            self.assertEqual(logwrites.main(["anwenden", "--log", f.name, "--ziel", "/dev/null"]), 2)


class Bewertung(unittest.TestCase):
    def test_bestand_findet_verlust_falsches_und_lesefehler(self):
        versucht = {"a": "1", "b": "2", "c": "3", "d": "4", "e": "5"}
        antworten = {"a": (True, "1"), "b": (True, None), "c": (True, "falsch"), "d": (False, "EIO"), "e": (True, None)}
        b = lauf.pruefe_bestand(versucht, {"a", "b", "c", "d"}, antworten)
        self.assertEqual((b["verloren"], b["falsch"], b["lesefehler"]), (["b"], ["c"], ["d"]))
        b = lauf.pruefe_bestand(versucht, {"b"}, antworten, luege={"b"}, lesefehler_erlaubt=True)
        self.assertEqual((b["verloren"], b["luege_verlust"], b["falsch"], b["lesefehler"]), ([], ["b"], ["c"], []))

    def test_commits_nach_fehler(self):
        self.assertEqual(lauf.commits_nach_fehler([True, True, False, False]), 0)
        self.assertEqual(lauf.commits_nach_fehler([True, False, True]), 1)

    def test_bytesuche_findet_inhalt_und_dateinamen(self):
        with tempfile.TemporaryDirectory() as d:
            wurzel = Path(d)
            (wurzel / "sauber").write_bytes(b"nichts")
            self.assertEqual(lauf.treffer(wurzel), [])
            (wurzel / "inhalt").write_bytes(lauf.KANARIE_TEXT.upper().encode())
            (wurzel / f"x-{lauf.KANARIE_ID}").write_bytes(b"")
            self.assertEqual(lauf.treffer(wurzel), ["inhalt", f"x-{lauf.KANARIE_ID}"])

    def test_ohne_belegten_fehler_nie_bestanden(self):
        gut = {"fehler_belegt": True, "selbstprobe": True, "verletzungen": []}
        self.assertEqual(lauf.urteil(gut), "BESTANDEN")
        for kaputt in ({"fehler_belegt": False}, {"selbstprobe": False}, {"abbruch": "x"}):
            self.assertEqual(lauf.urteil({**gut, **kaputt}), "UNGUELTIG")
        self.assertEqual(lauf.urteil({**gut, "verletzungen": [1]}), "VERLETZT")

    def test_filefrag_und_stichprobe(self):
        text = " ext: logical_offset: physical_offset: length:\n   0:  0..  2:  100..  102:  3:\n   1:  3..  3:  200..  200:  1: last,eof\n"
        self.assertEqual(lauf.filefrag_bloecke(text), [100, 101, 102, 200])
        s = lauf.stichprobe(list(range(1000)), 10)
        self.assertEqual((len(s), s[0], s[-1]), (10, 0, 999))

    def test_fallnamen_eindeutig(self):
        namen = [f.name for f in lauf.faelle()]
        self.assertEqual(len(namen), len(set(namen)))


class Sicherungen(unittest.TestCase):
    """`geraet.sh` wird eingelesen; Systemwerkzeuge sind durch Shellfunktionen ersetzt."""

    def bash(self, skript, *args):
        kopf = f'source "{CRASH / "geraet.sh"}"; ZUSTAND_UID={os.getuid()}\n'
        return subprocess.run(["bash", "-c", kopf + skript, "bash", *args], capture_output=True, text=True)

    def setUp(self):
        (CRASH.parents[1] / "target").mkdir(exist_ok=True)
        tmp = tempfile.TemporaryDirectory(dir=CRASH.parents[1] / "target")
        self.addCleanup(tmp.cleanup)
        self.d = Path(tmp.name).resolve()

    def test_ohne_root_passiert_nichts(self):
        if os.getuid() == 0:
            self.skipTest("läuft als root")
        r = subprocess.run(["bash", str(CRASH / "geraet.sh"), "ab", str(self.d)], capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("root", r.stderr)

    def test_basis_nur_unter_target_ohne_verweis(self):
        self.assertEqual(self.bash('pruefe_basis "$1"', str(self.d)).returncode, 0)
        verweis = self.d / "v"
        verweis.symlink_to(self.d)
        for schlecht in (str(verweis), "/dev", "/", f"{self.d}/../{self.d.name}", "relativ"):
            self.assertNotEqual(self.bash('pruefe_basis "$1"', schlecht).returncode, 0, schlecht)

    def test_arbeitsordner_braucht_eigenen_namen_und_zustand(self):
        for name, mit_zustand, erwartet in (("ctxcrash-7", True, True), ("ctxcrash-8", False, False),
                                            ("fremd", True, False)):
            a = self.d / name
            a.mkdir()
            if mit_zustand:
                (a / "zustand").write_text("art=linear\n")
            self.assertEqual(self.bash('pruefe_arbeit "$1"', str(a)).returncode == 0, erwartet, name)
        fremd = self.bash('ZUSTAND_UID=4242; pruefe_arbeit "$1"', str(self.d / "ctxcrash-7"))
        self.assertNotEqual(fremd.returncode, 0)

    def test_loop_muss_auf_eigene_abbilddatei_zeigen(self):
        stub = 'losetup() { echo "/eigen/daten.img"; }\n'
        self.assertEqual(self.bash(stub + 'pruefe_loop /dev/loop3 /eigen/daten.img').returncode, 0)
        self.assertNotEqual(self.bash(stub + 'pruefe_loop /dev/loop3 /fremd.img').returncode, 0)
        self.assertNotEqual(self.bash(stub + 'pruefe_loop /dev/sda /eigen/daten.img').returncode, 0)

    def test_dm_ziel_muss_auf_eigenem_loop_liegen(self):
        stub = 'nummer() { echo 7:3; }; dmsetup() { echo "0 8 linear $T 0"; }\n'
        self.assertEqual(self.bash(stub + 'T=7:3; pruefe_dm ctxcrash-1 /dev/loop3').returncode, 0)
        self.assertNotEqual(self.bash(stub + 'T=7:30; pruefe_dm ctxcrash-1 /dev/loop3').returncode, 0)
        self.assertNotEqual(self.bash(stub + 'T=7:3; pruefe_dm vg-root /dev/loop3').returncode, 0)

    def test_ohne_lesbare_zuordnung_wird_nichts_geloest(self):
        (self.d / "daten.img").write_bytes(b"")
        stub = 'losetup() { [ "$1" = -d ] && echo GELOEST; return 1; }\n'
        r = self.bash(stub + 'loese_loops "$1"', str(self.d / "daten.img"))
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("GELOEST", r.stdout)

    def test_halber_aufbau_ohne_zustand_wird_nur_leer_abgeraeumt(self):
        leer = self.d / "target" / "ctxcrash-21"
        (leer / "mnt").mkdir(parents=True)
        self.assertEqual(self.bash('cmd_ab "$1"', str(leer)).returncode, 0)
        self.assertFalse(leer.exists())
        gefuellt = self.d / "target" / "ctxcrash-22"
        gefuellt.mkdir(parents=True)
        (gefuellt / "fremd.txt").write_text("nicht löschen")
        self.assertNotEqual(self.bash('cmd_ab "$1"', str(gefuellt)).returncode, 0)
        self.assertTrue((gefuellt / "fremd.txt").exists())
        fremder_name = self.d / "target" / "fremd-23"
        fremder_name.mkdir(parents=True)
        self.assertNotEqual(self.bash('cmd_ab "$1"', str(fremder_name)).returncode, 0)
        self.assertTrue(fremder_name.exists())

    def test_zielordner_braucht_ganzen_target_bestandteil(self):
        with tempfile.TemporaryDirectory(dir=CRASH.parents[1]) as wurzel:
            kein_ziel = Path(wurzel).resolve() / "mytarget"
            kein_ziel.mkdir()
            self.assertNotEqual(self.bash('pruefe_basis "$1"', str(kein_ziel)).returncode, 0)
        self.assertEqual(self.bash('pruefe_basis "$1"', str(self.d)).returncode, 0)

    def test_kein_einhaengen_ueber_belegten_punkt_oder_verweis(self):
        stub = 'mountpoint() { return 0; }; mount() { echo GEHAENGT; }; FS=ext4; ZUID=1; ZGID=1\n'
        r = self.bash(stub + 'MNT="$1"; haenge_ein /dev/x', str(self.d))
        self.assertNotEqual(r.returncode, 0)
        (self.d / "v").symlink_to(self.d)
        r2 = self.bash('mount() { echo GEHAENGT; }; FS=ext4; MNT="$1"; haenge_ein /dev/x', str(self.d / "v"))
        self.assertNotEqual(r2.returncode, 0)
        self.assertNotIn("GEHAENGT", r.stdout + r2.stdout)


if __name__ == "__main__":
    unittest.main()
