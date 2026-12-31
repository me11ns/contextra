//! # `MANIFEST` (Ring 1)
//!
//! Nennt alle Dateien, die zum Store gehören, und den WAL-Schnitt. Format und Veröffentlichung
//! stehen in [`v3`]; [`Manifest`] macht daraus einen Schreiber für nebenläufige Tasks.

// WP-S6: Längen- und Offsetfelder im Format nie mit `as` abschneiden (`try_from` nutzen).
#![deny(clippy::cast_possible_truncation)]

mod artifacts;
mod durable;
pub(crate) mod history;
pub(crate) mod v3;

use std::collections::BTreeSet;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use contextra_ports::Clock;
use contextra_types::{CommitSeq, ContextraError, PoisonCauseKind, ProfileId, Result};

use crate::io_seam::StoreIo;
use crate::locking::lock_order::{ranked, RANK_MANIFEST_MUTEX};
use crate::time_index::TimeIndex;

pub use artifacts::{FusedFlushArtifacts, SegmentRef};
pub(crate) use history::{ColRef, Drops, HistoryTable};
pub use history::{
    HistoryPolicy, MAX_HISTORY_COLLECTIONS, MAX_HISTORY_VERSIONS, MAX_HISTORY_WINDOW,
};
pub(crate) use v3::{ManifestEdit, WalPosition};

/// Historien-Horizonte je Bereich (`D-246`, `D-249`).
#[derive(Debug, Clone)]
pub(crate) struct HistoryFloors {
    global: u64,
    table: Option<Arc<HistoryTable>>,
}

impl HistoryFloors {
    pub(crate) fn for_key(&self, key: &[u8]) -> u64 {
        match &self.table {
            Some(table) => history::collection_of(key)
                .and_then(|col| table.get(&col))
                .map_or(self.global, |entry| entry.floor),
            None => self.global,
        }
    }

    /// Für einen Bereich: liegt er in einer Sammlung, deren Wert, sonst der höchste aller.
    pub(crate) fn for_range(&self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> u64 {
        let Some(table) = &self.table else {
            return self.global;
        };
        let inside = |bound: Bound<&[u8]>| match bound {
            Bound::Included(key) | Bound::Excluded(key) => history::collection_of(key),
            Bound::Unbounded => None,
        };
        // Das Ende eines Scans über die ganze Sammlung liegt knapp hinter ihrem Präfix.
        let ends_with = |col| match end {
            Bound::Excluded(key) => {
                let mut successor = history::key_prefix(col);
                if let Some(last) = successor.last_mut() {
                    *last = last.saturating_add(1);
                }
                key == successor.as_slice()
            }
            Bound::Included(_) | Bound::Unbounded => false,
        };
        match inside(start) {
            Some(a) if inside(end) == Some(a) || ends_with(a) => {
                table.get(&a).map_or(self.global, |e| e.floor)
            }
            _ => table.values().map(|e| e.floor).fold(self.global, u64::max),
        }
    }
}

const NANOS_PER_MS: u64 = 1_000_000;

/// Exakte Header-Größe des Batch-WAL-Formats `MFW5` in Bytes (`SPEC §6.3`).
///
/// Steht hier in Ring 1 (`manifest`), damit `MANIFEST` v3 die Segmentgrenze prüfen kann, ohne
/// auf `wal` aufwärts zu zeigen; `wal::mfw5` re-exportiert die Konstante.
pub const MFW5_HEADER_LEN: usize = 24;

/// Checkpoint-Anker vor dem Löschen versiegelter WAL-Segmente (`I-12`, `D-81`).
///
/// Steht in `manifest`, damit `MANIFEST` v3 und `wal::mfw5` denselben Typ ohne Aufwärtskante
/// nutzen; `wal::mfw5` re-exportiert ihn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalCheckpoint {
    /// Kleinste noch nötige WAL-Segment-ID beim Replay.
    pub min_replay_seg_id: u32,
    /// Start-Byte-Offset im ersten zu replienden Segment (`>= MFW5_HEADER_LEN` oder `0`).
    pub min_replay_offset: u64,
    /// AEAD-Anker-Tag (`[0u8; 16]` im Klartext) vor bzw. bis zu diesem Schnitt.
    pub anchor_tag: [u8; 16],
    /// Höchste persistierte Commit-Sequenz der versiegelten Segmente (`retired_hwm_seq`).
    pub retired_hwm_seq: CommitSeq,
}

