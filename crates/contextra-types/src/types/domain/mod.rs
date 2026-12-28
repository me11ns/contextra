//! Domänentypen für Contextra.
//!
//! # Architektur-Rolle: Ring 0 (Kanonische Domänenmodelle)
//!
//! Enthält die zentralen Domänen-Modelle wie `DocId`, `TxId`, `TenantId`, `Embedding`.
//! Diese Typen sind die "Lingua Franca" zwischen allen Crates im Workspace.
//!
//! # Invarianten
//! - `DocId` und `TxId` sind Newtypes um primitive Typen mit deterministischer Hash-Generierung.
//! - TxId Base Ranges trennen System- (`>= INTERNAL_BASE`) strikt von Collection-Transaktions-IDs.
//! - Keine Erzeugung von Zeit oder Zufall ohne explizite Parameter oder Injektion.

/// Dokumente, Chunks, Embeddings und Vektor-Distanzmetriken.
mod document;
/// Wissensgraphen-Elemente (Entity, Edge), MemoryType, PPR-Konfiguration und Grenzwerte.
mod misc;

pub use crate::ids::{CollectionId, DocId, EntityId, TenantId, TxId};
pub use document::*;
pub use misc::*;

#[cfg(test)]
mod tests;
