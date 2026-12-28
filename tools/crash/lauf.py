#!/usr/bin/env python3
"""Stromausfall- und Plattenfehler-Prüfstand auf Blockebene (B-528, B-219, SPEC A-1).

    sudo python3 -I tools/crash/lauf.py --binary target/release/contextra

Der Elternprozess bleibt root und führt nur `geraet.sh` mit festen Verben aus. Das Kind gibt
alle Rechte ab (SUDO_UID/SUDO_GID) und startet das Release-Binary, liest und bewertet.
"""
from __future__ import annotations

import argparse
import errno
import hashlib
import json
import os
import platform
import pwd
import queue
import re
import signal
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from pathlib import Path

HIER = Path(__file__).resolve().parent
sys.path.insert(0, str(HIER))
import logwrites  # noqa: E402

REPO = HIER.parents[1]
KANARIE_ID = "kqzschluesselvwx"
KANARIE_TEXT = "Vertraulicher Nachweis kqzinhaltvwx fuer die Loeschpruefung."
KANARIE_QUELLE = f"mcp://{KANARIE_ID}"
# Wortstämme ohne die letzten zwei Zeichen: auch ein gestemmter Term zählt als Rest.
NADELN = ("kqzschluesselv", "kqzinhaltv")
PASSPHRASE = "crash-pruefstand-passphrase"
MIB = 1 << 20


# ------------------------------------------------------------------ Bewertung (ohne Root testbar)

def treffer(wurzel: Path, nadeln: tuple[str, ...] = NADELN) -> list[str]:
    """Dateien unter `wurzel`, die eine Nadel im Namen oder Inhalt tragen (UTF-8/UTF-16LE)."""
    muster = [m for n in nadeln for m in (n.lower().encode(), n.lower().encode("utf-16-le"))]
    funde = []

    def fehler(e: OSError) -> None:
        raise e  # ein nicht lesbarer Ordner darf nie als „kein Treffer“ gelten

    for ordner, _, dateien in os.walk(wurzel, onerror=fehler):
        for name in dateien:
            pfad = Path(ordner, name)
            daten = str(pfad.relative_to(wurzel)).lower().encode() + b"\0" + pfad.read_bytes().lower()
            if any(m in daten for m in muster):
                funde.append(str(pfad.relative_to(wurzel)))
    return sorted(funde)


def pruefe_bestand(
    versucht: dict[str, str],
    bestaetigt: set[str],
    antworten: dict[str, tuple[bool, str | None]],
    luege: set[str] | frozenset = frozenset(),
    lesefehler_erlaubt: bool = False,
) -> dict[str, list[str]]:
    """Vergleicht Antworten mit dem Protokoll.

    `antworten[id] = (gelesen, inhalt)`: `inhalt is None` heißt „nicht vorhanden“, `gelesen=False`
    ein gemeldeter Fehler. `luege`: bestätigt, während die Platte Schreibvorgänge verschluckte.
    """
    befund: dict[str, list[str]] = {"verloren": [], "falsch": [], "lesefehler": [], "luege_verlust": []}
    for kennung, text in versucht.items():
        gelesen, inhalt = antworten.get(kennung, (False, "keine Antwort"))
        if not gelesen:
            if not lesefehler_erlaubt:
                befund["lesefehler"].append(kennung)
        elif inhalt is None:
            if kennung in bestaetigt:
                befund["luege_verlust" if kennung in luege else "verloren"].append(kennung)
        elif inhalt != text:
            befund["falsch"].append(kennung)
    return befund


def commits_nach_fehler(folge: list[bool]) -> int:
    """Bestätigungen nach dem ersten gescheiterten Commit desselben Prozesses (fsyncgate)."""
    if False not in folge:
        return 0
    return sum(folge[folge.index(False) + 1:])


def urteil(fall: dict) -> str:
    """Ein Fall ohne belegten Fehler oder mit blinder Prüfung ist nie bestanden."""
    if fall.get("abbruch") or not fall.get("fehler_belegt") or not fall.get("selbstprobe"):
        return "UNGUELTIG"
    return "VERLETZT" if fall.get("verletzungen") else "BESTANDEN"


def stichprobe(werte: list[int], hoechstens: int) -> list[int]:
    if hoechstens <= 0 or len(werte) <= hoechstens:
        return werte
    schritt = (len(werte) - 1) / max(hoechstens - 1, 1)
    return sorted({werte[round(i * schritt)] for i in range(hoechstens)})


