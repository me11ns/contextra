# D-243 — Server, Schnittstellen, Kompatibilität und Verteilung

**Status:** Angenommen 2026-12-29 · **Ändert:** `D-172`, `D-199`, `D-225` (MCP) · **SPEC:** §2.4, §8, §9.3 · **Geändert durch:** `D-245` (Server, Konnektoren und Verteilung ruhen)

## Kontext

Heute gibt es eine Rust-Bibliothek, eine CLI und MCP über stdio. Ein geöffneter Store sperrt sein Verzeichnis: Zwei Programme können ihn nicht gleichzeitig nutzen. Open WebUI bindet MCP laut eigener Dokumentation nur über „Streamable HTTP“ an (Suchauszug 2026-12-29, Seite nicht selbst abrufbar); der stdio-Server passt dort nicht ohne Brücke. Er meldet zudem die alte Protokollfassung `2024-11-05` (`crates/contextra-mcp/src/server_dispatch.rs:189`).

## Festlegung

### 1. Ein Serverprozess

Neues Crate `contextra-server` in Ring 4 auf der Fassade. Er ist der einzige Besitzer der Stores und damit die Antwort auf die Verzeichnissperre. Der Kern bleibt ohne Netzwerkport (`INV-EGRESS-1`). Für HTTP, TLS und OIDC werden verbreitete Bibliotheken genutzt, kein Eigenbau.

### 2. Schnittstellen

- **REST mit OpenAPI 3.1** unter `/v1`: Suche, Kontext mit Fundstellen, Dokumente, Sammlungen, Quellen, Löschung, Hold, Personensuche, Protokoll, Zustand. Innerhalb von `/v1` wird nur ergänzt.
- **MCP über Streamable HTTP** in der aktuellen Protokollfassung mit denselben Rechten. Freigegeben werden dort zuerst nur Lesewerkzeuge. Stdio bleibt für lokale Nutzung. Ob der eigene Protokollteil erweitert oder `rmcp` genutzt wird, entscheidet der kleinere geprüfte Aufwand; die Gründe aus `D-225` (Inhalte im Log, Abriss laufender Löschungen) sind dann Testfälle.
- **Python:** ein dünner Client aus der OpenAPI-Beschreibung, dazu ein Retriever-Beispiel für LangChain oder LlamaIndex. Keine nativen Bindungen, keine C-Schnittstelle, bevor ein zahlender Kunde sie verlangt.
- **Rust-Fassade** bleibt für OEM; sie hat vor 1.0 keine Stabilitätszusage.

**Umsetzung (`B-1203`, 2026-12-29, nur lesend):**

- **Eigenbau statt `rmcp`.** Gebraucht werden sechs Methoden ohne Sitzung und ohne Rückkanal (gut 400 Zeilen in `mcp.rs`, Prüfung der Köpfe eingeschlossen). `rmcp` 3.17.1 schreibt weiterhin ganze Nachrichten auf `trace` (`transport/streamable_http_server/tower.rs`), also Suchtexte; dazu käme die Brücke zwischen seinem Dienst und `auth.rs`. Der Protokollteil von `contextra-mcp` ist an stdio, einen Store und Schreibwerkzeuge gebunden und wird nicht geteilt.
- **Beide Fassungsfamilien.** Open WebUI nutzt laut seinem Quelltext ab 0.13 die Bibliothek `mcp` 2.3.0 (`2026-07-28`, sonst Rückfall), bis 0.12 `mcp` 1.x mit `initialize`. Der Server bedient deshalb auch `2025-11-25` und `2025-06-18`, ohne Sitzung. Geprüft mit `mcp` 2.3.0 und 1.27.2, nicht mit Open WebUI selbst.
- **Gleiche Rechte durch gleiche Funktionen:** REST und MCP rufen `ops.rs`.
- **`Origin`:** auf allen Wegen; ohne Eintrag in `allowed_origins` wird jede Anfrage mit `Origin` abgewiesen. CORS gibt es nicht.
- **Gründe aus `D-225`:** Test ohne Inhalte im Protokoll auf Stufe `trace` (`tests/protokollstille.rs`); Ende wartet auf laufende MCP-Anfragen; schreibende Werkzeuge gibt es nicht. Bevor Löschen dazukommt, muss es vom Abbruch der Anfrage entkoppelt sein (`B-1260`).

