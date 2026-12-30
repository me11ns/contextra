//! Begrenzte Ausführung vorab kompilierter WASM-Module (`D-248`, Feature `sandbox` der Fassade).
//!
//! Der Gast bekommt Eingabe-Bytes und liefert Ausgabe-Bytes. Er erreicht weder Dateien noch Netz,
//! Uhr oder Zufall: außer den drei Funktionen unten wird jeder Import abgelehnt. Nichts wird
//! persistiert.
//!
//! # Schnittstelle des Gasts
//! Export `memory` und `_start: () -> ()`. Importe aus dem Modul `contextra`:
//! - `input_len() -> i32`
//! - `input_read(ptr: i32)`: kopiert die ganze Eingabe an `ptr`
//! - `output_write(ptr: i32, len: i32)`: hängt an die Ausgabe an
//!
//! Jedes kopierte Byte kostet zusätzlich eine Einheit Fuel. Fehler meldet der Gast mit
//! `unreachable`; dann wird keine Teilausgabe zurückgegeben.
//!
//! # Grenzen
//! [`SandboxConfig`]. Das Kompilieren selbst ist nur über [`SandboxConfig::max_module_bytes`]
//! begrenzt: Nach Ablauf der Zeit kehrt der Aufruf zurück, der Platz bleibt bis zum Ende belegt.

#![forbid(unsafe_code)]

mod config;
mod error;
mod run;

pub use config::{SandboxConfig, MAX_TABLE_ELEMENTS};
pub use error::SandboxError;
pub use run::{Execution, Sandbox};