/// Millisekunden seit 1970, die nie zurückgehen, auch nicht über Neustarts.
///
/// Die Wanduhr allein genügt nicht: Ein Gerät ohne RTC beginnt nach jedem Start wieder bei 1970,
/// und eine zurückgestellte Uhr hielte jede Frist an. Vom höchsten je veröffentlichten Stand aus
/// zählt deshalb die monotone Uhr weiter. Springt die Wanduhr vor, gelten Fristen zu früh als
/// abgelaufen, nie zu spät; das kostet eine Verdichtung, keine Daten.
///
/// Steht in `manifest`, weil das `MANIFEST` den veröffentlichten Zeitstand führt;
/// `compaction::deadline` re-exportiert den Typ.
pub(crate) struct DeadlineClock {
    clock: Arc<dyn Clock>,
    /// Größter gesehener Abstand der Fristzeit zur monotonen Uhr. Wächst nur.
    offset_ms: AtomicU64,
}

impl DeadlineClock {
    /// `high_water_ms` ist der zuletzt dauerhaft festgehaltene Stand, 0 bei einem neuen Store.
    pub(crate) fn resume(clock: Arc<dyn Clock>, high_water_ms: u64) -> Self {
        let mono = clock.monotonic_nanos() / NANOS_PER_MS;
        Self {
            clock,
            offset_ms: AtomicU64::new(high_water_ms.saturating_sub(mono)),
        }
    }

    pub(crate) fn now_unix_ms(&self) -> u64 {
        let mono = self.clock.monotonic_nanos() / NANOS_PER_MS;
        let seen = (self.clock.now_unix_nanos() / NANOS_PER_MS).saturating_sub(mono);
        let offset = self.offset_ms.fetch_max(seen, Ordering::AcqRel).max(seen);
        mono.saturating_add(offset)
    }
}

/// Konvertiert eine aus persistentem Store-Format gelesene Sequenznummer in [`CommitSeq`].
#[inline]
pub(crate) const fn wire_seq_to_commit(raw: u64) -> CommitSeq {
    CommitSeq::from_wire(raw)
}

/// Stand einer Generation, wie ihn die übrigen Teile des Stores lesen.
#[derive(Debug, Clone)]
pub(crate) struct ManifestState {
    manifest: Arc<v3::ManifestV3>,
    artifacts: Arc<FusedFlushArtifacts>,
    /// Bis hierhin bilden die Segmente die Sichten vollständig ab.
    artifacts_seq: CommitSeq,
    history: Arc<HistoryTable>,
}

impl ManifestState {
    fn new(manifest: v3::ManifestV3) -> Result<Self> {
        let (artifacts_seq, artifacts) = match manifest.extension(v3::EXT_DERIVED_FILES) {
            Some(bytes) => artifacts::decode(bytes)?,
            None => (CommitSeq::ZERO, FusedFlushArtifacts::default()),
        };
        let history = Arc::new(manifest.history_table()?);
        Ok(Self {
            history,
            manifest: Arc::new(manifest),
            artifacts: Arc::new(artifacts),
            artifacts_seq,
        })
    }

    /// Höchste je veröffentlichte Zeit.
    pub(crate) fn clock_hwm_unix_ms(&self) -> u64 {
        self.manifest.clock_hwm_unix_ms
    }

    /// Grabsteinstempel der SSTable `path`, 0 wenn unbekannt.
    pub(crate) fn oldest_tombstone_ms(&self, path: &Path) -> u64 {
        let name = path.file_name().and_then(|name| name.to_str());
        self.manifest
            .ssts()
            .iter()
            .find(|entry| name == Some(entry.file_name().as_str()))
            .map_or(0, |entry| entry.oldest_tombstone_unix_ms)
    }

    /// Dateinamen der lebenden SSTables.
    pub(crate) fn sst_names(&self) -> BTreeSet<String> {
        self.manifest
            .ssts()
            .iter()
            .map(v3::SstEntry::file_name)
            .collect()
    }

