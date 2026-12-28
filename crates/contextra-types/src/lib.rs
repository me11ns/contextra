#![deny(dead_code)]
//! `Contextra` Types — Kanonische Domänenmodelle, Identifikatoren, Budgets, Filter und Fehlertypen.
//!
//! # Architektur-Rolle: Ring 0 (Typen-Kern)
//!
//! Dieses Crate definiert das fundamentale Typfundament für das gesamte Contextra-System.
//! Gemäß der Ring-0-Architektur (reiner Rechenkern):
//! - Keine asynchronen Laufzeiten (kein `tokio`).
//! - Keine direkten I/O- oder Dateisystemabhängigkeiten.
//! - Kein `unsafe` (`#![forbid(unsafe_code)]`).
//! - Vollständig deterministische Datenstrukturen und fehlerresistente Konvertierungen.
//!
//! # Einbindung im Workspace
//!
//! `contextra-types` ist ein fundamentales Ring-0-Workspace-Mitglied.
//!
//! **Abhängigkeiten (ausgehend):**
//! - Reines Rust mit Basis-Bibliotheken: `serde`, `serde_json`, `twox-hash`, `blake3`, `thiserror`.
//! - Keine Abhängigkeiten zu anderen Contextra-Crates.
//!
//! **Wird eingebunden von (eingehend):**
//! - `contextra`, `contextra-checkpoint`, `contextra-crypto`, `contextra-engine`,
//!   `contextra-graph`, `contextra-mcp`, `contextra-ports`,
//!   `contextra-simd`, `contextra-store`, `contextra-testkit`, `contextra-text`, `contextra-vector`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

/// Zentrale Konstanten (`SPEC Anhang A`, `B-100`).
pub mod constants;
pub use constants::*;
/// Budgets; der Pfad `contextra_types::budget` bleibt gültig.
pub use types::budget;
/// Gemeinsamer Binär-Codec (`ByteReader`, `ByteWriter`, `seal_crc`, `open_crc`).
pub mod codec;
/// Verträge V1–V3 für den Speicherkern (`B-103`, `D-207`, `D-209`, `D-211`).
pub mod contracts;
pub use contracts::{
    CommitLane, DekId, ExpectedVersion, FfiStatusCode, FusionMode, IdempotencyKey, KeyVersion,
    RegisterId, SubjectId, WallTrust,
};
/// Deterministische Hash-Container (`DetMap`, `DetSet`, `D-185`).
pub mod det;
pub use det::{DetBuildHasher, DetMap, DetSet};
/// Kanonischer Durability-Modus.
pub mod durability;
/// Fehlertypen und Fehler-Hierarchie für Contextra.
pub mod error;
#[cfg(test)]
mod fehler_tabelle;
/// Reservierte Metadaten-Schlüssel (`_ctx.`-Präfix, `D-195`).
pub mod metadata;
/// Kryptografische Modell-Fingerabdrücke zur Validierung von Embedding- und Inferenz-Konfigurationen.
pub mod model_fingerprint;

/// Verengende Zahlkonvertierung mit `None` als fachlicher Bedeutung.
pub mod narrow;
pub use narrow::try_narrow;
/// Einsatzprofil (`DeploymentProfile`, `ProfileId`, `B-101`, `B-103`, `D-192`).
pub mod profile;
pub use profile::{DeploymentProfile, ProfileId, RetentionClass};
/// Auditierbare Herkunftsnachweise (`ProvenanceRecord`, `SignalContribution`).
pub mod provenance;
pub use provenance::{ProvenanceRecord, SignalContribution};
/// Kanonische Datentypen der Löschkette (Auftrag, Ziel, Garantiemodell, Zustandsautomat, Fehler).
pub mod erasure;
pub mod ids;
pub mod refs;
/// Bitmaskenbasierte Tombstones (Löschmarker) für Multi-Version-Concurrency-Control (MVCC).
pub mod tombstone;
/// Zentrale Domänentypen, Filter, Budgets, Scoring-Funktionen und SAOS-Suchstrukturen.
pub mod types;
/// Anforderungskontext und Restmessmethode der Löschkette.
pub mod witness;

pub use erasure::{
    AwaitLevel, Cursor, EraseStage, EraseTarget, ErasureError, ErasureException, ErasureIoStage,
    ErasurePolicy, ErasureReason, ErasureState, ErasureStatus, Guarantee, LayerErrorKind,
    LayerProgress, LayerState, LayerStatus, ParseErasureReasonError, PendingListDefect,
    ReinsertPolicy, TargetKind,
};
#[allow(deprecated)]
pub use ids::{
    CatalogColId, ChunkSlot, CollectionName, CommitSeq, ErasureId, GenerationId, Seq, Timestamp,
};
pub use refs::{CollectionRef, DocKey, OperatorRef, SubjectRef, TenantRef, MAX_REF_LEN};

pub use codec::{open_crc, seal_crc, ByteReader, ByteWriter, CodecFault};
#[allow(deprecated)]
pub use durability::DurabilityMode;
#[allow(deprecated)]
pub use error::{
    CapabilityUnsupportedDetail, ChecksumMismatchDetail, ContextraError, CrossDeviceLinkDetail,
    DegradedCause, ErrorClass, FsClass, LimitExceededDetail, ModelLoadDetail, ModelMismatchDetail,
    ObserveRejectReason, OrphanedVectorReferenceDetail, PoisonCauseKind, Result,
    SegmentCorruptDetail, TimeoutDetail, WalCorruptionDetail, WalTailAmbiguousDetail,
    WalTruncationDetectedDetail,
};
pub use model_fingerprint::ModelFingerprint;
pub use tombstone::{SeqBitTombstone, TombstoneSemanticsCheck};
pub use types::*;
#[allow(deprecated)]
pub use witness::{RequestContext, ScanMethod};
