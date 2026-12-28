//! # Katalog-Domänenmodul (`W1-C`)
//!
//! Bündelt Schlüsselkodierung ([`key`]), KV-Zeilen ([`kv`]) und Zustandsautomat ([`state`]).
//! [`key`] hängt nicht am Speicherpfad und wird auch unter `cfg(contextra_loom)` übersetzt.

pub(crate) mod key;
#[cfg(not(contextra_loom))]
pub(crate) mod kv;
#[cfg(not(contextra_loom))]
pub(crate) mod state;