    /// Dateinamen aller SSTables, Segmente und HNSW-Snapshots.
    pub(crate) fn file_names(&self) -> BTreeSet<String> {
        let mut names = self.artifacts.file_names();
        names.extend(self.manifest.ssts().iter().map(v3::SstEntry::file_name));
        names
    }

    /// Segmente und HNSW-Snapshots des letzten Flushs.
    pub(crate) fn latest_artifacts(&self) -> &FusedFlushArtifacts {
        &self.artifacts
    }

    /// Siehe [`v3::ManifestV3::history_floor`].
    pub(crate) fn history_floor(&self) -> Option<u64> {
        self.manifest.history_floor()
    }

    /// Sammlungen mit eingeschalteter Historie.
    pub(crate) fn history(&self) -> &Arc<HistoryTable> {
        &self.history
    }

    /// Obere Schranke der Segmentkette.
    pub(crate) fn artifacts_seq(&self) -> CommitSeq {
        self.artifacts_seq
    }

    /// Schnitt des letzten Flushs; `None`, solange es keinen gab.
    pub(crate) fn wal_checkpoint(&self) -> Option<WalCheckpoint> {
        let checkpoint = self.manifest.checkpoint();
        (checkpoint.min_replay_offset > 0).then_some(checkpoint)
    }

    /// Alles bis hierhin steht vollständig in SSTables.
    pub(crate) fn applied_seq(&self) -> CommitSeq {
        self.manifest.checkpoint().retired_hwm_seq
    }

    /// Segmentstand zum Wiederherstellen der Sichten. `None`, wenn es keinen Flush gab oder den
    /// Segmenten Frames fehlen, die das WAL nicht mehr hat.
    pub(crate) fn restorable_views_seq(&self) -> Option<CommitSeq> {
        let applied = self.applied_seq();
        (applied > CommitSeq::ZERO && self.artifacts_seq == applied).then_some(applied)
    }

    /// Siehe [`v3::ManifestV3::confirmed_wal`].
    pub(crate) fn confirmed_wal(&self) -> WalPosition {
        self.manifest.confirmed_wal()
    }

    /// Eindeutige 16-Byte-Kennung dieses Stores (`store_id`).
    pub(crate) fn store_id(&self) -> [u8; 16] {
        self.manifest.store_id()
    }

    /// Verankerte Schlüssel-Epoche im `MANIFEST` (`0`, solange kein Schlüsselregister verankert ist).
    pub(crate) fn epoch_kek_id(&self) -> u64 {
        self.manifest.epoch_kek_id()
    }

    /// `true`, wenn das `MANIFEST` `INCOMPAT_DOC_DEK` trägt.
    pub(crate) fn doc_dek(&self) -> bool {
        self.manifest.doc_dek()
    }

    /// `true`, wenn das `MANIFEST` `INCOMPAT_SEALED_SINCE_GENESIS` trägt.
    pub(crate) fn sealed_since_genesis(&self) -> bool {
        self.manifest.sealed_since_genesis()
    }
}

/// Wie weit das WAL mit `fsync` bestätigt ist. Der WAL-Aktor meldet es, jede Veröffentlichung
/// übernimmt es ins `MANIFEST`.
#[derive(Debug, Default)]
pub(crate) struct ConfirmedWal(AtomicU64);

impl ConfirmedWal {
    /// Nur nach geglücktem `fsync` aufrufen; ein älterer Stand ändert nichts.
    pub(crate) fn advance(&self, end: WalPosition) {
        // Segment oben, Offset unten, damit beides zusammen wechselt. Ein zu kleiner Offset
        // bestätigt nur weniger.
        let offset = u32::try_from(end.offset).unwrap_or(u32::MAX);
        let packed = (u64::from(end.seg_id) << 32) | u64::from(offset);
        self.0.fetch_max(packed, Ordering::AcqRel);
    }

    fn get(&self) -> WalPosition {
        let packed = self.0.load(Ordering::Acquire);
        WalPosition {
            seg_id: u32::try_from(packed >> 32).unwrap_or(u32::MAX),
            offset: packed & u64::from(u32::MAX),
        }
    }
}

/// Schreiber des `MANIFEST` für nebenläufige Tasks.
///
/// Eine Veröffentlichung läuft auch dann zu Ende, wenn ihr Aufrufer verworfen wird; Platte und
/// Speicher laufen so nicht auseinander.
#[derive(Clone)]
pub struct Manifest {
    inner: Arc<Inner>,
}

