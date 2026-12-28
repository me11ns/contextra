//! Kern-Domänen-, Budget-, Filter-, Relevanz- und Suchabfragetypen.
//!
//! # Architektur-Rolle: Ring 0
//!
//! Dieses Modul bündelt alle strukturellen Datentypen des Gesamtsystems:
//! - `domain`: Fundamentale Identifikatoren (`DocId`, `TxId`, `TenantId`) und Wissensgraphen-Elemente.
//! - `budget`: Token- und Ressourcen-Budgetierung für Inferenz und Abfrageverarbeitung.
//! - `filter`: Strukturierte Metadaten-Filterausdrücke mit logischen Operatoren.
//! - `importance`: Relevanzbewertung und zeitlicher Verfall (Decay) von Erinnerungen.
//! - `observation`: Herkunft, Zeit und Vertrauen von Beobachtungen.
//! - `saos`: Einheitliche 4-Signal-Suchabfragestrukturen (Semantik, lexikalischer Text, Graph, Recency).

/// Memory and token resource budget management types.
pub mod budget;
/// Fundamental domain models (`DocId`, `TxId`, `Entity`, `DistanceMetric`, etc.).
pub mod domain;
/// Structured metadata expression filter types.
pub mod filter;
/// Memory importance and recency decay scoring types.
pub mod importance;
/// Herkunft, Zeit und Vertrauen von Beobachtungen (`D-188`).
pub mod observation;
/// Unified 4-signal search query and context types.
pub mod saos;

pub use budget::*;
pub use domain::*;
pub use filter::*;
pub use importance::*;
pub use observation::*;
pub use saos::*;
