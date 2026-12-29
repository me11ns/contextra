# D-240 — Produktausrichtung: Contextra Server für souveräne Unternehmensintelligenz

> **Vorläufig (Besitzer, 2026-12-29):** noch nicht endgültig. Erst wird mit einer unabhängigen Prüfung verglichen. Bis dahin keinen Code, Zweig oder Vertrag aufgrund von `D-240` bis `D-243` streichen (`B-1200`, `B-1210`, `B-1228` ruhen).

**Status:** Angenommen 2026-12-29 (Weisung des Besitzers, Festlegung durch den beauftragten Entscheider) · **Führend** für Produkt, Zielkunde, Erlös, Nicht-Ziele · **Ersetzt:** `D-180`, `D-187`, `D-189`, `D-190`, `D-195`, `D-200`, `D-204` · **Ändert:** `D-186`, `D-188`, `D-192`, `D-199`, `D-202`, `D-203`, `D-205`, `D-224`, `D-225` · **Folgeentscheidungen:** `D-241` (Speicherkern), `D-242` (Löschniveau), `D-243` (Server, Schnittstellen, Verteilung) · **SPEC:** §2, §7, §8, §10

## Kontext

Contextra wurde nacheinander als Robotik-Gedächtnis, Agenten-Datenbank, versioniertes Gedächtnis und Löschkern gebaut. Jede Richtung hat Entscheidungen hinterlassen, die spätere stützen sollten. Das Ergebnis am Code (`504b624ce`, statisch geprüft):

- **Vorhanden:** deutsche Volltextsuche, Vektorsuche, Hybridsuche mit Vorfilter, Ingest für PDF, DOCX, RTF und E-Mail, Löschkette mit Beleg, Legal Hold, Verschlüsselung mit Schlüssel je Dokument, CLI und MCP über stdio.
- **Fehlt:** ein Server, Anmeldung, Rechte an den Oberflächen (in Arbeit, `B-773`), Konnektoren, Abgleich gelöschter Quelldateien, Personensuche, Sicherung mit Löschnachlauf, jede Sprachanbindung außer Rust.
- **Verhältnis:** `contextra-store` umfasst rund 70.000 Zeilen, die Fassade 3.850. Der Aufwand lag im Speicherkern, nicht dort, wo ein Unternehmen kauft.

## Optionen

| Option | Urteil |
| --- | --- |
| **A: Bibliothek für Softwarehersteller (OEM) zuerst**, so der Strategiebericht vom 2026-12-29 | Verworfen als Einstieg. Ein Hersteller bindet seinen Datenbestand nicht an eine Bibliothek vor 1.0 mit einem Autor, ohne Python, ohne Server und ohne Referenz. Der Verkauf dauert lang, und die Lizenz ist kein starker Hebel: Alle Fassungen vor dem 2026-12-22 stehen unter `MIT OR Apache-2.0`. |
| **B: Vollständige KI-Plattform mit Chat und Modellbetrieb** | Verworfen. Onyx und Open WebUI liefern das offen und mit großen Teams, Copilot liefert es mit. Eine Einzelperson verliert dieses Rennen. |
| **C: Reiner Löschdienst** | Verworfen. Ohne die Suche gibt es keinen täglichen Nutzen und kein Budget. |
| **D: Wissensserver für das eigene Haus**, der Quellen, Rechte, Suche und Löschung verbindet und sich an vorhandene KI-Oberflächen anschließt | **Gewählt.** Er verkauft ein Ergebnis statt einer Komponente, nutzt fast alles Vorhandene und meidet den Wettbewerb um den besten Chat. |

## Festlegung

### 1. Produkt

**Contextra Server** ist ein selbst betriebener Wissensdienst: ein Programm oder Container auf einem Rechner des Kunden oder seines europäischen Betreibers. Er liest Unternehmensquellen, übernimmt deren Rechte, beantwortet Suchanfragen von Menschen und KI-Werkzeugen mit Fundstelle und zieht Löschungen aus der Quelle nach. Zugang: REST mit OpenAPI und MCP über HTTP (`D-243`).

Der Satz für den Käufer: *„Ihre KI-Werkzeuge finden internes Wissen, sehen nur, was die fragende Person sehen darf, und was gelöscht werden muss, verschwindet auch aus der KI, mit Protokoll.“*

Verkaufsargument ist die Verbindung aus Rechten, deutscher Suche und nachvollziehbarer Löschung in einem kleinen, offline lauffähigen Programm. Keines davon allein trägt.