struct Inner {
    #[cfg(any(test, feature = "test-hooks"))]
    io: StoreIo,
    dir: PathBuf,
    deadline_clock: Arc<DeadlineClock>,
    store: Arc<parking_lot::Mutex<v3::ManifestStore>>,
    state: parking_lot::RwLock<ManifestState>,
    poison: OnceLock<PoisonCauseKind>,
    confirmed_wal: Arc<ConfirmedWal>,
    /// Geltender Historien-Horizont (`D-246`), ohne Lock für die Lesewege. Wächst nur.
    history_floor: AtomicU64,
    /// Ob irgendeine Sammlung Historie führt: Ohne sie kostet der Leseweg nichts.
    has_history: AtomicBool,
    /// Zeit→Sequenz für das Aufbewahrungsfenster; fehlt ohne Pipeline (nur Tests).
    time_index: OnceLock<Arc<parking_lot::RwLock<TimeIndex>>>,
}

impl std::fmt::Debug for Manifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manifest")
            .field("dir", &self.inner.dir)
            .finish_non_exhaustive()
    }
}

/// Zugang zum `MANIFEST` beim Öffnen: Schlüssel und Uhr des Stores.
pub(crate) struct ManifestAccess {
    pub(crate) io: StoreIo,
    pub(crate) dir: PathBuf,
    pub(crate) clock: Arc<dyn contextra_ports::Clock>,
    pub(crate) mac_key: Option<v3::ManifestMacKey>,
}

impl ManifestAccess {
    /// `key_manager` ist `None` in einem unverschlüsselten Store.
    pub(crate) fn new(
        io: StoreIo,
        dir: &Path,
        clock: Arc<dyn contextra_ports::Clock>,
        key_manager: Option<&contextra_crypto::KeyManager>,
    ) -> Result<Self> {
        let mac_key = match key_manager {
            Some(km) => Some(v3::ManifestMacKey::new(*km.derive_subkey(MAC_KEY_INFO)?)),
            None => None,
        };
        Ok(Self {
            io,
            dir: dir.to_path_buf(),
            clock,
            mac_key,
        })
    }

    /// Legt das `MANIFEST` eines neuen Stores ohne Dokument-DEK-Flags an (Test-Kompatibilität).
    #[cfg(test)]
    pub(crate) fn create_sync(self, store_id: [u8; 16], profile: ProfileId) -> Result<Manifest> {
        self.create_with_flags_sync(store_id, profile, false)
    }

    /// Legt das `MANIFEST` eines neuen Stores ohne Dokument-DEK-Flags an (Test-Kompatibilität).
    #[cfg(test)]
    pub(crate) async fn create(self, store_id: [u8; 16], profile: ProfileId) -> Result<Manifest> {
        blocking(move || self.create_sync(store_id, profile)).await
    }

    /// Synchrone Anlage des `MANIFEST` für einen neuen Store. Bei `sealed_since_genesis == true`
    /// werden `INCOMPAT_DOC_DEK | INCOMPAT_SEALED_SINCE_GENESIS` gesetzt.
    pub(crate) fn create_with_flags_sync(
        self,
        store_id: [u8; 16],
        profile: ProfileId,
        sealed_since_genesis: bool,
    ) -> Result<Manifest> {
        let deadline = DeadlineClock::resume(Arc::clone(&self.clock), 0);
        let now = deadline.now_unix_ms();
        let (io, mac_key) = (self.io.clone(), self.mac_key.clone());
        let store = v3::ManifestStore::create_with_flags(
            io,
            &self.dir,
            store_id,
            profile,
            mac_key,
            now,
            sealed_since_genesis,
        )?;
        Manifest::new(self, store, deadline)
    }

