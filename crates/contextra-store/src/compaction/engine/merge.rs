//! Versionsentscheidung, Merge-Cursor und Ausgabeschreiber der Verdichtung.

use super::*;

pub(super) fn tombstone_ages(ssts: &[Arc<SstableReader>]) -> Vec<TombstoneAge> {
    ssts.iter()
        .map(|sst| TombstoneAge {
            max_seq: sst.metadata().max_seq & !TOMBSTONE_BIT,
            oldest_ms: sst.oldest_tombstone_ms(),
        })
        .collect()
}

pub(super) type ActiveGenMap = std::collections::BTreeMap<
    (contextra_types::TenantId, contextra_types::CatalogColId),
    (contextra_types::GenerationId, contextra_types::CommitSeq),
>;

/// Prüft, ob `key` ein Datensatz- oder Vektorschlüssel einer durch `CompactCutover`
/// abgelösten Generation ist (`B-599`). Liefert `Some(cutover_seq)`, wenn `g < active_gen`.
pub(super) fn stale_generation_cutover(
    active_gens: &ActiveGenMap,
    key: &[u8],
) -> Option<contextra_types::CommitSeq> {
    if active_gens.is_empty() {
        return None;
    }
    let (tenant, col, gen, _) =
        crate::record::decode_record_key(key).or_else(|| crate::record::decode_vector_key(key))?;
    let &(active_gen, cutover_seq) = active_gens.get(&(tenant, col))?;
    (gen < active_gen).then_some(cutover_seq)
}

/// Ein Eintrag aus einem der Merge-Eingabeströme im k-Wege-Min-Heap.
pub(super) struct HeapItem {
    pub(super) key: bytes::Bytes,
    pub(super) value: bytes::Bytes,
    pub(super) seq: u64,
    pub(super) tx: u64,
    pub(super) source_idx: usize,
}

impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && (self.seq & !TOMBSTONE_BIT) == (other.seq & !TOMBSTONE_BIT)
            && self.source_idx == other.source_idx
    }
}

impl Eq for HeapItem {}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Schluessel umgekehrt vergleichen, damit der kleinste Schluessel oben liegt.
        match other.key.cmp(&self.key) {
            std::cmp::Ordering::Equal => {
                // Bei gleichem Schluessel groesste logische Sequenz zuerst.
                let self_raw = self.seq & !TOMBSTONE_BIT;
                let other_raw = other.seq & !TOMBSTONE_BIT;
                self_raw
                    .cmp(&other_raw)
                    .then_with(|| self.source_idx.cmp(&other.source_idx))
            }
            ord => ord,
        }
    }
}

/// Teil 1 der Compaction-Pipeline: k-Wege-Iteration über sortierte SSTable-Eingabeströme.
pub(super) struct MergeCursor {
    pub(super) streams: Vec<crate::sstable::SstableStream>,
    pub(super) heap: std::collections::BinaryHeap<HeapItem>,
}

impl MergeCursor {
    pub(super) async fn open(inputs: &[Arc<SstableReader>]) -> Result<Self> {
        let mut streams = Vec::with_capacity(inputs.len());
        for sst in inputs {
            streams.push(sst.stream().await?);
        }

        let mut heap = std::collections::BinaryHeap::new();
        for (source_idx, stream) in streams.iter_mut().enumerate() {
            if let Some((key, value, seq, tx)) = stream.next_entry().await? {
                heap.push(HeapItem {
                    key,
                    value,
                    seq,
                    tx,
                    source_idx,
                });
            }
        }
        Ok(Self { streams, heap })
    }

    pub(super) fn pop(&mut self) -> Option<HeapItem> {
        self.heap.pop()
    }

    pub(super) fn peek(&self) -> Option<&HeapItem> {
        self.heap.peek()
    }

    pub(super) fn has_tombstone_for_key(&self, key: &[u8]) -> bool {
        self.heap
            .iter()
            .any(|h| h.key == key && (h.seq & TOMBSTONE_BIT) != 0)
    }

    pub(super) async fn advance(&mut self, source_idx: usize) -> Result<()> {
        if let Some((key, value, seq, tx)) = stream_at(&mut self.streams, source_idx)?
            .next_entry()
            .await?
        {
            self.heap.push(HeapItem {
                key,
                value,
                seq,
                tx,
                source_idx,
            });
        }
        Ok(())
    }
}

/// Metadaten einer einzelnen Version für die reine Entscheidungsfunktion.
#[derive(Clone, Copy)]
pub(super) struct VersionEntry<'a> {
    pub(super) key: &'a [u8],
    pub(super) raw_seq: u64,
    pub(super) is_tombstone: bool,
}