### 2. Zielkunde

- **Zuerst:** Unternehmen und Einrichtungen in Deutschland, Österreich und der Schweiz mit 50 bis 1.000 Beschäftigten, eigenem Dateiserver oder Microsoft 365 und Bedenken gegen eine US-Cloud. Käufer ist die IT-Leitung, Mitentscheider sind Datenschutz und Betriebsrat.
- **Weg:** IT-Systemhäuser und Integratoren, die lokale KI schon aufbauen. Sie haben Zugang und betreiben den Server; eine Einzelperson kann keine hundert Endkunden betreuen.
- **Danach:** Hersteller von Dokumentenverwaltung, Kanzlei- und Praxissoftware (OEM) auf demselben Kern, wenn eine Referenz besteht.
- **Nicht zuerst:** Kliniken und Behörden (Vergabe, Zertifikate), Konzerne (Glean, Copilot), Entwickler als zahlende Gruppe.

### 3. Erlös

Alle Beträge sind **Hypothesen** und werden mit den Piloten geprüft. Vergleich: amber nennt für „Business“ 17,99 € je Lizenz und Monat ab 50 Nutzern (Preisseite, abgerufen 2026-12-29), also rund 10.800 € im Jahr bei 50 und 54.000 € bei 250 Nutzern, dort samt Chat und Modellen. Contextra liefert beides nicht mit und muss deutlich darunter liegen.

| Angebot | Startpreis netto | Inhalt |
| --- | --- | --- |
| Bezahlter Pilot | 7.500 € fest, 12 Wochen | eine Installation, eine Quelle, Abschlussbericht; die Hälfte wird auf das erste Jahr angerechnet |
| Server bis 50 Nutzer | 6.000 € im Jahr | gepflegte, signierte Fassungen, Sicherheitskorrekturen, E-Mail-Unterstützung |
| Server bis 250 Nutzer | 18.000 € im Jahr | dazu Konnektoren und Gruppenabgleich |
| Server bis 1.000 Nutzer | 36.000 € im Jahr | dazu Warmstandby |
| Systemhaus | 30 % Nachlass | Erstunterstützung liegt beim Partner |
| OEM | ab 25.000 € im Jahr | Einbau ohne AGPL-Pflichten, je Vertrag |

Abgerechnet wird je Installation in Nutzerstufen, nicht je Sitz: Eine Zählung je Person schreckt breite Nutzung ab und wirft Fragen der Mitbestimmung auf. Zehn Kunden der mittleren Stufe über Partner ergeben 126.000 € im Jahr.

**Was offen ist und was bezahlt wird.** Offen unter AGPL bleiben Kern, Server, Dateifreigabe-Abgleich, Rechte und Löschung; Datenschutz wird nicht zur Bezahlfunktion. Weil die AGPL die interne Nutzung kostenlos erlaubt, braucht der Kauf einen eigenen Grund. Geschlossen und in einem getrennten Repository entstehen deshalb: der Konnektor für Microsoft 365 samt Gruppenabgleich, der Warmstandby und die signierten Langzeitfassungen.

### 4. Nicht-Ziele

Eigener Chat, Modellbetrieb oder Training, allgemeine Agentenplattform, gehosteter Dienst des Herstellers, eigene Benutzer- und Kennwortverwaltung (stattdessen Anmeldung über den vorhandenen Dienst), Wissensgraph mit automatischer Extraktion, Robotik, Echtzeit, C-Schnittstelle, Kleinstgeräte, selbstlernende Regelung, eigenes Verteilungsprotokoll, Rechtsberatung.

### 5. Was nützt und was behindert

| Nützt, bleibt | Behindert, geht |
| --- | --- |
| geringer Speicherbedarf und kurze Antwortzeit: läuft neben dem Sprachmodell auf einem Rechner | Ziele für Kleinstgeräte, 50-ms-Start, Schreibschonung von Flash |
| ein Programm ohne Fremddienste, offline | Verbot jeder Serverfunktion im Produkt |
| deutsche Zerlegung zusammengesetzter Wörter, Vorfilter vor der Suche | Kognition, Vergessen, Regelkreise, Pfadsuche im Graphen |
| Löschkette mit ehrlicher Meldung, Legal Hold | signierter Eigenbeweis, Hardware-Anker, Härtung gegen den eigenen Betreiber |
| kein `panic!`, feste Abhängigkeiten, Fehlerinjektion | Umbau des Speicherkerns ohne Kundennutzen, drei Zielarchitekturen gleichzeitig |

