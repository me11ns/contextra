//! # contextra-store (Ring 1)
//!
//! Die Crate `contextra-store` implementiert das persistente LSM-Tree-Speichertriebwerk
//! (Log-Structured Merge-tree) für die Contextra-Plattform. Sie stellt die primäre
//! Datenspeicherebene bereit und bietet atomare Schreibvorgänge, Konsistenz
//! über Snapshots sowie Ausfallsicherheit durch Write-Ahead-Logging (WAL).
//!
//! ## Architektur & Datenpfad (`SPEC §6.9`, `store_format` 8)
//! - **Commit-Pipeline:** `submit_commit(CommitRequest)` → Zulassung im WAL-Writer-Aktor
//!   (atomare Vergabe von `CommitSeq` und `ChunkSlot`, FCW über `CatalogState`) →
//!   `MFW5`-Batch-Frame mit `fsync` → Applier-Task (`CommitApplier::apply_batch`) →
//!   Publikation von `visible_seq`.
//! - **WAL (Write-Ahead-Log, `MFW5`):** Persistiert alle Mutationen sequentiell auf Festplatte
//!   (Klartext mit CRC-32 IEEE oder AEAD-verkettet über `contextra-crypto`, ohne `WalHmac`),
//!   bevor Commits quittiert werden.
//! - **MemTable:** Haltebereich im Arbeitsspeicher (geschardete `BTreeMap`), der schnelle
//!   Suchen und Einfügungen bei geordneten Sequenznummern ermöglicht.
//! - **Flush & SSTable:** Bei Erreichen von Größenschwellen oder über `FlushBarrier` wird die
//!   aktive MemTable eingefroren und als unveränderliche SSTable (Format V5) samt
//!   abgeleiteten Sichten auf Platte geschrieben.
//! - **Compaction & Löschkern:** Führt SSTables zusammen, bereinigt Tombstones und setzt
//!   `erase` mit G1-ReadGate, Quarantäne, Reserve und Lösch-Scanner durch.
//!
//! ## Sicherheitsinvariante
//! Die gesamte Crate erzwingt `#![forbid(unsafe_code)]` in Produktion. Es existieren keinerlei
//! `unsafe`-Blöcke im Produktionscode.
//!
//! ## Ring-Hierarchie & Abhängigkeiten
//! - **Ring 1 / Klasse B:** Fundament mit Formatvertrag (`store_format` 8, `D-111`).
//! - **Eingehende Abhängigkeiten:** Wird genutzt von `contextra-engine` und `contextra-bench`.
//! - **Ausgehende Abhängigkeiten:** Nutzt `contextra-types`, `contextra-ports`, `contextra-crypto`,
//!   `contextra-sys`. Die Sync-Fassade [`sync`] (`D-128`) und die Transaktionsschicht [`txn`] (`D-77`)
//!   sind Teil dieses Crates.

#![forbid(unsafe_code)]
#![deny(dead_code)]
// Loom-Profil: manifest/lsm/compaction sind ausgeblendet, ihre Nutzer damit toter Code.
// Nur unter cfg(contextra_loom); die Produktionsbuilds bleiben bei deny(dead_code).
#![cfg_attr(contextra_loom, allow(dead_code))]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )
)]

pub mod budget;
pub(crate) mod catalog;
pub(crate) mod catalog_key;
pub mod commit_ticket;
// TODO(DR1-18, F-13, B-903): Kernmodule über `sync` führen, damit sie unter Loom prüfbar sind;
// `csg2` in `DR1-18` entfernen.
#[cfg(not(contextra_loom))]
pub mod compaction;
#[cfg(not(contextra_loom))]
pub(crate) mod config;
/// Segmentcontainer `CSG2` (`WPS-02`): Schreiber und reiner Dekoder.
pub mod csg2;
#[cfg(not(contextra_loom))]
pub(crate) mod erase_filter;
#[cfg(not(contextra_loom))]
pub mod erasure;
#[cfg(not(contextra_loom))]
pub(crate) mod file_lease;
#[cfg(all(not(contextra_loom), any(test, feature = "test-hooks")))]
pub(crate) mod file_ledger;
#[cfg(not(contextra_loom))]
pub(crate) mod flush_barrier;
#[cfg(not(contextra_loom))]
pub(crate) mod gate;
#[cfg(not(contextra_loom))]
pub(crate) mod health;
#[cfg(not(contextra_loom))]
pub(crate) mod io_budget;
#[cfg(not(contextra_loom))]
pub(crate) mod key_registry;
pub mod key_source;
#[cfg(not(contextra_loom))]
pub(crate) mod lifetime;