    /// Liest das vorhandene `MANIFEST` synchron und schreibt es neu, bevor die Recovery etwas
    /// entfernt.
    pub(crate) fn open_sync(self) -> Result<Manifest> {
        let vfs = self.io.vfs();
        let loaded = v3::load(vfs.as_ref(), &self.dir, self.mac_key.as_ref())?
            .ok_or_else(|| ContextraError::Internal("MANIFEST verschwunden".into()))?;
        // Vor dem Neuschreiben prüfen, dass auch die Erweiterungen lesbar und alle SSTables
        // da sind.
        ManifestState::new(loaded.clone())?;
        loaded.verify_ssts(vfs.as_ref(), &self.dir)?;
        let highest = vfs
            .list_dir(&self.dir)?
            .iter()
            .filter_map(|name| v3::parse_sst_file_name(name))
            .max();
        let deadline = DeadlineClock::resume(Arc::clone(&self.clock), loaded.clock_hwm_unix_ms);
        let now = deadline.now_unix_ms();
        let (io, mac_key) = (self.io.clone(), self.mac_key.clone());
        let store = v3::ManifestStore::resume(io, &self.dir, loaded, mac_key, highest, now)?;
        Manifest::new(self, store, deadline)
    }

    /// Liest das vorhandene `MANIFEST` und schreibt es neu, bevor die Recovery etwas entfernt.
    pub(crate) async fn open(self) -> Result<Manifest> {
        blocking(move || self.open_sync()).await
    }
}

/// Bindet den MAC des `MANIFEST` an den Store-Schlüssel.
const MAC_KEY_INFO: &[u8] = b"CTX-MAN-MAC-V3";

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ContextraError::Storage(format!("MANIFEST-Task: {e}").into()))?
}

impl Manifest {
    fn new(
        access: ManifestAccess,
        store: v3::ManifestStore,
        deadline_clock: DeadlineClock,
    ) -> Result<Self> {
        let state = ManifestState::new(store.current().clone())?;
        let history_floor = AtomicU64::new(state.history_floor().unwrap_or(0));
        let has_history = AtomicBool::new(!state.history.is_empty());
        Ok(Self {
            inner: Arc::new(Inner {
                has_history,
                time_index: OnceLock::new(),
                #[cfg(any(test, feature = "test-hooks"))]
                io: access.io,
                dir: access.dir,
                deadline_clock: Arc::new(deadline_clock),
                store: Arc::new(parking_lot::Mutex::new(store)),
                state: parking_lot::RwLock::new(state),
                poison: OnceLock::new(),
                confirmed_wal: Arc::default(),
                history_floor,
            }),
        })
    }

    /// Fristuhr des Stores; setzt den zuletzt veröffentlichten Zeitstand fort.
    pub(crate) fn deadline_clock(&self) -> Arc<DeadlineClock> {
        Arc::clone(&self.inner.deadline_clock)
    }

    /// Stand der zuletzt veröffentlichten Generation.
    pub(crate) fn state(&self) -> ManifestState {
        self.inner.state.read().clone()
    }

    /// Grund, aus dem das `MANIFEST` nichts mehr annimmt (`INV-FSYNC-1`).
    pub(crate) fn poison_cause(&self) -> Option<PoisonCauseKind> {
        self.inner.poison.get().copied()
    }

    /// Unterhalb dieser Sequenz können Fassungen verworfen sein (`D-246`).
    pub(crate) fn history_floor(&self) -> u64 {
        self.inner.history_floor.load(Ordering::Acquire)
    }

    /// Aktueller Stand der Horizonte, für Leser, die ihn festhalten.
    pub(crate) fn history_floors(&self) -> HistoryFloors {
        let table = self
            .inner
            .has_history
            .load(Ordering::Acquire)
            .then(|| Arc::clone(&self.inner.state.read().history));
        HistoryFloors {
            global: self.history_floor(),
            table,
        }
    }

    /// Verbindet den Zeitindex der Pipeline mit dem Aufbewahrungsfenster.
    pub(crate) fn attach_time_index(&self, time_index: Arc<parking_lot::RwLock<TimeIndex>>) {
        // Ein Store hängt seinen Zeitindex genau einmal an.
        self.inner.time_index.get_or_init(|| time_index);
    }

    /// Höchste Sequenz, die vor `window_ms` schon festgeschrieben war; 0, wenn keine.
    pub(crate) fn seq_before_window(&self, window_ms: u64) -> u64 {
        let cutoff = self
            .inner
            .deadline_clock
            .now_unix_ms()
            .saturating_sub(window_ms);
        self.inner
            .time_index
            .get()
            .and_then(|index| index.read().resolve_at_or_before(cutoff))
            .map_or(0, |seq| seq.as_u64())
    }

