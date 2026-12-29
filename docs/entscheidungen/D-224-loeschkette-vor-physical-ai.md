# D-224 — Löschung ist Release-Bedingung, Physical AI entfällt

**Status:** Angenommen 2026-12-24 (Weisung des Besitzers), neu gefasst 2026-12-29 durch `D-240` und `D-242` · **SPEC:** §9.2.1, §10

## Kontext
Die Weisung vom 2026-12-24 stellte die Löschkette vor alle Arbeit, weil sie Lücken hatte. Die meisten sind geschlossen; der uneingeschränkte Vorrang verzögert inzwischen das Produkt.

## Festlegung
1. `L-1` bis `L-9` (`SPEC §9.2.1`) bleiben Freigabebedingung für 1.0.
2. Der Vorrang gilt für **Fehler**: Ein falscher Löscherfolg oder ein Rest in aktiven Dateien geht jeder Funktionsarbeit vor. Zusätzliche Härtung ohne belegten Fehler tut es nicht.
3. Physical AI ist gestrichen, nicht mehr zurückgestellt. Vorbereitete Typen, Ports und Profile werden entfernt (`B-1210`, `B-1211`).
4. Sicherungen bleiben an die Löschliste gebunden (`B-782`).

## Abnahme
`SPEC §10` Gate A; Streichaufträge erledigt.
