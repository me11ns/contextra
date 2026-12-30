# Backlog: `contextra-sandbox`

Offene Arbeit dieses Crates (`D-194`). Regeln und Verträge über mehrere Crates: [`BACKLOG.md`](../../BACKLOG.md) in der Wurzel.

- **Prüfen:** `tools/cc/iso.sh cargo test -p contextra-sandbox --locked`, danach `cargo clippy` nur für dieses Crate (`-p contextra-sandbox`).
- **Änderungen wirken auf:** Fassade (Feature `sandbox`).
- **Neue Kennungen:** `B-1300` bis `B-1349`.

## Offen

| ID | Prio | Aufgabe | Wartet auf | Grundlage | Evidenz |
| --- | --- | --- | --- | --- | --- |
| `B-1300` | P2 | Kompilieren ist nicht unterbrechbar und nur über die Modulgröße begrenzt: Zeit und Speicher von Cranelift für ein bösartiges 2-MiB-Modul messen, danach Standardwert oder Compiler-Grenzen festlegen. | — | `D-248` | Ungeprüft |
| `B-1301` | P3 | WASI preview1 (stdin, stdout, `proc_exit`, gesäter Zufall, Uhr) nicht übernommen: rund 700 Zeilen eigene Host-Schicht gegen 3 Funktionen. Erst bei einem Anwendungsfall, der `wasm32-wasip1`-Binaries verlangt. | — | `D-248` Nr. 6 | Statisch geprüft |
| `B-1302` | P3 | Aus den Altständen nicht übernommen: Merge-Operator (`merge.rs`, Vorgabe des Auftrags), Freigabe-Zustandsmaschine (`approval.rs`, ohne Aufrufer), Cloud-Egress und `host_sleep` (widersprechen „kein Netz“), Nullen der Ausgabe beim Verwerfen (Eingabe und Gastspeicher blieben ohnehin ungenullt). | — | `D-248` Nr. 5, 6 | Statisch geprüft |
| `B-1303` | P2 | wasmtime-Advisories kommen häufig; die LTS-Linie 36 endet 2027-08. Nachfolger 48 verlangt Rust 1.95. | — | `D-248` | Verifiziert |
| `B-1304` | P3 | `SPEC §11` (Stufe 3) und die Roadmap in der Wurzel-`BACKLOG.md` nennen noch das Einstiegskriterium, das `D-248` aufgehoben hat, und „auf einem Zweig“; nachziehen. | — | `D-248` | Verifiziert |

## Wissen für Änderungen

- Je Aufruf eine eigene `Engine`: Der Epochenzähler gilt engine-weit, eine geteilte Engine bräche fremde Aufrufe mit ab.
- Weder Tokio-Zeitgeber noch `spawn_blocking`: Beide paniken ohne passende Laufzeit. Je Aufruf zwei eigene Threads (Gast und Frist).
- Store und Epochenfrist entstehen vor dem Gast-Thread, sonst geht eine frühe Unterbrechung verloren.
- `wasm_multi_memory(false)` gehört zur Speichergrenze (`second_memory_is_rejected`).
