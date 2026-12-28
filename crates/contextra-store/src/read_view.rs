//! # Gemeinsame Lese- und Zustandstypen für MemTables und SSTables (Ring 1)
//!
//! Bündelt [`LsmState`], [`ReadView`], [`ReadViewSlot`], die zugehörigen
//! Publikationshelfer sowie [`StagedSsts`] auf Crate-Wurzelebene, damit
//! `compaction`, `erasure` und `lsm` ohne Aufwärtskanten darauf zugreifen können.

use crate::memtable::MemTable;
use crate::sstable::SstableReader;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

/// Aktive und eingefrorene MemTables des Stores unter `state`-Sperre.
pub struct LsmState {
    pub(crate) memtable: Arc<MemTable>,
    pub(crate) immutable_memtables: Vec<Arc<MemTable>>,
}

/// Pfade gestageter SSTs, über deren Cutover noch nicht entschieden ist (WPS-10).
pub(crate) type StagedSsts = parking_lot::Mutex<BTreeSet<PathBuf>>;

/// Schnappschuss-Sicht des Lesepfads (`E-1`): aktive MemTable, unveränderliche MemTables
/// und SSTables (jeweils neueste zuerst). Wird bei Rotation, Flush, Compaction, Cutover und
/// Erasure atomar als neues `Arc<ReadView>` ausgetauscht.
pub(crate) struct ReadView {
    pub(crate) active: Arc<MemTable>,
    /// Neueste zuerst (bereits umgekehrt wie `LsmState::immutable_memtables`).
    pub(crate) immutables: Vec<Arc<MemTable>>,
    /// Neueste zuerst (bereits umgekehrt wie `LsmStorage::sstables`).
    pub(crate) sstables: Vec<Arc<SstableReader>>,
}

/// Atomarer Swap-Slot für die Lesesicht. Kurze `parking_lot`-Blattsperre, niemals über `.await`.
pub(crate) type ReadViewSlot = Arc<parking_lot::RwLock<Arc<ReadView>>>;

/// Erzeugt eine neue [`ReadView`] aus den aufsteigend sortierten internen Listen.
pub(crate) fn build_read_view(
    active: &Arc<MemTable>,
    immutables: &[Arc<MemTable>],
    sstables: &[Arc<SstableReader>],
) -> Arc<ReadView> {
    Arc::new(ReadView {
        active: Arc::clone(active),
        immutables: immutables.iter().rev().cloned().collect(),
        sstables: sstables.iter().rev().cloned().collect(),
    })
}

/// Tauscht die komplette [`ReadView`] atomar aus (Aufrufer hält `state`- und `sstables`-Write-Lock).
pub(crate) fn publish_read_view(
    slot: &parking_lot::RwLock<Arc<ReadView>>,
    active: &Arc<MemTable>,
    immutables: &[Arc<MemTable>],
    sstables: &[Arc<SstableReader>],
) {
    let next = build_read_view(active, immutables, sstables);
    *slot.write() = next;
}

/// Tauscht aktive und unveränderliche MemTables aus und übernimmt `sstables` aus dem bisherigen Stand.
///
/// Einziger Write-Lock auf `slot` verhindert Lost-Updates gegenüber gleichzeitigen SSTable-Tauschen.
pub(crate) fn publish_read_view_mems(
    slot: &parking_lot::RwLock<Arc<ReadView>>,
    active: &Arc<MemTable>,
    immutables: &[Arc<MemTable>],
) {
    let mut guard = slot.write();
    let next = Arc::new(ReadView {
        active: Arc::clone(active),
        immutables: immutables.iter().rev().cloned().collect(),
        sstables: guard.sstables.clone(),
    });
    *guard = next;
}

/// Tauscht die SSTable-Liste aus und übernimmt `active` sowie `immutables` aus dem bisherigen Stand.
///
/// Einziger Write-Lock auf `slot` verhindert Lost-Updates gegenüber gleichzeitigen MemTable-Rotationen.
pub(crate) fn publish_read_view_sstables(
    slot: &parking_lot::RwLock<Arc<ReadView>>,
    sstables: &[Arc<SstableReader>],
) {
    let mut guard = slot.write();
    let next = Arc::new(ReadView {
        active: Arc::clone(&guard.active),
        immutables: guard.immutables.clone(),
        sstables: sstables.iter().rev().cloned().collect(),
    });
    *guard = next;
}
