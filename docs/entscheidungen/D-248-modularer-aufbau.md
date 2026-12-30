# D-248 — Modularer Aufbau und Rückholung der Fähigkeiten

**Status:** Angenommen 2026-12-30 (Weisung und Antworten des Besitzers) · **Ändert:** `D-245` Nr. 2 und 3 · **Ergänzt durch:** `D-247` · **SPEC:** §2.4, §3.2, §9, §11

## Kontext

Der Besitzer will alle Fähigkeiten auf der heutigen Basis zurück: sauber entkoppelt, einzeln einbindbar, fein konfigurierbar. Die alten Stände (31.10., 10.11) bauen nicht als Ganzes; sie sind Teilequelle, keine Vorlage zum Kopieren. Die Einstiegskriterien für Sandbox und KV-Cache aus `D-245` Nr. 2 sind aufgehoben.

## Regeln für jedes Modul

1. Eigene Crate. Sie hängt nur von `contextra-types`, `contextra-ports` und dem Nötigsten ab; der Kern hängt nie von ihr ab. Ports statt Querverweise; ein neuer Trait nur, wenn der Kern das Modul rufen muss.
2. Einbindung über ein gleichnamiges Feature der Fassade, **standardmäßig aus**. Ohne Feature kompiliert keine Abhängigkeit des Moduls mit; `tests/arch` prüft das.
3. Eine Konfiguration als eigener Typ mit `Default`, Prüfung beim Bauen (ablehnen statt klemmen) und Obergrenzen für jede Menge im Speicher und auf der Platte.
4. Wer Daten hält, nimmt am Löschen teil: `erase` und Löschfrist erfassen sie, mit Test. Ohne diesen Test wird das Modul nicht übernommen.
5. Harte Regeln aus `AGENTS.md` gelten: Zero-Panic, Fehler nie verschlucken, `unsafe` nur in den zwei Inseln, Tests zurückgeholten Codes nie abschwächen. Was nicht trägt, bleibt draußen und steht mit Grund im Backlog.
6. Zurückgeholt wird die kleinste tragende Fassung; experimentelle Verfahren nur hinter eigenem Feature und mit Test.

## Module und Reihenfolge

| Welle | Modul (Feature) | Inhalt |
| --- | --- | --- |
| 0 | Kern | Pins, Historiengrenze, Lesen je Sequenz, `as_of` |
| 1 | Aufbewahrung; `sandbox`, `kvcache` | Historie je Sammlung; begrenzte WASM-Ausführung; Präfix-Cache |
| 2 | `checkpoint`, `graph` | benannte Stände; zeitlich gültige Kanten und Traversierung |
| 3 | `branch`, `agent`, `python` | Zweige; Nachspielen von Entscheidungen; Python-Anbindung |
| 4 | `cognition`, `router`, `adapt`, `infer-onnx`, `infer-candle` | Konsolidierung, Modellwahl, lokale Inferenz |

Nicht zurückgeholt werden die DSGVO-Produktteile (`erasure`, `audit-export`, `avv-generator`, `license`).

`graph` speichert nichts selbst: Die Kanten sind die Relationen der Chunks (`D-202`), das Modul lädt je Abfrage einen begrenzten Ausschnitt. Damit kommt die Crate zurück, die das Gate `G2` als entfallen führte; der alte Port und die übrigen dort gesperrten Verfahren bleiben verboten.

## Historie und Löschen

- **Historie je Sammlung wählbar.** Standard: aus; `L-4` gilt wie bisher auch für überschriebene Fassungen. Eingeschaltet bleiben überschriebene Fassungen nach Fenster oder Checkpoint erhalten, ohne Löschfrist.
- **Ein Pin oder Checkpoint geht der Löschfrist nur in Sammlungen mit eingeschalteter Historie vor.**
- **Ausdrückliches Löschen (`erase`) und Zurückziehen (`delete`) wirken im Hauptstand und in allen Zweigen**, auch wenn sie in einem Zweig ausgeführt werden. `erase` entfernt alle Fassungen; historische Abfragen zeigen Gelöschtes nie. Zurückgezogenes behält seine Löschfrist in jeder Sammlung.
- `L-1` bis `L-9` werden nicht schwächer; die Tests für Sammlungen ohne Historie bleiben unverändert.

## Aufträge

Wurzel-`BACKLOG.md`, „Module“.

## Abnahme

Je Modul: baut allein, mit und ohne Feature; Tests grün; bei Datenhaltung ein Löschtest; Eintrag in `capabilities.toml` und `docs/WORKSPACE_MAP.md`.