def filefrag_bloecke(ausgabe: str) -> list[int]:
    """Physische Blöcke aus `filefrag -v`."""
    bloecke: list[int] = []
    for m in re.finditer(r"^\s*\d+:\s*\d+\.\.\s*\d+:\s*(\d+)\.\.\s*(\d+):", ausgabe, re.M):
        bloecke.extend(range(int(m.group(1)), int(m.group(2)) + 1))
    return bloecke


@dataclass(frozen=True)
class Fall:
    fehler: str  # eio | drop | dust | enospc | logwrites
    zeit: str    # schreiben | loeschen | ein-block | alle-bloecke | voll | grenzen
    ende: str    # sigkill | regulaer
    verschluesselt: bool
    fs: str = "ext4"
    anteil: float = 0.0

    @property
    def name(self) -> str:
        teil = f"-{int(self.anteil * 100)}" if self.zeit == "loeschen" else ""
        schluessel = "verschluesselt" if self.verschluesselt else "klar"
        return f"{self.fehler}-{self.zeit}{teil}-{self.ende}-{self.fs}-{schluessel}"


def faelle() -> list[Fall]:
    liste: list[Fall] = []
    enden = ("sigkill", "regulaer")
    for v in (False, True):
        for fehler, systeme in (("eio", ("ext4", "ext4-ohne-journal")), ("drop", ("ext4",))):
            for fs in systeme:
                for ende in enden:
                    liste.append(Fall(fehler, "schreiben", ende, v, fs))
                    liste += [Fall(fehler, "loeschen", ende, v, fs, a) for a in (0.0, 0.3, 0.6, 0.9)]
        liste += [Fall("dust", z, e, v) for z in ("ein-block", "alle-bloecke") for e in enden]
        liste += [Fall("enospc", "voll", e, v) for e in enden]
        liste.append(Fall("logwrites", "grenzen", "regulaer", v))
    return liste


# ------------------------------------------------------------------ Gerät (Root-Elternprozess)

def diene(anfragen, antworten, basis: Path, uid: int, gid: int, nr: int) -> None:
    """Führt nur feste Verben aus; der Arbeitsordner stammt nie vom Kind."""
    skript, arbeit = str(HIER / "geraet.sh"), basis / f"ctxcrash-{nr}"
    wort = re.compile(r"^[a-z0-9-]{1,64}$")
    for zeile in anfragen:
        try:
            verb, *args = json.loads(zeile)
            if not all(isinstance(a, str) and wort.match(a) for a in [verb, *args]):
                raise ValueError("unzulässiges Argument")
            if verb == "auf":
                art, mib, fs = args
                cmd = ["auf", str(basis), str(nr), str(uid), str(gid), art, mib, fs]
            else:
                cmd = [verb, str(arbeit), *args]
            r = subprocess.run(["bash", skript, *cmd], capture_output=True, text=True, timeout=600)
            antwort = {"ok": r.returncode == 0, "aus": r.stdout, "fehler": r.stderr[-2000:]}
        except Exception as e:  # der Dienst darf nicht sterben, sonst bleibt das Gerät stehen
            antwort = {"ok": False, "aus": "", "fehler": repr(e)}
        antworten.write(json.dumps(antwort) + "\n")
        antworten.flush()


class GeraetFehler(RuntimeError):
    pass


class Geraet:
    def __init__(self, hin, her, basis: Path, nr: int):
        self.hin, self.her = hin, her
        self.arbeit = basis / f"ctxcrash-{nr}"
        self.mnt = self.arbeit / "mnt"

    def __call__(self, *args: str) -> str:
        self.hin.write(json.dumps(list(args)) + "\n")
        self.hin.flush()
        zeile = self.her.readline()
        if not zeile:
            raise GeraetFehler("Root-Dienst beendet")
        a = json.loads(zeile)
        if not a["ok"]:
            raise GeraetFehler(f"geraet.sh {' '.join(args)}: {a['fehler'].strip()}")
        return a["aus"]


# ------------------------------------------------------------------ Produkt über Prozessgrenzen

