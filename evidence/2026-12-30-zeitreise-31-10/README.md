# Versuch: Zeitreise gegen den echten Store (2026-12-30)

- **Stand:** `contextra-31-10-26` (kein Git-Abzug von `main`), in einer Wegwerfkopie. Eine nicht kompilierende Zeile (`contextra-store/src/kv/segment.rs:154`) wurde korrigiert zu `self.registry.revoke_subkey(group_id).unwrap_or(false)`.
- **Befehl:** `tools/cc/iso.sh cargo +1.89.0 test --offline -p contextra-engine --test zz_probe -- --nocapture --test-threads=1` (Quelle: `probe.rs.txt`).
- **Ergebnis:** 4 Tests grün; die Ausgaben stehen in `ergebnis.txt`. Die Tests drucken Verhalten und prüfen es nicht.
- **Grenze:** Gilt für den Stand 31.10., nicht für `main`. Auf `main` ist jeder Fall als prüfender Test neu zu belegen.

| Fall | Beobachtung |
| --- | --- |
| A: Lesen und Suchen per Sequenz | liefert die alte Fassung |
| A: `as_of(seq)` | liefert die **neue** Fassung |
| B: Verdichtung ohne Pin | alte Fassung fehlt |
| B: Verdichtung mit Pin | alte Fassung vorhanden |
| C: Restore nach neueren Commits | abgelehnt |
| D: Checkpoint, Neustart, Verdichtung | alte Fassung fehlt, Wiederherstellung meldet 0 Pins |
