# D-247 — Verzweigung statt zerstörendem Restore

**Status:** Angenommen 2026-12-30 · **Ergänzt:** `D-245` Nr. 2 und 3, `D-248` · **SPEC:** §9.2.1, §11.4 bis §11.7

Die Festlegungen stammen vom Besitzer und in seinem Auftrag. Der frühere Entwurf „Löschen gegen Zeitreise“ aus `contextra-storage` wurde geprüft: Seine Löscheinheit (ein Schlüssel für alle Fassungen) entspricht dem Schlüssel je Dokument (`D-229`); der Code kompilierte nicht und wird nicht übernommen. **Zweige erhalten eigene Schlüssel:** Damit lässt sich ein verworfener Zweig physisch löschen. Folge: Bei 100.000 verschlüsselten Dokumenten passen nur etwa vier Zweige in einen Store (519.178 Schlüssel); `fork` lehnt dann vorab ab.

## Kontext (statisch geprüft, `94d699ed6`)

Weder Restore noch Zweig: `rollback_to_tx` unter den Stand wird abgelehnt. Datensätze, Vektoren und Manifeste hängen am Schlüssel mit Mandant und Collection-ID; Vektor-, Text- und Metadatensichten gibt es je Collection.

## Optionen

| Variante | Anlegen | Preis |
| --- | --- | --- |
| **A: Zweig ist eigene Sammlung, kopiert vom Stand** | O(Dokumente) | Platte, RAM und DEKs je Zweig |
| B: Delta-Sammlung über dem Elternstand | O(1) | zwei Sichten mischen, historische Sicht der Eltern nach Neustart, Grabsteine |
| C: Zweige im Store | O(1) | neues WAL-, Tabellen- und Manifestformat, Löschen neu nachweisen |

**Gewählt: A.** Kein neuer Lese-, Such- oder Indexweg; gelöscht wird je Mitglied über den geprüften Weg. B erst, wenn eine Messung zeigt, dass A nicht reicht.

## Festlegung (Soll, nichts davon ist gebaut)

1. **Familie** ist die Wurzelsammlung mit allen Zweigen. Zweig-ID ist die `CatalogColId` der neuen Sammlung, der Aufrufer gibt einen Namen.
2. **Grenzen:** Standard höchstens 8 Zweige je Wurzel und Tiefe 1; konfigurierbar, feste Obergrenze 64 Zweige und Tiefe 4 [P]. Darüber lehnt die Prüfung ab, sie klemmt nicht. Reicht der Platz in `subjects.kdb` nicht (519.178 DEKs, `D-229`), lehnt `fork` vorab ab.
3. **Anlegen (`fork`)** an einer `CommitSeq` oder einem Checkpoint: Familiensperre für Löschen, Hold, Rechte und `drop_collection`; Zweigeintrag `Building` dauerhaft vor dem ersten kopierten Byte; Dokumente seitenweise über den normalen Schreibweg kopieren (neuer DEK, kein neues Embedding, Rechte nach heutigem Stand); erst `Ready` ist Erfolg. Ein nicht mehr vorhandener Stand ist `SnapshotExpired`, nie ein anderer Stand. Nicht kopiert wird Gesperrtes, Gelöschtes und Zurückgezogenes; gemeldet wird nur die **Zahl** ausgelassener Dokumente. Zweige gibt es nur aus Sammlungen mit eingeschalteter Historie (`D-248`), sonst hielte ein Zweig eine überschriebene Fassung über die Löschfrist hinaus.
4. **Lesen und Schreiben** im Zweig sind gewöhnliche Zugriffe auf seine Sammlung, ohne Rückfall auf die Wurzel. Schreiben im Zweig ändert keine andere Sammlung. Der Zweig ist lebender Bestand bis `drop_branch`.
5. **Löschen:** `erase` und `delete` an **irgendeinem** Mitglied gelten für denselben Dokumentschlüssel in der **ganzen Familie**, auch wenn der Inhalt im Zweig geändert wurde. Bei `erase` werden alle Absichten in einem Commit angenommen, alle Mitglieder gesperrt und ausgeführt, erst dann geprüft; gemeldet wird die schwächste Stufe. Ein Hold an einem Mitglied führt zu `Restricted`. Historische Abfragen zeigen Gelöschtes und Zurückgezogenes nie.
6. **Rechte:** Label-Änderungen wirken auf die ganze Familie. **Wurzel:** `drop_collection` und `erase_tenant` entfernen alle Zweige mit. Die Löschliste fächert beim Nachspielen ebenso.
7. **Format:** ein versionierter KV-Eintrag `branch:{tenant}:{col}` (Version, Wurzel, `fork_seq`, Zustand, Zeit; keine Inhalte). Ein Store mit Zweigen trägt ein Merkmal, das **ältere Programmversionen ablehnen** (Formatgate), weil sie nur im Mitglied löschen würden.
8. **Neustart:** `Ready` wird geladen, `Building` über den Löschweg entfernt.
9. **Zusammenführen** eines Zweigs ist bis auf Weiteres Nicht-Ziel.
10. **Schnitt (`D-248`):** Zweigregister und familienweites Löschen liegen im Kern, weil auch ein Build ohne Feature vollständig löschen muss. `fork` und `drop_branch` liegen in der Crate `contextra-branch` (Feature `branch`, Standard aus), die vom Kern abhängt, nie umgekehrt.

## Abnahme

Fall C als Test, verschlüsselt und im Klartext: Checkpoint, danach überschreiben und ergänzen, `purge_retired`, Neustart, `fork` am Checkpoint; der Zweig zeigt den alten Stand in `get`, Text- und Vektorsuche; Schreiben im Zweig lässt die Wurzel bytegleich. Löschtest: `erase(Purged)` an Wurzel und spiegelbildlich am Zweig hinterlässt in keinem Mitglied einen Rest, auch nach Neustart und `SIGKILL`; Rot-Probe ohne Fächer. Die Tests zu `L-1` bis `L-9` werden nur ergänzt.

## Aufträge

| Auftrag | Kennung |
| --- | --- |
| Zweigregister (Kern) | `B-749k` |
| Löschen und Rechte familienweit (vor dem Anlegen) | `B-749l` |
| Formatgate im Store | `B-599d` |
| Anlegen und Verwerfen (`contextra-branch`) | `B-1245` |
| Fassade, Fall C | `B-795` |

## Ungeprüft

Ob seitenweises Lesen an alter Sequenz verworfene Historie als `SnapshotExpired` meldet; ob die Stichprobe der Stufe 2 gleichen Inhalt in mehreren Sammlungen als Rest meldet; Kosten je Zweig bei 10.000 und 100.000 Dokumenten.
