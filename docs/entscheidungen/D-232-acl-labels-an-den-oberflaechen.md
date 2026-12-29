# D-232 — ACL-Labels an Fassade und MCP

**Status:** Angenommen 2026-12-29. · **SPEC:** §9.3, `INV-SEARCH-3`, `INV-CACHE-2` · **Backlog:** `B-773`

## Kontext

Die Engine filtert jeden Lesezugriff nach einer festen Regel (`search/scope.rs`): Ein Dokument ohne Label sieht jeder Aufrufer des Mandanten, ein Dokument mit Label nur ein `Principal` mit mindestens einem davon. Bibliotheksnutzer konnten das über `CollectionHandle` verwenden. `ingest_path`, `search_text`, `recall` und alle MCP-Werkzeuge setzten dagegen nie ein Label und lasen mit leerem `Principal`: Über diese Oberflächen war nichts beschränkbar, und ein über die Bibliothek beschränktes Dokument war über seine Quelle weder lösch- noch prüfbar (`B-773`).

## Festlegung

1. **Der Aufrufer ist die Instanz.** Der Host gibt ihr Labels mit `ContextraBuilder::with_acl_labels`; `contextra::principal(&db)` ist der `Principal` aller Lesewege der Fassade und des MCP-Servers. Ohne Labels sieht sie nur unbeschränkte Dokumente. MCP: Umgebungsvariable `CONTEXTRA_MCP_ACL_LABELS` (kommagetrennt), gesetzt vom Betreiber. Kein Werkzeugargument wählt die Leserechte.
2. **Setzen beim Anlegen.** Fassade: `contextra::ingest_path_with_labels`; eine leere Menge gibt ausdrücklich frei. MCP: Argument `acl_labels` von `contextra_insert`/`contextra_upsert`, nur aus den Labels des Servers. CLI: `ingest --acl-labels`; `search --acl-labels` gibt die Leserechte, denn der Aufrufer der CLI ist der Host. Eine leere Liste ist dort ein Bedienfehler.
3. **Kein stilles Freigeben.** Ohne Angabe behält eine neue Fassung die Labels der alten. MCP lehnt das Überschreiben eines für den Server unsichtbaren Dokuments ab. Legt `ingest_path` ein neues Dokument mit dem Inhalt eines beschränkten an (umbenannt, kopiert), erbt es dessen Labels (`B-784`).
4. **Verwaltung sieht alles.** Löschen, Vorschau, Nachweis, Legal Hold, Neueinlesen und das Nachholen von Embeddings erfassen beschränkte Dokumente unabhängig von den Labels der Instanz (`CollectionHandle::source_keys`). Eine Beschränkung darf keinen Rest beim Löschen erzeugen.

## Garantie und Grenzen

Labels sind eine **Lesefilterung innerhalb eines Prozesses, der dem Host vertraut**, keine Authentifizierung und keine Verschlüsselung je Label.

- Wer die Bibliothek aufruft, die Umgebung des MCP-Servers setzt oder das Datenverzeichnis samt Schlüssel besitzt, kommt an jeden Inhalt.
- Labels beschränken nicht das Löschen: Wer `--allow-write` bzw. `--allow-erase` hat, kann beschränkte Dokumente ausblenden oder löschen und erfährt dabei aus Zählern und Kennungen, dass es sie gibt.
- Ein MCP-Client erfährt an der Ablehnung eines Schreibens und an `contextra_erase_status`, dass eine Kennung belegt ist.
- Die Vererbung hängt am Dateiinhalt: Eine geänderte und zugleich umbenannte Datei sowie eine nach einer Abweisung wieder aufgenommene entstehen unbeschränkt. Ein beschränktes Verzeichnis ist daher stets mit Labels einzulesen.
- Die CLI kann vorhandene Labels nicht entfernen.

## Abnahme

`crates/contextra/tests/ps_acl.rs`, `contextra-mcp` (`acl`-Tests in `src/tests.rs`).