mod limits;
#[cfg(not(contextra_loom))]
pub(crate) mod locking;
#[cfg(contextra_loom)]
pub mod locking;
#[cfg(not(contextra_loom))]
pub mod lsm;
#[cfg(not(contextra_loom))]
pub mod manifest;
#[cfg(not(contextra_loom))]
pub mod memtable;
#[cfg(not(contextra_loom))]
pub(crate) mod pending_delete;
pub mod pending_signal;
#[cfg(not(contextra_loom))]
pub(crate) mod read_view;
pub mod record;
pub(crate) mod sealed_blob;
pub mod segments;
#[cfg(not(contextra_loom))]
pub mod seq_waiter;
#[cfg(not(contextra_loom))]
pub mod sstable;
pub mod sync;
#[cfg(not(contextra_loom))]
pub mod system_pressure;
#[cfg(not(contextra_loom))]
pub mod tenant_codec;
#[cfg(not(contextra_loom))]
pub(crate) mod time_index;
pub mod txn;
pub(crate) mod util;
pub(crate) mod vis_table;

/// Unter Loom gibt es vom LSM nur das Sperrenregister (`wal` braucht es).
#[cfg(contextra_loom)]
pub mod lsm {
    pub use crate::locking::{lock_order, ranked_mutex};
}

/// Loom-Modell des Hold-Koordinators: bindet nur `erasure/hold_coord.rs` ein.
#[cfg(contextra_loom)]
#[path = "erasure/hold_coord.rs"]
pub mod hold_coord;

/// Loom-Modell des Erasure-Gates: bindet nur `gate.rs` ein (ohne Kernel, der tokio braucht).
#[cfg(contextra_loom)]
#[path = "gate.rs"]
mod gate_model;
#[cfg(contextra_loom)]
pub(crate) use gate_model as gate;

/// Oberfläche für die Loom-Tests in `tests/loom_*.rs` (nur `cfg(contextra_loom)`, INV-V1).
#[cfg(contextra_loom)]
pub mod loom_api;
pub mod wal;

#[cfg(not(contextra_loom))]
pub use compaction::{CompactionConfig, CompactionEngine, MergeOperator, TtlMetadata};
#[cfg(not(contextra_loom))]
pub use key_source::{KeyMaterialSource, OsKeyMaterialSource, StaticKeyMaterialSource};
#[cfg(not(contextra_loom))]
pub use lsm::{
    repair_wal, BatchReader, BorrowingScan, HistoryUsage, LostVectorSegment, LsmConfig, LsmStorage,
    OpenReport, RecoveryPolicy, WalTailLossReport, WalTailPolicy, SCAN_STOP_CHECK_STRIDE,
};
#[cfg(not(contextra_loom))]
pub use manifest::{
    FusedFlushArtifacts, HistoryPolicy, SegmentRef, MAX_HISTORY_COLLECTIONS, MAX_HISTORY_VERSIONS,
    MAX_HISTORY_WINDOW,
};
#[cfg(not(contextra_loom))]
pub use system_pressure::{PressureLevel, SystemPressure, SystemPressureMonitor};
#[cfg(not(contextra_loom))]
pub use tenant_codec::{TenantKeyCodec, TenantScopedStorage};

pub mod io_seam;
#[cfg(not(contextra_loom))]
pub use erasure::{
    BootReport, HoldState, LegalHoldRecord, LegalHoldReleaseOutcome, StoreErasureConfig,
    StoreErasureKernel,
};
pub use io_seam::{is_replaced_sync_open, RealFs, RealFsFile, ReplacedSyncOpen, StoreEnv, StoreIo};