### 6. Grenzen, die jede Aussage nennt

- Auslegungsziel je Installation: 1 Million Textabschnitte, 8 GB Arbeitsspeicher, 4 Kerne ohne Sprachmodell. **Ungeprüft**; am HEAD gibt es nicht einmal für 100.000 gültige Werte (`C-04`, `C-05`).
- Verschlüsselt höchstens 519.178 Dokumente je Store (`D-229`). Größere Bestände werden nach Bereichen auf mehrere Stores verteilt.
- Unzulässig bleiben „DSGVO-konform“, „zertifiziert“, „rückstandsfrei“ und „automatische Fristen“ als Produktaussage. Zulässig: „unterstützt die Umsetzung von Löschpflichten“, mit der Garantiegrenze aus `SPEC §9.2`.

### 7. Ablauf mit Abbruchregeln

| Stufe | Fertig, wenn | Abbruch oder Kurswechsel |
| --- | --- | --- |
| **0 Fundament** | Rechte wirken an allen Oberflächen, kein Store sieht nach einem Fehler leer aus, Löschungen überleben eine Rücksicherung, Altlasten sind entfernt | — |
| **1 Pilotfassung** | eine fremde Person kommt mit der Anleitung in 30 Minuten vom leeren Linux-Rechner zur ersten Antwort mit Fundstelle in Open WebUI; eine in der Freigabe gelöschte Datei ist nach dem nächsten Abgleich nicht mehr auffindbar | Kein Beginn weiterer Konnektoren vor dem ersten Pilotvertrag |
| **2 Bezahlte Piloten** | drei Piloten laufen, mindestens zwei verlängern in ein Jahresabo | Bis 2027-03-31 keine 10 geführten Gespräche und 3 schriftlichen Zusagen über einen bezahlten Piloten: Funktionsarbeit hält an, das Angebot wechselt auf einen benannten OEM-Kunden oder wird eingestellt |
| **3 Version 1.0** | Gate A aus `SPEC §10` grün, Lizenz- und Herstellerfragen anwaltlich geklärt, Externe haben Rechte und Löschweg geprüft | Ohne diese Prüfungen kein Verkauf über Piloten hinaus |

### 8. Nur außerhalb des Codes zu klären

- **Kundengespräche:** Zahlungsbereitschaft, Startquelle (Dateiserver oder SharePoint), Vertriebsweg.
- **Fachanwalt:** Herstellerpflichten nach dem Cyber Resilience Act (Meldepflichten seit 2026-09-11, Hauptpflichten ab 2027-12-11), Haftung, Auftragsverarbeitung bei Fernwartung, zulässige Löschaussagen.
- **Urheberrecht am eigenen Code:** Ein großer Teil ist KI-erzeugt. Ob daran ein Schutz besteht, der AGPL und Doppellizenz trägt, ist vor dem ersten Lizenzverkauf zu klären. Auch deshalb liegt der Erlös auf Betrieb, Pflege und geschlossenen Zusatzteilen statt allein auf der Lizenz.

## Widerspruch zu früheren Vorgaben

- **Zum Strategiebericht:** Server vor Bibliothek, Server vor Formateinfrieren. Der Suchbestand ist aus den Quellen neu aufbaubar, ein Formatwechsel kostet vor 1.0 einen Neuaufbau und keinen Kunden. Dauerhaft bleiben müssen nur Löschliste, Holds und Protokoll; sie erhalten ein eigenes, einfaches Format.
- **Zu Aufträgen des Besitzers:** Der Store-Plan „0 tokio“ wird nicht zu Ende geführt (`D-241`). „Löschkette vor allem anderen“ gilt nicht mehr unbegrenzt, sondern bis zum Niveau aus `D-242`. „Nichts wird entfernt“ (`D-224` Nr. 5) und „keine Fremdlösung“ (`D-225`) sind aufgehoben.

## Unumkehrbar

Nichts davon löscht Git-Historie. Praktisch endgültig sind: die Zusagen für Robotik, C-Schnittstelle und Release 1.1/1.2, das Format 9S samt Entwurf und der Umbauzweig `wt/m4f-actor`, dessen Rückführung mit jedem Commit auf `main` teurer wird.

## Abnahme

`SPEC`, Register, `README.md`, `docs/CLAIMS.md` und Wurzel-`BACKLOG.md` nennen nur dieses Produkt. `python3 tools/ctx.py checks` ist grün.