impl<'a> VersionEntry<'a> {
    pub(super) fn from_item(item: &'a HeapItem) -> Self {
        Self {
            key: item.key.as_ref(),
            raw_seq: item.seq & !TOMBSTONE_BIT,
            is_tombstone: (item.seq & TOMBSTONE_BIT) != 0,
        }
    }
}

/// Unveränderliche Rahmenbedingungen der reinen Versionsentscheidung.
#[derive(Clone, Copy)]
pub(super) struct VersionContext<'a> {
    pub(super) min_snapshot_seq: u64,
    pub(super) is_full_compaction: bool,
    /// `true`, wenn ein `MergeOperator` aktiv und keine Verschlüsselung eingeschaltet ist.
    pub(super) merge_enabled: bool,
    pub(super) active_gens: &'a ActiveGenMap,
    pub(super) erase_filter: Option<&'a crate::erase_filter::EraseFilter>,
}

/// Teil 2 der Compaction-Pipeline: Ergebnis der reinen Entscheidungsfunktion je Version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VersionDecision {
    /// Version in die Ausgabedatei übernehmen.
    Keep {
        /// Markiert die Ausgabe als `stale` (Grabstein oder noch nicht bereinigte Altgeneration).
        marks_stale: bool,
    },
    /// Zwei aufeinanderfolgende Put-Versionen unterhalb `min_snapshot_seq` per `MergeOperator` zusammenführen.
    Merge,
    /// Version verwerfen und optional `history_floor` anheben (`ST-00b`).
    Drop { raise_history_floor: Option<u64> },
}

/// Reine Filterentscheidung nach Retention: Grabstein-GC, Altgenerations-GC und Löschgate.
pub(super) fn decide_emit_filters(
    entry: VersionEntry<'_>,
    ctx: &VersionContext<'_>,
) -> VersionDecision {
    // Grabsteine werden nur in einer Vollverdichtung unterhalb des ältesten aktiven Snapshots entfernt,
    // weil darunter keine älteren SSTables mehr liegen können.
    let should_gc_tombstone =
        entry.is_tombstone && ctx.is_full_compaction && entry.raw_seq <= ctx.min_snapshot_seq;
    let stale_gen = stale_generation_cutover(ctx.active_gens, entry.key);
    let should_gc_old_gen = stale_gen.is_some_and(|cutover_seq| {
        ctx.is_full_compaction && cutover_seq.as_u64() <= ctx.min_snapshot_seq
    });
    if should_gc_old_gen {
        return VersionDecision::Drop {
            raise_history_floor: stale_gen.map(contextra_types::CommitSeq::as_u64),
        };
    }
    let skip_erased = ctx.erase_filter.is_some_and(|f| {
        f.decide(entry.key, entry.raw_seq, entry.is_tombstone)
            == crate::erase_filter::Decision::Drop
    });
    if should_gc_tombstone || skip_erased {
        return VersionDecision::Drop {
            raise_history_floor: None,
        };
    }
    VersionDecision::Keep {
        marks_stale: entry.is_tombstone || stale_gen.is_some(),
    }
}

/// Reine Entscheidungsfunktion je Version aus Retention, Snapshot-Pins, Löschgate und Merge-Eignung.
pub(super) fn decide_version(
    entry: VersionEntry<'_>,
    next_entry: Option<VersionEntry<'_>>,
    has_tombstone_in_heap: bool,
    floor_emitted: bool,
    floor_version_seq: u64,
    ctx: &VersionContext<'_>,
) -> VersionDecision {
    // Zwei Put-Versionen unterhalb min_snapshot_seq dürfen nur zusammengeführt werden,
    // wenn kein Grabstein für denselben Schlüssel in den Eingaben liegt.
    if ctx.merge_enabled && !entry.is_tombstone && entry.raw_seq < ctx.min_snapshot_seq {
        if let Some(next) = next_entry {
            if next.key == entry.key
                && !next.is_tombstone
                && next.raw_seq < ctx.min_snapshot_seq
                && !has_tombstone_in_heap
            {
                return VersionDecision::Merge;
            }
        }
    }

    // LSM-Retention: Alle Versionen über min_snapshot_seq bleiben erhalten plus die jüngste
    // Floor-Version darunter; noch ältere Versionen werden verworfen.
    let keep_by_retention = entry.raw_seq > ctx.min_snapshot_seq || !floor_emitted;
    if !keep_by_retention {
        return VersionDecision::Drop {
            raise_history_floor: Some(floor_version_seq),
        };
    }
    decide_emit_filters(entry, ctx)
}