### 3. Identität und Rechte

- Menschen: OIDC über den vorhandenen Dienst (Entra ID, Keycloak). Programme: Zugriffsschlüssel mit festem Bereich, nur gehasht gespeichert. Keine Kennwörter im Produkt.
- Gruppen aus der Anmeldung werden auf die vorhandenen Dokument-Labels abgebildet und **vor** der Suche angewandt.
- **Im Server gilt „ohne Recht unsichtbar“:** Ein Dokument ohne Label sieht nur die Verwaltung. Die Bibliothek behält ihre offene Regel, der Server weist unbeschrifteten Ingest ab. Freigabe an alle ist ein ausdrückliches Label.
- Ein KI-Werkzeug fragt im Namen der Person, nie mit einem Sammelkonto. Kann es das nicht, sieht es nur, was für alle freigegeben ist.
- Rollen: Lesen, Pflegen, Datenschutz (Personensuche, Löschen, Hold, Protokoll), Verwaltung.

**Umsetzung (`B-1201`, 2026-12-29):**

- Ein Recht ist Rollen, Labels, Stores und wahlweise Collections; es wirkt nur in diesem Bereich. `stores` ist Pflicht. Die Gruppe `*` gilt für jede angemeldete Person; ohne passende Gruppe gibt es kein Recht.
- Suchen dürfen Lesen und Verwaltung. Der Zustand zeigt ohne Verwaltung nur `status`, `version` und `schedule_running`.
- Ohne Anmeldung nur mit `auth.anonymous_loopback = true` und nur auf Loopback. `allow_unauthenticated_remote` ist gestrichen: Ein Netzzugang ohne Anmeldung widerspricht „ohne Recht unsichtbar“.
- JWT über `jsonwebtoken`, Signaturprüfung über `ring` (nur RSA und ECDSA). Grund: Der mitgelieferte Anbieter `rust_crypto` zieht `rsa` mit `RUSTSEC-2023-0071`, `aws_lc_rs` einen C-Bau mit Lizenzausnahme; `jsonwebtoken` 9 hat eine bekannte Schwäche bei `nbf` und `exp`.
- Zugriffsschlüssel haben 256 Bit Zufall und stehen als SHA-256 in der Konfiguration.

### 4. Quellen

Reihenfolge: Dateifreigabe (SMB/NFS als eingehängtes Verzeichnis mit Rechten aus einer Zuordnungsdatei, danach aus den ACLs), Microsoft 365, danach nach Nachfrage. Jeder Konnektor liefert vier Dinge oder wird nicht ausgeliefert: Inhalt, Rechte, Änderungen, **Löschungen**. Abgleich mit dauerhaftem Fortschrittsstand; ein nicht erreichbares Quellsystem ist nie ein Löschsignal. OCR und schwierige PDF laufen über einen getrennten Prozess (Docling oder Tesseract), nicht im Kern.

**Umsetzung (`B-1204`, 2026-12-30, eingehängtes Verzeichnis mit Zuordnungsdatei):**