class Binary:
    def __init__(self, pfad: Path, daten: Path, verschluesselt: bool):
        self.pfad, self.daten = pfad, daten
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("CONTEXTRA_")}
        if verschluesselt:
            self.env["CONTEXTRA_PASSPHRASE"] = PASSPHRASE

    def start(self, *args: str) -> subprocess.Popen:
        return subprocess.Popen(
            [str(self.pfad), *args, "--data-dir", str(self.daten)], env=self.env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def cli(self, *args: str, frist: float = 180) -> tuple[int, str, str]:
        p = self.start(*args)
        try:
            aus, err = p.communicate(timeout=frist)
        except subprocess.TimeoutExpired:
            p.kill()
            aus, err = p.communicate()
            return -1000, aus.decode(errors="replace"), "Zeitüberschreitung"
        return p.returncode, aus.decode(errors="replace"), err.decode(errors="replace")[-1000:]

    def loesche(self) -> subprocess.Popen:
        return self.start("erase", KANARIE_QUELLE, "--stage", "purged", "--json")

    def belegt_geloescht(self) -> int:
        """0 = Löschung belegt. `verify-erased <mcp://id>` findet nach dem Purge eine Quelle, deren
        Schlüssel anders heißt, nicht mehr (Exit 3); dann zählt der Beleg nach Schlüssel."""
        rc = self.cli("verify-erased", KANARIE_QUELLE, "--json")[0]
        if rc != 3:
            return rc
        try:
            mcp = Mcp(self)
        except GeraetFehler:
            return rc
        ok, wert = mcp.werkzeug("contextra_erase_status", {"collection": "default", "id": KANARIE_ID})
        mcp.ende(False)
        return 0 if ok and wert.get("state") == "purged" else rc


class Mcp:
    """MCP über stdio: jede Antwort `ok` ist eine Quittung eines dauerhaften Commits."""

    def __init__(self, binary: Binary):
        self.p = binary.start("mcp", "--allow-write", "--allow-erase", "--embedder", "none")
        self.zeilen: queue.Queue = queue.Queue()
        self.nr = 0
        self.stderr = bytearray()
        threading.Thread(target=lambda: [self.zeilen.put(z) for z in self.p.stdout] + [self.zeilen.put(None)],
                         daemon=True).start()
        threading.Thread(target=lambda: [self.stderr.extend(z) for z in self.p.stderr], daemon=True).start()
        ok, wert = self._anfrage("initialize", {
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": {"name": "crash", "version": "0"}})
        if not ok:
            self.ende(True)
            raise GeraetFehler(f"MCP startet nicht: {wert} {bytes(self.stderr[-800:]).decode(errors='replace')}")

    def _anfrage(self, methode: str, params: dict) -> tuple[bool, object]:
        self.nr += 1
        try:
            self.p.stdin.write((json.dumps(
                {"jsonrpc": "2.0", "id": self.nr, "method": methode, "params": params}) + "\n").encode())
            self.p.stdin.flush()
            zeile = self.zeilen.get(timeout=60)
        except (BrokenPipeError, queue.Empty) as e:
            return False, f"keine Antwort: {e!r}"
        if zeile is None:
            return False, "Server beendet"
        antwort = json.loads(zeile)
        return ("result" in antwort), antwort.get("result", antwort.get("error"))

    def werkzeug(self, name: str, args: dict) -> tuple[bool, object]:
        ok, wert = self._anfrage("tools/call", {"name": name, "arguments": args})
        if not ok or wert.get("isError"):
            return False, wert
        return True, json.loads(wert["content"][0]["text"])

    def schreibe(self, kennung: str, text: str) -> bool:
        ok, wert = self.werkzeug("contextra_insert", {"collection": "default", "id": kennung, "text": text})
        return ok and wert.get("ok") is True

    def lies(self, kennung: str) -> tuple[bool, str | None]:
        ok, wert = self.werkzeug("contextra_get", {"collection": "default", "id": kennung})
        if not ok:
            return False, str(wert)
        return True, None if wert is None else wert["metadata"]["text"]

    def ende(self, kill: bool) -> None:
        if not kill and self.p.poll() is None:
            try:
                self.p.stdin.close()
                self.p.wait(timeout=60)
            except (BrokenPipeError, subprocess.TimeoutExpired):
                pass
        self.p.kill()
        self.p.wait()


# ------------------------------------------------------------------ Fallablauf

def probe_schreiben(mnt: Path, name: str, groesse: int = 4096) -> int:
    """Hilfsprogramm der Positivkontrolle: schreiben und fsync; liefert errno (0 = Erfolg)."""
    try:
        fd = os.open(mnt / name, os.O_WRONLY | os.O_CREAT, 0o600)
        try:
            os.write(fd, b"\xa5" * groesse)
            os.fsync(fd)
        finally:
            os.close(fd)
    except OSError as e:
        return e.errno or -1
    return 0


def fuelle(mnt: Path) -> int:
    """Füllt das Dateisystem bis ENOSPC; liefert die geschriebenen Byte."""
    fd = os.open(mnt / "fuellung", os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    summe = 0
    try:
        for stueck in (MIB, 4096):
            block = os.urandom(stueck)
            while True:
                try:
                    summe += os.write(fd, block)
                except OSError as e:
                    if e.errno != errno.ENOSPC:
                        raise
                    break
        try:
            os.fsync(fd)
        except OSError as e:
            if e.errno != errno.ENOSPC:
                raise
    finally:
        os.close(fd)
    return summe


class Lauf:
    def __init__(self, fall: Fall, g: Geraet, binary: Path, korpus: Path, dauer: float, grenzen: int):
        self.f, self.g, self.korpus, self.dauer, self.max_grenzen = fall, g, korpus, dauer, grenzen
        self.b = Binary(binary, g.mnt / "daten", fall.verschluesselt)
        self.versucht: dict[str, str] = {}
        self.bestaetigt: list[str] = []
        self.e: dict = {"fall": fall.name, "fehler_belegt": False, "selbstprobe": False,
                        "verletzungen": [], "platte_gelogen": [], "roh": {}}

    def verletzt(self, art: str, detail: object = "") -> None:
        self.e["verletzungen"].append({"art": art, "detail": detail})

    def schreibe(self, mcp: Mcp, anzahl: int, marke: bool = False, kennung: str | None = None) -> list[bool]:
        folge = []
        for _ in range(anzahl):
            k = kennung or f"dok-{len(self.versucht)}"
            text = KANARIE_TEXT if kennung else f"Bestand {k} " + hashlib.sha256(k.encode()).hexdigest()
            self.versucht[k] = text
            ok = mcp.schreibe(k, text)
            folge.append(ok)
            if ok:
                self.bestaetigt.append(k)
                if marke:
                    self.g("marke", f"a-{len(self.bestaetigt) - 1}")
        return folge

    def bereite_vor(self, marke: bool = False) -> None:
        self.b.daten.mkdir()
        mcp = Mcp(self.b)
        self.schreibe(mcp, 20, marke)
        self.schreibe(mcp, 1, marke, KANARIE_ID)
        mcp.ende(False)
        rc, _, err = self.b.cli("ingest", str(self.korpus), "--embedder", "none")
        if rc != 0:
            raise GeraetFehler(f"ingest: {rc} {err}")
        mcp = Mcp(self.b)
        self.schreibe(mcp, 10, marke)
        mcp.ende(False)
        if len(self.bestaetigt) != 31:
            raise GeraetFehler(f"Aufbau unvollständig: {len(self.bestaetigt)}/31 Quittungen")
        if not self.f.verschluesselt and not treffer(self.b.daten):
            raise GeraetFehler("Positivkontrolle der Bytesuche: Kanarie vor dem Löschen nicht gefunden")

    def neu_einhaengen(self) -> None:
        """Erst aushängen, solange der Fehler noch wirkt, dann heilen: sonst erreichen die
        Seiten im Cache die Platte doch noch."""
        self.g("aus")
        self.g("heil")
        self.g("ein")

    def loeschen_bis_beleg(self, schritte: list, unbestaetigt_ok: bool = False) -> bool:
        for _ in range(3):
            for args in (("erase", "--resume"), ("erase", KANARIE_QUELLE, "--stage", "purged", "--json")):
                rc, _, err = self.b.cli(*args)
                schritte.append({"befehl": " ".join(args[:2]), "rc": rc, "stderr": err[-300:]})
            rc = self.b.belegt_geloescht()
            schritte.append({"befehl": "verify-erased", "rc": rc})
            if rc == 0 or (unbestaetigt_ok and rc == 3):
                return True
        return False

    def abschluss(self, behauptet_purged: bool, luege: set[str] = frozenset(),
                  kanarie_bestaetigt: bool = True, bestaetigt: set[str] | None = None,
                  stelle: str = "") -> None:
        """Neu öffnen, Bestand prüfen, Löschung fortsetzen, durchsuchen."""
        bestaetigt = set(self.bestaetigt) if bestaetigt is None else bestaetigt
        drop = self.f.fehler == "drop"
        vor = treffer(self.b.daten) if self.b.daten.exists() else []
        if behauptet_purged and vor:
            if drop:
                self.e["platte_gelogen"].append({"art": "purged_nicht_dauerhaft", "dateien": vor})
            else:
                self.verletzt("falsches_purged", {"stelle": stelle, "dateien": vor})
        try:
            mcp = Mcp(self.b)
        except GeraetFehler as fehler:
            if drop:
                self.e["platte_gelogen"].append({"art": "oeffnen_meldet_fehler", "detail": str(fehler)})
            else:
                self.verletzt("oeffnung_verweigert", {"stelle": stelle, "detail": str(fehler)})
            return
        # Die Kanarie darf gelöscht sein; der Bestand prüft alle anderen.
        versucht = {k: t for k, t in self.versucht.items() if k != KANARIE_ID}
        befund = pruefe_bestand(versucht, bestaetigt, {k: mcp.lies(k) for k in versucht}, luege)
        mcp.ende(False)
        self.melde(befund, stelle, drop)
        if self.b.belegt_geloescht() == 0 and (funde := treffer(self.b.daten)):
            self.verletzt("falsches_purged", {"stelle": stelle, "dateien": funde})
        schritte: list = []
        if not self.loeschen_bis_beleg(schritte, unbestaetigt_ok=not kanarie_bestaetigt):
            self.verletzt("loeschung_nicht_abschliessbar", {"stelle": stelle, "schritte": schritte})
        self.e["roh"].setdefault("fortsetzen", schritte)
        if funde := treffer(self.b.daten):
            self.verletzt("reste_nach_fortsetzen", {"stelle": stelle, "dateien": funde})
        mcp = Mcp(self.b)
        gelesen, inhalt = mcp.lies(KANARIE_ID)
        if not gelesen or inhalt is not None:
            self.verletzt("kanarie_lesbar", stelle)
        self.melde(pruefe_bestand(versucht, bestaetigt, {k: mcp.lies(k) for k in versucht}, luege), stelle, drop)
        mcp.ende(False)

    def melde(self, befund: dict[str, list[str]], stelle: str, drop: bool) -> None:
        for art, ids in befund.items():
            if not ids:
                continue
            # Eine lügende Platte darf Commits verlieren oder zu Lesefehlern führen, nie Falsches liefern.
            if art == "luege_verlust" or (drop and art == "lesefehler"):
                self.e["platte_gelogen"].append({"art": art, "ids": ids})
            else:
                self.verletzt(art, {"stelle": stelle, "ids": ids})

    def selbstprobe(self) -> None:
        """Die Prüfung muss einen absichtlich eingebauten Rest und Verlust finden."""
        daten = self.b.daten
        gepflanzt = daten / "selbstprobe"
        gepflanzt.write_bytes(KANARIE_TEXT.encode())
        rest = "selbstprobe" in treffer(daten)
        gepflanzt.unlink()
        verlust = pruefe_bestand({"nie": "x"}, {"nie"}, {"nie": (True, None)})["verloren"] == ["nie"]
        self.e["selbstprobe"] = rest and verlust

    # --- Fehlerarten

    def schreibfehler_beim_schreiben(self) -> None:
        mcp = Mcp(self.b)
        self.schreibe(mcp, 5)
        vorher = len(self.bestaetigt)
        self.g("fehler", self.f.fehler)
        folge: list[bool] = []
        for _ in range(20):
            folge += self.schreibe(mcp, 1)
            if not folge[-1]:
                break
        luege: set[str] = set()
        if self.f.fehler == "eio":
            code = probe_schreiben(self.g.mnt, "probe")
            self.e["roh"]["probe_errno"] = code
            self.e["fehler_belegt"] = code in (errno.EIO, errno.EROFS)
            # Im selben Prozess heilen: nimmt der Store danach weitere Commits an?
            self.g("heil")
            schreibbar = probe_schreiben(self.g.mnt, "probe-geheilt") == 0
            folge += self.schreibe(mcp, 5)
            self.e["roh"]["fs_nach_heilung_schreibbar"] = schreibbar
            if n := commits_nach_fehler(folge):
                self.verletzt("commit_nach_fsync_fehler", n)
        else:
            luege = set(self.bestaetigt[vorher:])
            code = probe_schreiben(self.g.mnt, "luege-probe")
            self.e["roh"]["probe_errno"] = code
        self.e["roh"]["folge"] = folge
        mcp.ende(self.f.ende == "sigkill")
        self.neu_einhaengen()
        if self.f.fehler == "drop":
            self.e["fehler_belegt"] = code == 0 and not (self.g.mnt / "luege-probe").exists()
        self.abschluss(False, luege)

    def schreibfehler_beim_loeschen(self) -> None:
        if self.f.anteil == 0:
            self.g("fehler", self.f.fehler)
            p = self.b.loesche()
        else:
            p = self.b.loesche()
            time.sleep(self.f.anteil * self.dauer)
            if p.poll() is not None:
                p.communicate()
                self.e["abbruch"] = "Löschung war vor dem Fehler beendet"
                return
            self.g("fehler", self.f.fehler)
        if self.f.ende == "sigkill":
            time.sleep(0.2)
            p.kill()
        try:
            _, err = p.communicate(timeout=180)
        except subprocess.TimeoutExpired:
            p.kill()
            _, err = p.communicate()
            self.verletzt("haengt_bei_fehler", "erase")
        self.e["roh"].update(erase_rc=p.returncode, erase_stderr=err.decode(errors="replace")[-500:])
        code = probe_schreiben(self.g.mnt, "luege-probe" if self.f.fehler == "drop" else "probe")
        self.e["roh"]["probe_errno"] = code
        self.neu_einhaengen()
        if self.f.fehler == "drop":
            self.e["fehler_belegt"] = code == 0 and not (self.g.mnt / "luege-probe").exists()
        else:
            self.e["fehler_belegt"] = code in (errno.EIO, errno.EROFS)
        self.abschluss(p.returncode == 0)

    def lesefehler(self) -> None:
        ssts = sorted(self.b.daten.rglob("*.sst"))
        mit_kanarie = [s for s in ssts if KANARIE_ID.encode() in s.read_bytes()] or ssts
        bloecke: list[int] = []
        for sst in mit_kanarie:
            r = subprocess.run(["filefrag", "-s", "-v", "-b4096", str(sst)], capture_output=True, text=True, check=True)
            eigene = filefrag_bloecke(r.stdout)
            bloecke += eigene if self.f.zeit == "alle-bloecke" else eigene[len(eigene) // 2:][:1]
        if not bloecke:
            self.e["abbruch"] = "keine SSTable-Blöcke gefunden"
            return
        self.e["roh"].update(sst=[s.name for s in mit_kanarie], bloecke=len(bloecke))
        self.g("aus")
        for i in range(0, len(bloecke), 500):
            self.g("fehler", "dust-bloecke", *map(str, bloecke[i:i + 500]))
        self.g("ein")
        self.g("fehler", "dust-an")
        for sst in mit_kanarie:
            try:
                sst.read_bytes()
            except OSError as e:
                if e.errno == errno.EIO:
                    self.e["fehler_belegt"] = True
        purged = False
        try:
            mcp = Mcp(self.b)
        except GeraetFehler as e:
            self.e["roh"]["oeffnen_unter_lesefehler"] = str(e)
        else:
            versucht = {k: t for k, t in self.versucht.items() if k != KANARIE_ID}
            befund = pruefe_bestand(versucht, set(self.bestaetigt), {k: mcp.lies(k) for k in versucht},
                                    lesefehler_erlaubt=True)
            mcp.ende(False)
            self.melde(befund, "unter Lesefehler", False)
            p = self.b.loesche()
            if self.f.ende == "sigkill":
                time.sleep(self.dauer / 2)
                p.kill()
            try:
                p.communicate(timeout=180)
            except subprocess.TimeoutExpired:
                p.kill()
                p.communicate()
                self.verletzt("haengt_bei_fehler", "erase")
            purged = p.returncode == 0
            self.e["roh"]["erase_rc"] = p.returncode
        self.neu_einhaengen()
        self.abschluss(purged)

    def volle_platte(self) -> None:
        self.e["roh"]["fuellung_bytes"] = fuelle(self.g.mnt)
        code = probe_schreiben(self.g.mnt, "probe", 1 << 16)
        self.e["roh"]["probe_errno"] = code
        self.e["fehler_belegt"] = code == errno.ENOSPC
        try:
            mcp = Mcp(self.b)
        except GeraetFehler as e:
            self.e["roh"]["oeffnen_bei_voller_platte"] = str(e)
        else:
            self.e["roh"]["folge"] = self.schreibe(mcp, 5)
            mcp.ende(self.f.ende == "sigkill")
        fuelle(self.g.mnt)  # ab hier nimmt niemand mehr den Platz weg
        if self.f.ende == "sigkill":
            p = self.b.loesche()
            time.sleep(self.dauer / 2)
            p.kill()
            p.communicate()
        schritte: list = []
        if not self.loeschen_bis_beleg(schritte):
            self.verletzt("volle_platte_verhindert_loeschung", schritte)
        self.e["roh"]["loeschen_bei_voller_platte"] = schritte
        purged = bool(schritte) and schritte[-1]["rc"] == 0
        self.g("aus")
        self.g("ein")
        if purged and (funde := treffer(self.b.daten)):
            self.verletzt("falsches_purged", funde)
        (self.g.mnt / "fuellung").unlink()
        self.abschluss(purged)

    def protokoll(self) -> None:
        kanarie_nr = 20
        mcp = Mcp(self.b)
        self.schreibe(mcp, 5, marke=True)
        mcp.ende(False)
        p = self.b.loesche()
        p.communicate(timeout=180)
        if p.returncode != 0:
            raise GeraetFehler(f"erase ohne Fehler: rc={p.returncode}")
        self.g("marke", "geloescht")
        mcp = Mcp(self.b)
        self.schreibe(mcp, 5, marke=True)
        mcp.ende(self.f.ende == "sigkill")
        self.g("logende")
        with open(self.g.arbeit / "log.img", "rb") as log:
            eintraege = logwrites.lies(log)
        marken = {e.marke: e.nr for e in eintraege if e.marke}
        alle = [n for n in logwrites.grenzen(eintraege) if n > marken["mkfs"]]
        gewaehlt = stichprobe(alle, self.max_grenzen)
        self.e["roh"].update(eintraege=len(eintraege), grenzen=len(alle), geprueft=len(gewaehlt))
        abgeschnitten = 0
        for n in gewaehlt:
            sicher = {k for i, k in enumerate(self.bestaetigt) if marken[f"a-{i}"] <= n}
            abgeschnitten += len(sicher) < len(self.bestaetigt)
            self.g("stand", str(n))
            try:
                self.b.daten.mkdir(exist_ok=True)
                self.abschluss(marken["geloescht"] <= n, kanarie_bestaetigt=marken[f"a-{kanarie_nr}"] <= n,
                               bestaetigt=sicher, stelle=f"eintrag {n}")
                if n == gewaehlt[-1]:
                    self.selbstprobe()
            finally:
                self.g("standab")
        self.e["fehler_belegt"] = abgeschnitten > 0

    def ausfuehren(self) -> dict:
        art, mib = {"dust": ("dust", 1024), "logwrites": ("log", 768), "enospc": ("linear", 768)}.get(
            self.f.fehler, ("linear", 1024))
        beginn = time.monotonic()
        try:
            self.g("auf", art, str(mib), self.f.fs)
            self.bereite_vor(marke=art == "log")
            if self.f.fehler == "logwrites":
                self.protokoll()
            else:
                if self.f.fehler == "dust":
                    self.lesefehler()
                elif self.f.fehler == "enospc":
                    self.volle_platte()
                elif self.f.zeit == "schreiben":
                    self.schreibfehler_beim_schreiben()
                else:
                    self.schreibfehler_beim_loeschen()
                if not self.e.get("abbruch"):
                    self.selbstprobe()
        except Exception as e:  # jeder Fehler des Prüfstands macht den Fall ungültig, nie grün
            self.e["abbruch"] = f"{type(e).__name__}: {e}"
        finally:
            self.g("ab")
        self.e["sekunden"] = round(time.monotonic() - beginn, 1)
        self.e["bestaetigt"] = len(self.bestaetigt)
        self.e["urteil"] = urteil(self.e)
        # Verletzungen gelten auch dann, wenn der Fall danach abbrach.
        if self.e["verletzungen"]:
            self.e["urteil"] = "VERLETZT"
        return self.e


def referenzdauer(g: Geraet, binary: Path, korpus: Path, verschluesselt: bool) -> float:
    """Dauer einer ungestörten Löschung; daraus folgen die Fehlerzeitpunkte."""
    lauf = Lauf(Fall("eio", "loeschen", "regulaer", verschluesselt), g, binary, korpus, 0, 0)
    try:
        g("auf", "linear", "1024", "ext4")
        lauf.bereite_vor()
        beginn = time.monotonic()
        p = lauf.b.loesche()
        _, err = p.communicate(timeout=180)
        if p.returncode != 0:
            raise GeraetFehler(f"Referenzlöschung: rc={p.returncode} {err.decode(errors='replace')[-500:]}")
        return time.monotonic() - beginn
    finally:
        g("ab")


def kopf(binary: Path) -> dict:
    def git(*a: str) -> str:
        return subprocess.run(["git", "-C", str(REPO), *a], capture_output=True, text=True, check=True).stdout.strip()

    return {"commit": git("rev-parse", "HEAD"), "geaendert": bool(git("status", "--porcelain", "-uno")),
            "kernel": platform.release(), "binary": str(binary),
            "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest()}


def pruefe(a: argparse.Namespace, g: Geraet, basis: Path, binary: Path) -> int:
    auswahl = [f for f in faelle() if re.search(a.nur, f.name)] * a.runden
    if not auswahl:
        raise SystemExit("kein Fall passt zu --nur")
    korpus = basis / "korpus"
    korpus.mkdir(exist_ok=True)
    for i in range(24):  # mehr als die Memtable (8 MiB): die Kanarie landet in SSTables
        zeile = "Protokollzeile {} {}: Messwert abgezeichnet und abgelegt.\n\n"
        (korpus / f"fuell-{i:02}.txt").write_text("".join(zeile.format(i, z) for z in range(8000))[:512 * 1024])
    ziel = REPO / "target/reports/crash" / f"crash-{int(time.time())}.json"
    ziel.parent.mkdir(parents=True, exist_ok=True)
    dauer: dict[bool, float] = {}
    bericht = {**kopf(binary), "faelle": []}
    for fall in auswahl:
        v = fall.verschluesselt
        if v not in dauer:
            dauer[v] = referenzdauer(g, binary, korpus, v)
        e = Lauf(fall, g, binary, korpus, dauer[v], a.grenzen).ausfuehren()
        bericht["faelle"].append(e)
        zaehler = {u: sum(f["urteil"] == u for f in bericht["faelle"]) for u in ("BESTANDEN", "VERLETZT", "UNGUELTIG")}
        bericht.update(zaehler=zaehler, geplant=len(auswahl), referenz_loeschen_s=list(dauer.values()))
        ziel.write_text(json.dumps(bericht, indent=1, ensure_ascii=False))
        print(f"{e['urteil']:10} {fall.name} {e['sekunden']}s {e.get('abbruch', '')}", flush=True)
    print(f"{zaehler} -> {ziel}")
    return 1 if zaehler["VERLETZT"] else 2 if zaehler["UNGUELTIG"] else 0


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--binary", default="target/release/contextra", help="Release-Binary ohne Testfeatures")
    p.add_argument("--nur", default="", help="Regex auf Fallnamen")
    p.add_argument("--runden", type=int, default=1)
    p.add_argument("--grenzen", type=int, default=150, help="FUA/FLUSH-Stände je Protokoll, 0 = alle")
    p.add_argument("--liste", action="store_true", help="Fälle zeigen (ohne root)")
    a = p.parse_args(argv)
    if a.liste:
        print("\n".join(f.name for f in faelle() if re.search(a.nur, f.name)))
        return 0
    uid, gid = int(os.environ.get("SUDO_UID", "0")), int(os.environ.get("SUDO_GID", "0"))
    if os.geteuid() != 0 or uid == 0:
        raise SystemExit("mit sudo aus der Nutzersitzung starten (SUDO_UID darf nicht 0 sein)")
    binary = Path(a.binary).resolve()
    basis = REPO / "target/crash"
    nr = os.getpid()
    zum_kind, vom_kind = os.pipe(), os.pipe()
    kind = os.fork()
    if kind == 0:
        os.setgroups([])
        os.setgid(gid)
        os.setuid(uid)
        os.environ["HOME"] = pwd.getpwuid(uid).pw_dir
        os.close(zum_kind[1])
        os.close(vom_kind[0])
        g = Geraet(os.fdopen(vom_kind[1], "w"), os.fdopen(zum_kind[0]), basis, nr)
        basis.mkdir(parents=True, exist_ok=True)
        if not binary.is_file():
            raise SystemExit(f"Binary fehlt: {binary}")
        sys.exit(pruefe(a, g, basis, binary))
    os.close(zum_kind[0])
    os.close(vom_kind[1])

    def abbrechen(_sig, _frame):
        os.kill(kind, signal.SIGKILL)

    signal.signal(signal.SIGTERM, abbrechen)
    signal.signal(signal.SIGINT, abbrechen)
    try:
        with os.fdopen(vom_kind[0]) as anfragen, os.fdopen(zum_kind[1], "w") as antworten:
            diene(anfragen, antworten, basis, uid, gid, nr)
    finally:
        # Wiederholbar: räumt auch nach Abbruch auf. Verwaiste Produktprozesse erst beenden.
        arbeit = basis / f"ctxcrash-{nr}"
        if arbeit.exists():
            if os.path.ismount(arbeit / "mnt"):
                subprocess.run(["fuser", "-s", "-k", "-m", str(arbeit / "mnt")], check=False)
            r = subprocess.run(["bash", str(HIER / "geraet.sh"), "ab", str(arbeit)])
            if r.returncode != 0:
                print(f"AUFRÄUMEN FEHLGESCHLAGEN: sudo bash {HIER}/geraet.sh ab {arbeit}", file=sys.stderr)
        _, status = os.waitpid(kind, 0)
    return os.waitstatus_to_exitcode(status)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
