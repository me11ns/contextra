//! Lese- und Beobachtungs-API von [`LsmStorage`].

use super::*;

// ─── 3. Lesepfad & Snapshots ───
impl LsmStorage {
    /// Watch-Empfänger auf publizierte [`CommitSeq`]s (`SPEC §6.9` Schritt 4).
    pub fn watch_visible_seq(&self) -> watch::Receiver<CommitSeq> {
        self.pipeline.watch_visible()
    }

    /// Übersetzt einen Unix-Millisekunden-Zeitstempel deterministisch in `CommitSeq` (`D-87`).
    pub fn resolve_time_at(&self, unix_ms: u64) -> Option<CommitSeq> {
        self.pipeline.resolve_time_at(unix_ms)
    }

    /// Sequenz eines Lesers aus der Zeit vor dem Gate des Löschauftrags `id`, der das Siegel
    /// noch aufhält. `None`, wenn keiner läuft oder der Auftrag unbekannt ist.
    pub async fn erasure_pending_reader(&self, id: contextra_types::ErasureId) -> Option<u64> {
        self.erasure.pending_reader(id).await
    }

    /// Atomarer Snapshot-Pin unter `active.lock()` (`I-4`, Loom **L1**).
    pub fn pin_current(&self) -> SnapshotGuard {
        self.pipeline.pin_current()
    }

    /// Performs a read for `tx_id` at current visible snapshot.
    pub async fn get_tracked(
        &self,
        tx_id: contextra_types::TxId,
        key: &[u8],
    ) -> Result<Option<Bytes>> {
        read::get_tracked(self, tx_id, key).await
    }

    /// Performs a read at explicit `snapshot_seq`.
    pub async fn get_at_seq_tracked(
        &self,
        tx_id: contextra_types::TxId,
        key: &[u8],
        snapshot_seq: u64,
    ) -> Result<Option<Bytes>> {
        read::get_at_seq_tracked(self, tx_id, key, snapshot_seq).await
    }

    /// Performs a prefix scan at current visible snapshot.
    pub async fn scan_prefix_tracked(
        &self,
        tx_id: contextra_types::TxId,
        prefix: &[u8],
    ) -> Result<Vec<KvPair>> {
        read::scan_prefix_tracked(self, tx_id, prefix).await
    }

    /// Scannt alle Paare eines Präfixes blockweise (max. 2.048 Paare je Aufruf) über einen
    /// einzigen Lesestand, ohne alle Paare im Speicher zu sammeln (`B-43b`).
    pub async fn scan_prefix_blocks<F>(&self, prefix: &[u8], on_block: F) -> Result<()>
    where
        F: FnMut(&[KvPair]) -> Result<()>,
    {
        read::scan_prefix_blocks(self, prefix, on_block).await
    }

    /// Zero-copy range scan returning `(Bytes, Bytes)` slices.
    pub async fn scan_bytes(
        &self,
        start: std::ops::Bound<&[u8]>,
        end: std::ops::Bound<&[u8]>,
        limit: Option<usize>,
    ) -> Result<Vec<(bytes::Bytes, bytes::Bytes)>> {
        super::super::ops::read::scan_bytes(self, start, end, limit).await
    }

    /// Returns the highest CommitSeq applied to MemTable and published.
    pub fn last_applied_seq(&self) -> u64 {
        self.pipeline.visible_seq_u64()
    }
}