- **Ausgangsbefund:** `ingest_path` zieht bei einem leeren Verzeichnis alle Dokumente unter der Wurzel zurück. Ein nicht eingehängter Einhängepunkt ist genau das. Der Abgleich ist deshalb ein eigener Weg der Fassade (`sync_share`), der dieselbe Zerlegung nutzt, aber nie selbst beim Auflisten löscht.
- **Markierung:** Die Wurzel trägt `.contextra-quelle`. Ohne sie, vor und nach dem Auflisten geprüft, wird nichts aufgenommen und nichts gelöscht. Ein leerer Einhängepunkt trägt sie nicht.
- **Löschen nur mit Beleg:** Die Datei muss mit „nicht vorhanden“ antworten; jeder andere Fehler und jedes nicht lesbare Verzeichnis behält. Mehr als `max_removals`, ab sechs ein größerer Anteil als `max_removal_percent`, oder der ganze Bestand warten auf Bestätigung der genauen Menge (BLAKE3 über die Schlüssel). Dazu zählen Dateien, die nach einer Änderung keinen Text mehr ergeben. Umbenennungen (gleicher Inhalt kam im selben Lauf neu hinzu) zählen nicht. Gelöscht wird über `erase_batch` (`Purged`, Ableitungen mit, Löschliste, Holds). Nach einer Umbenennung bleibt die alte Stelle unbelegt (`unproven`), weil derselbe Text weiter gespeichert ist.
- **Rechte zuerst:** Entzogene Labels wirken vor dem Zugriff auf die Freigabe, auch bei Ausfall, durch ein Manifest ohne neuen Inhalt (`set_acl_labels`, ohne Embedding-Provider). Neue kommen erst hinzu, wenn die Datei gelesen wurde. Was die Datei nicht mehr nennt, bekommt `contextra:gesperrt`; ein leeres Label-Set wäre unbeschriftet. Unzugeordnete neue Dateien werden abgewiesen. Ist die Zuordnungsdatei fehlerhaft, ändert der Lauf nichts.
- **Fortschritt:** Jede Datei ist ein Commit mit ihrem Inhalts-Hash; ein abgebrochener Lauf wird fortgesetzt. `state_file` hält Zustand, Zeiten und wartende Menge.
- **Bestätigungsweg:** `contextra-server bestaetigen <konfiguration> <store> <kennung>` legt eine Datei neben `state_file`; der nächste vollständige Lauf verbraucht sie. Grund gegen einen REST-Endpunkt: kein schreibender Netzweg, kein Recht, das sich aus der Freigabe oder einem KI-Werkzeug erreichen ließe, und keine Löschung hinter einer abbrechbaren Anfrage (`B-1260`). Wer bestätigt, braucht Dateirechte auf dem Server. `rights_file` und `state_file` müssen außerhalb der Freigabe liegen.
- **Restgrenzen:** Unter Legal Hold wirkt kein Rechteentzug (`B-791`); eine in Contextra gelöschte, in der Freigabe verbliebene Datei wird neu aufgenommen (`B-792`); außerdem `B-1265` bis `B-1267` und `B-790`.

### 5. Betrieb und Kompatibilität

- Lieferung: Linux `x86_64` und `aarch64` als Programm und Container, signiert, mit Stückliste. Windows und macOS nur für Bibliothek und CLI, ohne Zusage.
- Aktualisierung vor 1.0: Neuaufbau aus den Quellen ist zulässig. Löschliste, Holds, Protokoll und Einstellungen müssen jeden Wechsel überstehen und haben ein eigenes, versioniertes Format. Ab 1.0 gilt Migrationspflicht.
- Export aller Dokumente, Metadaten und Protokolle als JSON Lines, damit kein Kunde gefangen ist.
- Schnellstart und Schnittstellenbeschreibung deutsch und englisch, Code-Kommentare deutsch.
- Eine schmale Verwaltungsseite (Quellen, Zustand, Personensuche, Löschaufträge) ist erlaubt, ein Chat nicht.

### 6. Verteilung

Am Code belegt: ein Prozess je Store, keine Replikation, kein Knotenbegriff. Ein Cluster mit gemeinsamem Schreibzustand ist grundsätzlich baubar, aber für die Zielgröße unnötig und für die Löschung schädlich: Jede Kopie ist ein Ort, an dem Daten überleben.

| Stufe | Inhalt | Auslöser |
| --- | --- | --- |
| 1 | Ein Server, mehrere Stores (Mandant oder Bereich), feste Zuordnung | Pilotfassung |
| 2 | Warmstandby: Sicherung plus Löschliste plus Quellabgleich auf einem zweiten Rechner, Umschaltung von Hand; eine Löschung gilt erst als überall erledigt, wenn der zweite Knoten quittiert | erster Vertrag, der Ausfallsicherheit bezahlt |
| 3 | Aufteilung der Stores auf mehrere Server hinter einem Verteiler | Bestand über der Grenze aus `D-240` Nr. 6 |
| 4 | Automatische Umschaltung mit Konsensprotokoll (`openraft`) | nur mit Vertrag, der sie finanziert |

Eigenes Konsensprotokoll, geteilter Objektspeicher und Schreiben auf mehreren Knoten sind ausgeschlossen.

## Abnahme

Rechtematrix als Test (Person, Gruppe, Sammlung, jede Oberfläche: 0 Treffer außerhalb der Rechte, auch in Zählern und Fehlertexten); derselbe Suchfall über REST und MCP liefert dieselben Fundstellen; Schnellstart durch eine fremde Person (`D-240` Stufe 1).
