#!/usr/bin/env python3
"""Liest ein dm-log-writes-Protokoll und spielt es auf eine Abbilddatei ein (B-528).

Format aus `drivers/md/dm-log-writes.c` (torvalds/linux, Commit fdb5a411458580d7ff35043e74e65f586c7ecbc6):
`struct log_write_super {le64 magic, version, nr_entries; le32 sectorsize}` in Sektor 0;
ab logischem Sektor 1 je Eintrag ein Kopfsektor `struct log_write_entry {le64 sector,
nr_sectors, flags, data_len}`, danach `nr_sectors` Datensektoren (keine bei DISCARD).
`sector`/`nr_sectors` zählen in `sectorsize` (`bio_to_dev_sectors`). Der Text einer Marke
steht im Kopfsektor hinter der Struktur (`write_metadata`). Der Superblock wird nur bei
FUA und Marken fortgeschrieben; vollständig ist er erst nach dem Entfernen des Ziels.
"""
from __future__ import annotations

import argparse
import os
import stat
import struct
import sys
from typing import BinaryIO, NamedTuple

MAGIC = 0x6A736677736872
FLUSH, FUA, DISCARD, MARK = 1, 2, 4, 8
SUPER = struct.Struct("<QQQI")
ENTRY = struct.Struct("<QQQQ")


class Eintrag(NamedTuple):
    nr: int
    sector: int
    nr_sectors: int
    flags: int
    marke: str
    daten_pos: int
    sectorsize: int


def lies(log: BinaryIO) -> list[Eintrag]:
    log.seek(0)
    kopf = log.read(SUPER.size)
    if len(kopf) < SUPER.size:
        raise ValueError("Protokoll ohne Superblock")
    magic, version, anzahl, groesse = SUPER.unpack(kopf)
    if magic != MAGIC or version != 1 or groesse not in (512, 1024, 2048, 4096):
        raise ValueError(f"kein dm-log-writes-Protokoll: magic={magic:#x} version={version} sectorsize={groesse}")
    ende = log.seek(0, os.SEEK_END)
    pos, liste = groesse, []
    for nr in range(anzahl):
        log.seek(pos)
        block = log.read(groesse)
        if len(block) < groesse:
            raise ValueError(f"Protokoll bei Eintrag {nr} abgeschnitten")
        sector, nr_sectors, flags, data_len = ENTRY.unpack_from(block)
        marke = ""
        if flags & MARK:
            if data_len > groesse - ENTRY.size:
                raise ValueError(f"Eintrag {nr}: Marke zu lang")
            marke = block[ENTRY.size:ENTRY.size + data_len].decode("ascii", "replace")
        elif data_len:
            raise ValueError(f"Eintrag {nr}: eingebettete Daten werden nicht unterstützt")
        daten = 0 if flags & DISCARD else nr_sectors * groesse
        if pos + groesse + daten > ende:
            raise ValueError(f"Eintrag {nr}: Daten abgeschnitten")
        liste.append(Eintrag(nr, sector, nr_sectors, flags, marke, pos + groesse, groesse))
        pos += groesse + daten
    return liste


def grenzen(eintraege: list[Eintrag]) -> list[int]:
    """Einträge, nach denen ein Stromausfall geprüft wird: jede FLUSH- oder FUA-Grenze."""
    return [e.nr for e in eintraege if e.flags & (FLUSH | FUA)]


def anwenden(log: BinaryIO, ziel: BinaryIO, eintraege: list[Eintrag], von: int, bis: int) -> None:
    """Spielt `eintraege[von:bis]` auf `ziel` ein."""
    groesse_ziel = ziel.seek(0, os.SEEK_END)
    for e in eintraege[von:bis]:
        laenge = e.nr_sectors * e.sectorsize
        ab = e.sector * e.sectorsize
        if not laenge:
            continue
        if ab + laenge > groesse_ziel:
            raise ValueError(f"Eintrag {e.nr} schreibt hinter das Ziel")
        ziel.seek(ab)
        if e.flags & DISCARD:
            rest = laenge
            while rest:
                stueck = min(rest, 1 << 20)
                ziel.write(bytes(stueck))
                rest -= stueck
        else:
            log.seek(e.daten_pos)
            ziel.write(log.read(laenge))


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("befehl", choices=["liste", "anwenden"])
    p.add_argument("--log", required=True)
    p.add_argument("--ziel")
    p.add_argument("--von", type=int, default=0)
    p.add_argument("--bis", type=int)
    a = p.parse_args(argv)
    with open(a.log, "rb") as log:
        eintraege = lies(log)
        if a.befehl == "liste":
            for e in eintraege:
                print(e.nr, e.sector, e.nr_sectors, e.flags, e.marke)
            return 0
        if not a.ziel or not stat.S_ISREG(os.lstat(a.ziel).st_mode):
            print("logwrites: --ziel muss eine vorhandene reguläre Datei sein", file=sys.stderr)
            return 2
        with open(a.ziel, "r+b") as ziel:
            anwenden(log, ziel, eintraege, a.von, len(eintraege) if a.bis is None else a.bis)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
