//! # Bereichsscans im LSM-Tree (Ring 1)
//!
//! Merged Iteratoren ueber MemTable und SSTables mit Snapshot-Sichtbarkeit.

use super::merge::{KeyRange, MergeScan, OwnedKeyRange, Version, Visibility, MEMTABLE_BATCH};
use super::*;
use crate::manifest::HistoryFloors;
use crate::memtable::is_valid_range_bounds;
use contextra_ports::gate::ReadGate;
use contextra_types::{Result, TOMBSTONE_BIT};
use std::ops::Bound;

pub(super) enum ScanMode<'a> {
    Prefix(&'a [u8]),
    Range(Bound<&'a [u8]>, Bound<&'a [u8]>),
}

/// So viele Schlüssel, dann kooperativ abgeben.
const KEYS_PER_BUDGET: usize = 128;

#[inline]
fn upper_bound_for_prefix(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut ub = prefix.to_vec();
    while let Some(last) = ub.pop() {
        if last < 0xFF {
            ub.push(last + 1);
            return Some(ub);
        }
    }
    None
}

/// `false`, wenn die Tabelle laut Schlüsselbereich nichts zum Scan beitragen kann.
fn overlaps(sst: &SstableReader, start: Bound<&[u8]>, end: Bound<&[u8]>) -> bool {
    let first = sst.first_key();
    let last = sst.last_key();
    if first.is_empty() || last.is_empty() {
        return true;
    }
    let before_sst = match end {
        Bound::Included(e) => e < first.as_ref(),
        Bound::Excluded(e) => e <= first.as_ref(),
        Bound::Unbounded => false,
    };
    let after_sst = match start {
        Bound::Included(s) => s > last.as_ref(),
        Bound::Excluded(s) => s >= last.as_ref(),
        Bound::Unbounded => false,
    };
    !(before_sst || after_sst)
}

/// Ergebnis eines Scans.
pub(super) struct ScanPage {
    pub(super) entries: Vec<(Bytes, Bytes)>,
    /// `true`, wenn nach `limit` Treffern noch ein sichtbarer Schlüssel folgt.
    pub(super) has_more: bool,
}

/// Zieht einen konsistenten `0-tokio`-Handle-Snapshot für Bereichs- und Präfixscans.
/// Handle-Snapshot der aktiven und eingefrorenen MemTables, überlappenden SSTables und Sichtbarkeit.
type ScanInputs = (
    std::sync::Arc<crate::memtable::MemTable>,
    Vec<std::sync::Arc<crate::memtable::MemTable>>,
    Vec<std::sync::Arc<SstableReader>>,
    Visibility,
);

///
/// Muss unter den kurzen Lese-Sperren `state` und `sstables` aufgerufen werden; beide
/// Sperren werden vor jeglichem SSTable-I/O freigegeben (`N-1` / `DEC-35`).
fn snapshot_scan_inputs_sync(
    state: &super::guard::LsmState,
    sstables: &[std::sync::Arc<SstableReader>],
    visible: u64,
    max_seq: u64,
    start: Bound<&[u8]>,
    end: Bound<&[u8]>,
) -> ScanInputs {
    let vis = Visibility {
        snapshot_seq: (max_seq & !TOMBSTONE_BIT).min(visible),
        last_tx: visible,
    };
    (
        std::sync::Arc::clone(&state.memtable),
        state.immutable_memtables.clone(),
        sstables
            .iter()
            .filter(|sst| overlaps(sst, start, end))
            .cloned()
            .collect(),
        vis,
    )
}