    /// Legt beim Öffnen den Horizont eines Bestands ohne Feld fest; `seq` ist sein letzter Stand.
    ///
    /// Eine volle Platte darf das Öffnen und damit das Löschen nicht verhindern: Dann gilt der
    /// Wert im Speicher, und die nächste Veröffentlichung schreibt ihn mit. Ein Absturz davor
    /// leitet ihn neu ab, nie niedriger.
    pub(crate) fn adopt_history_floor(&self, seq: u64) -> Result<()> {
        if self.state().history_floor().is_some() {
            return Ok(());
        }
        self.inner.history_floor.fetch_max(seq, Ordering::AcqRel);
        match self.publish_sync(ManifestEdit::default()) {
            Err(error) if self.poison_cause().is_none() && v3::is_no_space(&error) => {
                tracing::warn!(%error, "Historien-Horizont folgt mit der nächsten Veröffentlichung");
                Ok(())
            }
            other => other,
        }
    }

    /// Gemeinsamer Stand der bestätigten WAL-Grenze.
    pub(crate) fn confirmed_wal(&self) -> Arc<ConfirmedWal> {
        Arc::clone(&self.inner.confirmed_wal)
    }

    /// Vergibt synchron eine Kennung für eine neue SSTable und liefert deren Pfad.
    pub(crate) fn allocate_sst_sync(&self) -> Result<PathBuf> {
        let id = ranked(RANK_MANIFEST_MUTEX, || self.inner.store.lock()).allocate_sst_id()?;
        Ok(self.inner.dir.join(v3::sst_file_name(id)))
    }

    /// Vergibt eine Kennung für eine neue SSTable und liefert deren Pfad.
    pub(crate) async fn allocate_sst(&self) -> Result<PathBuf> {
        self.allocate_sst_sync()
    }

    /// Veröffentlicht `edit` synchron als neue Generation (ohne `spawn_blocking`).
    /// `Ok` heißt dauerhaft.
    ///
    /// # Errors
    /// Ohne [`Self::poison_cause`] gilt der bisherige Stand weiter. Sonst ist offen, welche der
    /// beiden Fassungen auf der Platte steht; dann keine Datei entfernen.
    pub(crate) fn publish_sync(&self, edit: ManifestEdit) -> Result<()> {
        let mut store = ranked(RANK_MANIFEST_MUTEX, || self.inner.store.lock());
        let now_unix_ms = self.inner.deadline_clock.now_unix_ms();
        let edit = edit
            .confirmed_wal(self.inner.confirmed_wal.get())
            .history_floor(self.history_floor());
        let published = store.publish(edit, now_unix_ms);
        if let Some(cause) = store.poison_cause() {
            self.inner.poison.get_or_init(|| cause);
        }
        published?;
        let state = ManifestState::new(store.current().clone())?;
        #[cfg(all(not(contextra_loom), any(test, feature = "test-hooks")))]
        let checked = state.clone();
        // Vor der Rückkehr: Die neue Reader-Liste wird erst danach sichtbar.
        self.inner
            .history_floor
            .fetch_max(state.history_floor().unwrap_or(0), Ordering::AcqRel);
        let has_history = !state.history.is_empty();
        *self.inner.state.write() = state;
        self.inner.has_history.store(has_history, Ordering::Release);
        drop(store);
        #[cfg(all(not(contextra_loom), any(test, feature = "test-hooks")))]
        if let Some(ledger) = self.inner.io.file_ledger() {
            ledger.record_and_verify_manifest(self.inner.io.vfs().as_ref(), &checked)?;
        }
        Ok(())
    }

    /// Veröffentlicht `edit` als neue Generation. `Ok` heißt dauerhaft.
    ///
    /// # Errors
    /// Ohne [`Self::poison_cause`] gilt der bisherige Stand weiter. Sonst ist offen, welche der
    /// beiden Fassungen auf der Platte steht; dann keine Datei entfernen.
    pub(crate) async fn publish(&self, edit: ManifestEdit) -> Result<()> {
        // Der Task besitzt einen `Manifest`-Klon und führt Sperre sowie Speicherstand selbst
        // nach. So bleibt beides beieinander, wenn der Aufrufer verworfen wird.
        let manifest = self.clone();
        let task = tokio::task::spawn_blocking(move || manifest.publish_sync(edit));
        match task.await {
            Ok(published) => published,
            Err(error) => {
                // Ob geschrieben wurde, ist unbekannt: fail-closed.
                let cause = PoisonCauseKind::WriteFailed;
                self.inner.poison.get_or_init(|| cause);
                Err(ContextraError::Storage(
                    format!("MANIFEST-Task: {error}").into(),
                ))
            }
        }
    }
}

