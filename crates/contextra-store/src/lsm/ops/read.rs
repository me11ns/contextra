//! # Lesepfad-Implementierung (Ring 1)
//!
//! Sucht Schluessel hierarchisch: Aktive MemTable -> Immutable MemTables -> L0..LN SSTables.

use super::super::engine::LsmStorage;
use super::super::scan::{ScanMode, ScanPage, ScanRequest};
use super::super::validate_key;
use crate::memtable::MemTable;
use crate::sstable::SstableReader;
use bytes::Bytes;
use contextra_ports::gate::ReadGate;
use contextra_ports::{KvPair, StorageEngine};
use contextra_types::{Result, TOMBSTONE_BIT};
use std::sync::Arc;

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

pub(crate) async fn get_tracked(
    storage: &LsmStorage,
    _tx_id: contextra_types::TxId,
    key: &[u8],
) -> Result<Option<Bytes>> {
    validate_key(key)?;
    let snapshot_seq = storage.pipeline.visible_seq_u64();
    get_at_seq(storage, key, snapshot_seq).await
}

pub(crate) async fn get_at_seq_tracked(
    storage: &LsmStorage,
    _tx_id: contextra_types::TxId,
    key: &[u8],
    snapshot_seq: u64,
) -> Result<Option<Bytes>> {
    validate_key(key)?;
    storage.get_at_seq(key, snapshot_seq).await
}

pub(crate) async fn scan_prefix_tracked(
    storage: &LsmStorage,
    _tx_id: contextra_types::TxId,
    prefix: &[u8],
) -> Result<Vec<KvPair>> {
    let snapshot_seq = storage.pipeline.visible_seq_u64();
    storage.scan_prefix_at(prefix, snapshot_seq).await
}

/// ST-00b (`D-103`): Hat eine Tabelle beim Erzeugen Versionen unterhalb von `eff_seq`
/// verworfen, darf ein Leser bei `eff_seq` sie nicht befragen. Er bekäme still eine
/// falsche Antwort; stattdessen `SnapshotExpired`.
pub(in crate::lsm) fn ensure_history(
    sst: &crate::sstable::SstableReader,
    eff_seq: u64,
) -> Result<()> {
    if eff_seq < sst.history_floor() {
        return Err(contextra_types::ContextraError::SnapshotExpired { seq: eff_seq });
    }
    Ok(())
}

pub(super) async fn get(storage: &LsmStorage, key: &[u8]) -> Result<Option<Bytes>> {
    validate_key(key)?;
    let snapshot_seq = storage.pipeline.visible_seq_u64();
    storage.get_at_seq(key, snapshot_seq).await
}

/// Prüft Tombstone-Bit und aktives Löschgate live für eine gefundene Version (`INV-DELETE-2`).
///
/// Liefert `Some(val)` nur, wenn die Version weder gelöscht noch durch das Gate gesperrt ist.
#[inline]
fn visible_value(
    gate: &crate::erasure::gate::StoreGate,
    key: &[u8],
    val: Bytes,
    seq: u64,
) -> Option<Bytes> {
    if (seq & TOMBSTONE_BIT) != 0 {
        return None;
    }
    if gate.is_active()
        && gate
            .check_version(key, contextra_types::Seq(seq & !TOMBSTONE_BIT))
            .is_blocked()
    {
        return None;
    }
    Some(val)
}

pub(super) async fn get_at_seq(
    storage: &LsmStorage,
    key: &[u8],
    seq_no: u64,
) -> Result<Option<Bytes>> {
    validate_key(key)?;
    let visible = storage.pipeline.visible_seq_u64();
    let eff_seq = (seq_no & !TOMBSTONE_BIT).min(visible);
    let snapshot_tx = visible;
    let view = Arc::clone(&storage.read_view.read());
    let gate = storage.erasure.gate_ref();

    if let Some((val, seq, _tx)) = view.active.get_at_seq(key, eff_seq, snapshot_tx) {
        return Ok(visible_value(gate, key, val, seq));
    }

    for mt in &view.immutables {
        if let Some((val, seq, _tx)) = mt.get_at_seq(key, eff_seq, snapshot_tx) {
            return Ok(visible_value(gate, key, val, seq));
        }
    }

    for sst in &view.sstables {
        // Vor dem `min_seq`-Sprung: eine Tabelle, die nur neuere Versionen behielt, verdeckt sonst den Verlust.
        ensure_history(sst, eff_seq)?;
        if (sst.metadata().min_tx_id < contextra_types::TxId::INTERNAL_BASE
            && snapshot_tx < sst.metadata().min_tx_id)
            || eff_seq < sst.metadata().min_seq
        {
            continue;
        }
        if let Some((val, seq, _tx)) = sst.get_at(key, eff_seq, snapshot_tx).await? {
            // `search_block` liefert ein `block.slice(..)`. Die Kopie löst den Wert vom
            // gesamten SSTable-Block, damit dieser (samt Geschwistereinträgen) freigegeben wird.
            return Ok(visible_value(gate, key, val, seq).map(|v| Bytes::copy_from_slice(&v)));
        }
    }

    Ok(None)
}

