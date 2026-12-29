# D-244 — D-240 bis D-243 sind endgültig; Ergänzungen aus der Zweitprüfung

**Status:** Angenommen 2026-12-29 (Besitzer: die Entscheidungen übernehmen, mit dem Besten aus den zwei unabhängigen Recherchen, und umsetzen) · **Ändert:** `D-240`, `D-241`

## Kontext

Zwei unabhängige Recherchen wurden gegen Code und `evidence/` stichprobenhaft geprüft. Sie stützen die Richtung (Server, Systemhäuser, Abbruchregeln, Gestrichenes). Ihre Forderung, den Speicherkern sofort durch SQLite zu ersetzen, ruht auf veralteten oder falsch belegten Zahlen; übernommen wird keine Zahl ohne Nachschlagen.

## Festlegung

1. `D-240` bis `D-243` gelten ohne Vorbehalt. Die Lizenz bleibt AGPL mit Doppellizenz, bis der Fachanwalt (`B-1225`) anderes rät: Eine Freigabe unter Apache-2.0 ließe sich nicht zurückholen.
2. **Kontrollpunkte** zusätzlich zu `D-240` Nr. 7: Am 2027-03-29 (Tag 90) wird der Stand der Gespräche und Zusagen geprüft. Am 2027-06-27 (Tag 180) gilt: Weniger als drei zahlende Kunden mit zusammen mindestens 10.000 € beenden die Produktarbeit.
3. **SQLite-Versuch** (`B-1229`), befristet bis 2027-02-28: SQLite als Schlüssel-Wert-Speicher hinter dem heutigen Commit-Vertrag, gemessen an derselben Tabelle wie `D-241` Nr. 4. Er ersetzt nichts; er macht den Ausstieg nach `D-241` Nr. 5 belegbar und billig.
4. **Betriebsrat-Modus** (`B-1230`): Der Server speichert standardmäßig keine Suchanfragen mit Personenbezug (§ 87 Abs. 1 Nr. 6 BetrVG, anwaltlich zu prüfen).
5. **Haftungsrahmen** vor dem ersten bezahlten Vertrag: Kapitalgesellschaft und IT-Haftpflicht (`B-1225`).
6. Personensuche (`B-766`), Fristen-Zeitplaner im Server (`B-761`), Reranker (`B-1208`) und Messung mit GermanQuAD (`B-1069`) standen schon fest und werden durch die Recherchen bestätigt.

## Abnahme

`B-1229` liefert Rohdaten unter `evidence/`; `B-1230` hat einen Test am Server.