/// Ergebnis der schreibfreien Prüfung eines Store-Verzeichnisses (`D-92`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreOpenKind {
    /// Kein Store vorhanden.
    Fresh,
    /// `MANIFEST` v3 vorhanden, Inhalt noch ungeprüft.
    Existing,
}

/// Prüft `dir` synchron, ohne etwas zu verändern, und lehnt ältere Bestände ab.
///
/// # Errors
/// `UnsupportedStoreVersion` für ältere Formate von `MANIFEST` und WAL sowie für Daten ohne
/// `MANIFEST`, `SegmentCorrupt` für ein `MANIFEST` mit unbekannter Kennung.
pub(crate) fn inspect_store_format_sync(dir: &Path, io: &StoreIo) -> Result<StoreOpenKind> {
    let vfs = io.vfs();
    if !vfs.exists(dir)? {
        return Ok(StoreOpenKind::Fresh);
    }
    let mut kind = StoreOpenKind::Fresh;
    let mut has_data = false;
    for path in vfs.read_dir(dir)? {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == v3::FILE_NAME {
            kind = StoreOpenKind::Existing;
        }
        has_data |= name.ends_with(".sst")
            || name.ends_with(".wal")
            || name == "wal.log"
            || ((name.starts_with("wal_") || name.starts_with("wal-")) && name.ends_with(".log"));
    }
    match kind {
        StoreOpenKind::Existing => v3::check_format(vfs.as_ref(), dir)?,
        StoreOpenKind::Fresh if has_data => {
            return Err(ContextraError::UnsupportedStoreVersion {
                found: "Datendateien ohne MANIFEST".into(),
            })
        }
        StoreOpenKind::Fresh => {}
    }
    Ok(kind)
}

/// Einstieg für Fuzzing: liest das `MANIFEST` in `dir`, ohne etwas zu verändern.
///
/// # Errors
/// Wie beim Öffnen des Stores.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn fuzz_load(dir: &Path) -> Result<()> {
    let env = crate::io_seam::StoreEnv::system();
    if let Some(loaded) = v3::load(env.io.vfs().as_ref(), dir, None)? {
        ManifestState::new(loaded)?;
    }
    Ok(())
}

#[cfg(test)]
mod history_floor_tests {
    use super::*;
    use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs, ErrKind};

    /// `D-246`: Ein Altbestand auf voller Platte öffnet trotzdem, der Horizont gilt sofort und
    /// steht mit der nächsten Veröffentlichung im `MANIFEST`.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn history_floor_altbestand_auf_voller_platte() -> Result<()> {
        let vfs = CrashVfs::new(CrashSeed(246));
        let dir = Path::new("/d");
        contextra_ports::Vfs::create_dir_all(&vfs, dir)?;
        let access = || ManifestAccess {
            io: StoreIo::new(Arc::new(vfs.clone())),
            dir: dir.to_path_buf(),
            clock: Arc::new(contextra_ports::clock::SystemClock::new()),
            mac_key: None,
        };
        access().create_sync([7; 16], ProfileId::EDGE)?;
        v3::strip_history_floor_for_test(&vfs, dir)?;
        let manifest = access().open_sync()?;
        assert_eq!(manifest.state().history_floor(), None);

        vfs.fail_op(vfs.op_count() + 1, ErrKind::NoSpace);
        manifest.adopt_history_floor(5)?;
        assert_eq!(manifest.history_floor(), 5);
        assert_eq!(manifest.state().history_floor(), None, "nichts geschrieben");
        assert_eq!(manifest.poison_cause(), None);

        manifest.publish_sync(ManifestEdit::default())?;
        assert_eq!(access().open_sync()?.history_floor(), 5);
        Ok(())
    }
}