pub(super) async fn multi_get_at(
    storage: &LsmStorage,
    keys: &[&[u8]],
    seq_no: u64,
) -> Result<Vec<Option<Bytes>>> {
    storage.open_batch_reader(seq_no).await.get_many(keys)
}

pub(super) async fn scan_prefix(storage: &LsmStorage, prefix: &[u8]) -> Result<Vec<KvPair>> {
    let visible = storage.pipeline.visible_seq_u64();
    storage.scan_prefix_at(prefix, visible).await
}

pub(super) async fn scan(
    storage: &LsmStorage,
    start: std::ops::Bound<&[u8]>,
    end: std::ops::Bound<&[u8]>,
    limit: Option<usize>,
) -> Result<Vec<KvPair>> {
    scan_bytes(storage, start, end, limit).await
}

pub(super) async fn scan_prefix_bounded(
    storage: &LsmStorage,
    prefix: &[u8],
    limit: usize,
    cursor: Option<&[u8]>,
) -> Result<(Vec<KvPair>, Option<Bytes>)> {
    let max_seq = storage.pipeline.visible_seq_u64();
    let page = storage
        .merge_visible(ScanRequest {
            mode: ScanMode::Prefix(prefix),
            cursor,
            max_seq,
            limit: Some(limit),
            probe_more: true,
            context: "scan_prefix_bounded()",
        })
        .await?;
    Ok(with_next_cursor(page))
}

fn with_next_cursor(page: ScanPage) -> (Vec<KvPair>, Option<Bytes>) {
    let next = page
        .has_more
        .then(|| page.entries.last().map(|(k, _)| k.clone()))
        .flatten();
    (page.entries, next)
}

const SCAN_BLOCK_SIZE: usize = 2_048;

pub(crate) async fn scan_prefix_blocks<F>(
    storage: &LsmStorage,
    prefix: &[u8],
    mut on_block: F,
) -> Result<()>
where
    F: FnMut(&[KvPair]) -> Result<()>,
{
    let max_seq = storage.pipeline.visible_seq_u64();
    let mut cursor: Option<Bytes> = None;
    loop {
        let page = storage
            .merge_visible(ScanRequest {
                mode: ScanMode::Prefix(prefix),
                cursor: cursor.as_deref(),
                max_seq,
                limit: Some(SCAN_BLOCK_SIZE),
                probe_more: true,
                context: "scan_prefix_blocks()",
            })
            .await?;
        let (entries, next) = with_next_cursor(page);
        if !entries.is_empty() {
            on_block(&entries)?;
        }
        let Some(next_cursor) = next else {
            break;
        };
        cursor = Some(next_cursor);
    }
    Ok(())
}

pub(super) async fn scan_prefix_at(
    storage: &LsmStorage,
    prefix: &[u8],
    seq_no: u64,
) -> Result<Vec<KvPair>> {
    let max_seq = seq_no.min(storage.pipeline.visible_seq_u64());
    let page = storage
        .merge_visible(ScanRequest {
            mode: ScanMode::Prefix(prefix),
            cursor: None,
            max_seq,
            limit: None,
            probe_more: false,
            context: "scan_prefix_at()",
        })
        .await?;
    Ok(page.entries)
}

pub(super) async fn scan_bounded(
    storage: &LsmStorage,
    start: std::ops::Bound<&[u8]>,
    end: std::ops::Bound<&[u8]>,
    limit: usize,
    cursor: Option<&[u8]>,
) -> Result<(Vec<KvPair>, Option<Bytes>)> {
    let max_seq = storage.pipeline.visible_seq_u64();
    let page = storage
        .merge_visible(ScanRequest {
            mode: ScanMode::Range(start, end),
            cursor,
            max_seq,
            limit: Some(limit),
            probe_more: true,
            context: "scan_bounded()",
        })
        .await?;
    Ok(with_next_cursor(page))
}

pub(in crate::lsm) async fn scan_bytes(
    storage: &LsmStorage,
    start: std::ops::Bound<&[u8]>,
    end: std::ops::Bound<&[u8]>,
    limit: Option<usize>,
) -> Result<Vec<KvPair>> {
    let max_seq = storage.pipeline.visible_seq_u64();
    let page = storage
        .merge_visible(ScanRequest {
            mode: ScanMode::Range(start, end),
            cursor: None,
            max_seq,
            limit,
            probe_more: false,
            context: "scan()",
        })
        .await?;
    Ok(page.entries)
}