/// Synchroner `0-tokio`-Schritt: liest bis zu [`KEYS_PER_BUDGET`] Versionen aus `merge`
/// in `page`. Liefert `Ok(true)` bei Abschluss (EOF oder Limit erreicht) und `Ok(false)`,
/// sobald kooperativ abgegeben werden soll.
fn drain_visible_batch_sync(
    merge: &mut MergeScan,
    gate: &crate::erasure::gate::StoreGate,
    gate_active: bool,
    limit: Option<usize>,
    probe_more: bool,
    context: &'static str,
    page: &mut ScanPage,
) -> Result<bool> {
    let mut visited = 0usize;
    while let Some(version) = merge.next_version()? {
        visited += 1;
        if (version.seq & TOMBSTONE_BIT) == 0
            && !(gate_active
                && gate
                    .check_version(&version.key, contextra_types::Seq(version.seq))
                    .is_blocked())
        {
            if limit.is_some_and(|l| page.entries.len() >= l) {
                page.has_more = true;
                return Ok(true);
            }
            if page.entries.len() >= contextra_ports::MAX_SCAN_MERGE_ACCUMULATOR {
                return Err(ContextraError::limit_exceeded(
                    contextra_ports::MAX_SCAN_MERGE_ACCUMULATOR,
                    format!(
                        "{context}: scan result exceeds the accumulator limit — narrow the range or paginate"
                    ),
                ));
            }
            page.entries.push((version.key, version.value));
            if !probe_more && limit.is_some_and(|l| page.entries.len() >= l) {
                return Ok(true);
            }
        }
        if visited >= KEYS_PER_BUDGET {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Synchroner `0-tokio`-Kern zum Öffnen eines [`BorrowingScan`] aus bereits gezogenen Handles.
fn build_borrowing_scan_sync(
    mems: Vec<std::sync::Arc<crate::memtable::MemTable>>,
    ssts: Vec<std::sync::Arc<SstableReader>>,
    vis: Visibility,
    start: Bound<&[u8]>,
    end: Bound<&[u8]>,
    gate: std::sync::Arc<crate::erasure::gate::StoreGate>,
    history_floors: HistoryFloors,
) -> Result<BorrowingScan> {
    super::ops::read::ensure_history(history_floors.for_range(start, end), vis.snapshot_seq)?;
    let range = OwnedKeyRange::from_borrowed(KeyRange { start, end });
    let merge = if is_valid_range_bounds(start, end) {
        MergeScan::new(
            range.borrow(),
            vis,
            ssts.iter().cloned(),
            mems.iter().cloned(),
            None,
        )?
    } else {
        MergeScan::new(
            KeyRange {
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            },
            vis,
            std::iter::empty(),
            std::iter::empty(),
            None,
        )?
    };
    Ok(BorrowingScan {
        merge,
        range,
        vis,
        ssts,
        mems,
        gate,
        current: None,
        visited: 0,
    })
}

/// Parameter eines sichtbarkeitsgefilterten Scans.
pub(super) struct ScanRequest<'a> {
    pub(super) mode: ScanMode<'a>,
    /// Exklusiver Fortsetzungsschlüssel.
    pub(super) cursor: Option<&'a [u8]>,
    /// Obergrenze der Sichtbarkeit; wird auf `last_applied_seq` gekappt (P3).
    pub(super) max_seq: u64,
    /// `None` oder `Some(0)`: ohne Begrenzung.
    pub(super) limit: Option<usize>,
    /// Prüfen, ob hinter dem Limit noch etwas folgt (Paginierung).
    pub(super) probe_more: bool,
    pub(super) context: &'static str,
}

impl LsmStorage {
    /// Evaluates detailed traversal metrics (evaluated_sstables, bloom_passes, range_passes, block_reads, found) for point lookups.
    pub async fn point_lookup_metrics(&self, key: &[u8]) -> (usize, usize, usize, usize, bool) {
        let guard = self.sstables.read().await;
        let sstables: Vec<_> = guard.iter().rev().cloned().collect();
        // Read-Lock vor dem Datei-I/O in `lookup_metrics` freigeben.
        drop(guard);
        let mut total_eval = 0usize;
        let mut total_bloom_pass = 0usize;
        let mut total_range_pass = 0usize;
        let mut total_block_read = 0usize;
        let mut found = false;

        for sst in &sstables {
            total_eval += 1;
            let (b_pass, r_pass, blk_read, k_found) = sst.lookup_metrics(key).await;
            if b_pass {
                total_bloom_pass += 1;
            }
            if r_pass {
                total_range_pass += 1;
            }
            if blk_read {
                total_block_read += 1;
            }
            if k_found {
                found = true;
                break;
            }
        }

        (
            total_eval,
            total_bloom_pass,
            total_range_pass,
            total_block_read,
            found,
        )
    }

    /// Sichtbare, nicht gelöschte Einträge in Schlüsselreihenfolge (fauler k-Way-Merge).
    ///
    /// Gesammelt werden höchstens [`contextra_ports::MAX_SCAN_MERGE_ACCUMULATOR`]
    /// Treffer, danach `LimitExceeded`.
    pub(super) async fn merge_visible(&self, request: ScanRequest<'_>) -> Result<ScanPage> {
        let limit = request.limit.filter(|l| *l > 0);
        let mut page = ScanPage {
            entries: Vec::new(),
            has_more: false,
        };
        let gate = self.erasure.gate_ref();
        gate.ensure_readable()?;
        let gate_active = gate.is_active();

        let prefix_end;
        let (mut start, end) = match request.mode {
            ScanMode::Prefix(prefix) => {
                if gate_active
                    && gate.check_prefix(prefix)
                        == contextra_ports::gate::RangeGate::EntirelyBlocked
                {
                    return Ok(page);
                }
                prefix_end = upper_bound_for_prefix(prefix);
                let end = prefix_end
                    .as_deref()
                    .map_or(Bound::Unbounded, Bound::Excluded);
                (Bound::Included(prefix), end)
            }
            ScanMode::Range(start, end) => (start, end),
        };
        if let Some(cursor) = request.cursor {
            let narrows = match start {
                Bound::Included(s) => cursor >= s,
                Bound::Excluded(s) => cursor > s,
                Bound::Unbounded => true,
            };
            // Der Cursor engt nur ein: ein Wert vor `start` öffnet den Bereich nicht.
            if narrows {
                start = Bound::Excluded(cursor);
            }
        }
        if !is_valid_range_bounds(start, end) {
            return Ok(page);
        }

        // Snapshot Arc handles under short read locks and release BOTH locks BEFORE any SST I/O (N-1 / DEC-35).
        let (active_memtable, immutable_memtables, sstables, vis) = {
            let state = self.state.read().await;
            let sstables = self.sstables.read().await;
            snapshot_scan_inputs_sync(
                &state,
                &sstables,
                self.pipeline.visible_seq_u64(),
                request.max_seq,
                start,
                end,
            )
        };
        super::ops::read::ensure_history(
            self.manifest.history_floors().for_range(start, end),
            vis.snapshot_seq,
        )?;

        let mut merge = MergeScan::new(
            KeyRange { start, end },
            vis,
            sstables,
            immutable_memtables
                .into_iter()
                .chain(std::iter::once(active_memtable)),
            limit,
        )?;
        if let Some(limit) = limit {
            page.entries.reserve(limit.min(MEMTABLE_BATCH * 4));
        }

        while !drain_visible_batch_sync(
            &mut merge,
            gate,
            gate_active,
            limit,
            request.probe_more,
            request.context,
            &mut page,
        )? {
            tokio::task::consume_budget().await;
        }

        Ok(page)
    }
}

/// Anzahl besuchter Versionen zwischen zwei kooperativen Abbruchprüfungen (`B-549`).
pub const SCAN_STOP_CHECK_STRIDE: usize = 64;

/// Zeigerbasierter Scan ohne Allokation je Eintrag (`B-549`).
///
/// Besitzt die beim Start gezogenen Handles (SSTables, MemTables) und die Bereichsgrenzen;
/// kein Lock wird gehalten. `advance` liefert Schlüssel und Wert als Slices, die bis zum
/// nächsten Aufruf gültig sind. Das Löschgate wird je Zugriff live geprüft (`INV-DELETE-2`).
pub struct BorrowingScan {
    merge: MergeScan,
    range: OwnedKeyRange,
    vis: Visibility,
    ssts: Vec<std::sync::Arc<SstableReader>>,
    mems: Vec<std::sync::Arc<crate::memtable::MemTable>>,
    gate: std::sync::Arc<crate::erasure::gate::StoreGate>,
    current: Option<Version>,
    visited: usize,
}

impl LsmStorage {
    /// Öffnet einen [`BorrowingScan`] über `[start, end]`-Grenzen. Einziger `.await`: Handles ziehen.
    pub async fn open_range_cursor(
        &self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
        max_seq: u64,
    ) -> Result<BorrowingScan> {
        self.open_borrowing_scan(start, end, max_seq).await
    }

    /// Öffnet einen [`BorrowingScan`] über alle Schlüssel mit `prefix`. Einziger `.await`: Handles ziehen.
    pub async fn open_prefix_cursor(&self, prefix: &[u8], max_seq: u64) -> Result<BorrowingScan> {
        let end = upper_bound_for_prefix(prefix);
        self.open_borrowing_scan(
            Bound::Included(prefix),
            end.as_deref().map_or(Bound::Unbounded, Bound::Excluded),
            max_seq,
        )
        .await
    }

    /// Öffnet einen [`BorrowingScan`] über `[start, end)`-Grenzen. Einziger `.await`: Handles ziehen.
    pub(crate) async fn open_borrowing_scan(
        &self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
        max_seq: u64,
    ) -> Result<BorrowingScan> {
        self.erasure.gate_ref().ensure_readable()?;
        let (active_memtable, mut mems, ssts, vis) = {
            let state = self.state.read().await;
            let sstables = self.sstables.read().await;
            snapshot_scan_inputs_sync(
                &state,
                &sstables,
                self.pipeline.visible_seq_u64(),
                max_seq,
                start,
                end,
            )
        };
        mems.push(active_memtable);
        build_borrowing_scan_sync(
            mems,
            ssts,
            vis,
            start,
            end,
            std::sync::Arc::clone(self.erasure.gate_ref()),
            self.manifest.history_floors(),
        )
    }
}

impl BorrowingScan {
    /// Nächster sichtbarer, nicht gelöschter Eintrag; `None` am Ende.
    pub fn advance(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        self.advance_inner(None)
    }

    /// Wie [`Self::advance`], prüft aber alle [`SCAN_STOP_CHECK_STRIDE`] besuchten Versionen
    /// `stop()` und bricht mit [`ContextraError::Timeout`] ab, sobald `true` zurückkommt.
    pub fn advance_stoppable(&mut self, stop: &dyn Fn() -> bool) -> Result<Option<(&[u8], &[u8])>> {
        self.advance_inner(Some(stop))
    }

    fn advance_inner(&mut self, stop: Option<&dyn Fn() -> bool>) -> Result<Option<(&[u8], &[u8])>> {
        loop {
            let Some(version) = self.merge.next_version()? else {
                self.current = None;
                return Ok(None);
            };
            self.visited = self.visited.wrapping_add(1);
            if let Some(check) = stop {
                if self.visited % SCAN_STOP_CHECK_STRIDE == 0 && check() {
                    return Err(ContextraError::Timeout(Box::new(
                        contextra_types::TimeoutDetail {
                            operation: "borrowing_scan".to_string(),
                            timeout_ms: 0,
                        },
                    )));
                }
            }
            if (version.seq & TOMBSTONE_BIT) != 0
                || (self.gate.is_active()
                    && self
                        .gate
                        .check_version(&version.key, contextra_types::Seq(version.seq))
                        .is_blocked())
            {
                continue;
            }
            let cur = self.current.insert(version);
            return Ok(Some((cur.key.as_ref(), cur.value.as_ref())));
        }
    }

    /// Setzt den Scan auf den ersten Schlüssel `>= target` (innerhalb des Bereichs).
    pub fn seek(&mut self, target: &[u8]) -> Result<()> {
        let start = match self.range.borrow().start {
            Bound::Included(s) if s > target => Bound::Included(s),
            Bound::Excluded(s) if s >= target => Bound::Excluded(s),
            _ => Bound::Included(target),
        };
        let end = self.range.borrow().end;
        let merge = if is_valid_range_bounds(start, end) {
            MergeScan::new(
                KeyRange { start, end },
                self.vis,
                self.ssts.iter().cloned(),
                self.mems.iter().cloned(),
                None,
            )?
        } else {
            MergeScan::new(
                KeyRange {
                    start: Bound::Unbounded,
                    end: Bound::Unbounded,
                },
                self.vis,
                std::iter::empty(),
                std::iter::empty(),
                None,
            )?
        };
        self.merge = merge;
        self.current = None;
        Ok(())
    }
}

impl contextra_ports::kv_read::KvCursor for BorrowingScan {
    fn advance(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        Self::advance(self)
    }

    fn advance_stoppable(
        &mut self,
        should_stop: &dyn Fn() -> bool,
    ) -> Result<Option<(&[u8], &[u8])>> {
        Self::advance_stoppable(self, should_stop)
    }

    fn seek(&mut self, target: &[u8]) -> Result<()> {
        Self::seek(self, target)
    }
}

/// Testzugang zu [`BorrowingScan`] (`B-549`); nur mit `test-hooks`.
#[cfg(feature = "test-hooks")]
pub struct BorrowingScanProbe(BorrowingScan);

#[cfg(feature = "test-hooks")]
impl BorrowingScanProbe {
    /// Nächster Eintrag; liefert nur die Längen, damit nichts kopiert wird.
    pub fn advance_lens(&mut self) -> Result<Option<(usize, usize)>> {
        Ok(self.0.advance()?.map(|(k, v)| (k.len(), v.len())))
    }

    /// Setzt auf den ersten Schlüssel `>= target`.
    pub fn seek(&mut self, target: &[u8]) -> Result<()> {
        self.0.seek(target)
    }

    /// Aktueller Schlüssel (nach `advance_lens`) als Kopie.
    pub fn current_key(&self) -> Option<Vec<u8>> {
        self.0.current.as_ref().map(|v| v.key.to_vec())
    }
}

/// Sentinel-Sequenz für den Test-Probe-Scan (`D-94`): liest den neuesten sichtbaren Stand.
#[cfg(feature = "test-hooks")]
const LATEST_PROBE_SEQ: u64 = u64::MAX;

#[cfg(feature = "test-hooks")]
impl LsmStorage {
    /// Öffnet einen Probe-Scan über alle Schlüssel mit `prefix`.
    pub async fn borrowing_scan_probe(&self, prefix: &[u8]) -> Result<BorrowingScanProbe> {
        let end = upper_bound_for_prefix(prefix);
        let scan = self
            .open_borrowing_scan(
                Bound::Included(prefix),
                end.as_deref().map_or(Bound::Unbounded, Bound::Excluded),
                LATEST_PROBE_SEQ,
            )
            .await?;
        Ok(BorrowingScanProbe(scan))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contextra_ports::kv_read::KvCursor;
    use std::sync::Arc;

    #[test]
    fn kv_cursor_seek_advance_eof_und_stop() -> Result<()> {
        let mem = Arc::new(crate::memtable::MemTable::new());
        for i in 0..80u32 {
            let key = Bytes::from(format!("k/{i:03}"));
            let val = Bytes::from(format!("v/{i:03}"));
            mem.put(key, val, u64::from(i) + 1, 1);
        }
        let range = OwnedKeyRange::from_borrowed(KeyRange {
            start: Bound::Included(b"k/"),
            end: Bound::Unbounded,
        });
        let vis = Visibility {
            snapshot_seq: 100,
            last_tx: 100,
        };
        let mems = vec![mem];
        let merge = MergeScan::new(
            range.borrow(),
            vis,
            std::iter::empty(),
            mems.iter().cloned(),
            None,
        )?;
        let mut scan = BorrowingScan {
            merge,
            range,
            vis,
            ssts: Vec::new(),
            mems,
            gate: Arc::new(crate::erasure::gate::StoreGate::new()),
            current: None,
            visited: 0,
        };

        let cur: &mut dyn KvCursor = &mut scan;
        // `seek` springt direkt zu "k/078", danach folgen "k/079" und EOF.
        cur.seek(b"k/078")?;
        assert_eq!(cur.advance()?, Some((&b"k/078"[..], &b"v/078"[..])));
        assert_eq!(cur.advance()?, Some((&b"k/079"[..], &b"v/079"[..])));
        assert_eq!(cur.advance()?, None);

        // `advance_stoppable` bricht spätestens nach `DEADLINE_CHECK_STRIDE` ab.
        cur.seek(b"k/000")?;
        let mut seen = 0usize;
        let stop_res = loop {
            match cur.advance_stoppable(&|| true) {
                Ok(Some(_)) => seen += 1,
                Ok(None) => break Ok(seen),
                Err(e) => break Err(e),
            }
        };
        assert!(matches!(stop_res, Err(ContextraError::Timeout(_))));
        assert!(seen < contextra_types::DEADLINE_CHECK_STRIDE);
        Ok(())
    }
}