/// Laufender Schlüssel- und Floor-Zustand innerhalb der k-Wege-Merge-Schleife.
#[derive(Default)]
pub(super) struct MergeLoopState {
    /// Verwerfregel des laufenden Schlüssels.
    pub(super) rule: Option<KeyRetention>,
    /// Regel für die laufende Fassung.
    pub(super) step: Step,
    pub(super) last_key: Option<bytes::Bytes>,
    pub(super) floor_emitted: bool,
    pub(super) floor_version_seq: u64,
}

/// Ergebnis eines `MergeOperator`-Versuchs für zwei benachbarte Put-Versionen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MergeAttempt {
    Merged,
    FailedKeep,
    NotApplicable,
}

/// Teil 3 der Compaction-Pipeline: Ausgabe-Schreiber mit I/O-Drosselung und `ST-00b`-Buchführung.
/// Herkunft eines geschriebenen Eintrags.
pub(super) enum Written {
    /// Ergebnis des Merge-Operators.
    Merged,
    /// Unveränderte Fassung; `held`, wenn nur die Historie sie hält.
    Version { held: bool },
}

pub(super) struct MergeWriter {
    pub(super) builder: SstableBuilder,
    pub(super) io_bucket: crate::io_budget::TokenBucket,
    pub(super) drops: Drops,
    pub(super) stale: bool,
    /// Die Ausgabe trägt Fassungen, die nur die Historie hält.
    pub(super) held: bool,
    pub(super) written_key: Option<bytes::Bytes>,
}

impl MergeWriter {
    pub(super) async fn create(
        output_path: &std::path::Path,
        key_manager: Option<Arc<KeyManager>>,
        vfs: Arc<dyn Vfs>,
        max_seq_override: u64,
        io_bucket: crate::io_budget::TokenBucket,
    ) -> Result<Self> {
        let builder = SstableBuilder::create_with_vfs(output_path, key_manager, vfs)
            .await?
            // Seq-Obergrenze der Eingaben erhalten, auch wenn deren Einträge wegfallen.
            .with_max_seq_override(max_seq_override);
        Ok(Self {
            builder,
            io_bucket,
            drops: Drops::default(),
            stale: false,
            held: false,
            written_key: None,
        })
    }

    pub(super) async fn write_entry(
        &mut self,
        key: &bytes::Bytes,
        value: &bytes::Bytes,
        seq: u64,
        tx: u64,
        marks_stale: bool,
        written: Written,
    ) -> Result<()> {
        let (track_written_key, held) = match written {
            Written::Merged => (false, false),
            Written::Version { held } => (true, held),
        };
        let entry_bytes = (key.len() + value.len() + 16) as u64;
        self.builder.add(key, value, seq, tx).await?;
        let dup_key = track_written_key && self.written_key.as_ref() == Some(key);
        self.stale |= marks_stale || (dup_key && !held);
        self.held |= held;
        if track_written_key {
            self.written_key = Some(key.clone());
        }
        self.io_bucket.charge(entry_bytes).await;
        Ok(())
    }

    pub(super) fn raise_history_floor(&mut self, key: &[u8], seq: u64) {
        self.drops.add(history::collection_of(key), seq);
    }

    pub(super) fn finish(self) -> Result<MergeOutput> {
        let (_metadata, witness) = self.builder.finish_durable()?;
        Ok(MergeOutput {
            drops: self.drops,
            stale: self.stale,
            held: self.held,
            witness,
        })
    }
}

/// Zahl und Bytes der überschriebenen Fassungen von `col` in `ssts`, über alle Tabellen hinweg.
pub(crate) async fn superseded_on_disk(
    ssts: &[Arc<SstableReader>],
    col: history::ColRef,
) -> Result<(u64, u64)> {
    let mut cursor = MergeCursor::open(ssts).await?;
    let mut last_key: Option<bytes::Bytes> = None;
    let (mut versions, mut bytes) = (0u64, 0u64);
    while let Some(item) = cursor.pop() {
        if history::collection_of(&item.key) == Some(col) {
            if last_key.as_ref() == Some(&item.key) {
                versions = versions.saturating_add(1);
                let size = item.key.len().saturating_add(item.value.len());
                bytes = bytes.saturating_add(u64::try_from(size).unwrap_or(u64::MAX));
            } else {
                last_key = Some(item.key.clone());
            }
        }
        cursor.advance(item.source_idx).await?;
    }
    Ok((versions, bytes))
}
