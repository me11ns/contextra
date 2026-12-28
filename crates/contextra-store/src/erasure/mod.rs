//! # Erasure-Kernel (`contextra-store`, Ring 1)
//!
//! Implementiert das nicht umgehbare Lösch-Subsystem im primären Speicher:
//! - Durables Auftragsjournal (`journal.log`) mit Pre-Allokation, CRC-32 (IEEE) und Vergiftungsschutz
//! - Synchrones, I/O-freies Read-Gate (`StoreGate`) mit copy-on-write Snapshot und Epoche
//! - Zustandsloser Löschfilter (`EraseFilter`) für MemTable, Flush, Compaction und Replay
//! - Physisches Entfernen in MemTable (`MemTable::retain`), SSTables (1:1-Rewrite) und WAL-Schnitt
//! - Atomare Pending-Delete-Liste (`pending-delete.list`) für crashsichere Datei-Entsorgung
//!
//! ## Invarianten
//! - Zustandswechsel gelten erst nach dauerhaftem Journal-Eintrag; ein Schreibfehler vergiftet
//!   das Journal. Ist es beim Öffnen korrupt, sperrt das Gate fail-closed.
//! - `Sealed` entsteht nur mit `purged`: je erwarteter Schicht ein Zeuge ohne Rest. Vorher sind
//!   ausstehende Dateilöschungen erledigt, Quarantäne-Dateien mit möglichem Rest entsorgt und
//!   das Dateiinventar geprüft.
//! - Ein beendeter Plan bleibt im Journal, bis der Aufrufer ihn verwirft (`forget_completed`),
//!   damit der Löschbeleg nach einem Absturz nachholbar ist. Offene und unbestätigte Pläne
//!   zählen zusammen gegen `max_open_jobs`; darüber weist `accept` mit `Busy` ab. Das Journal
//!   hält damit höchstens 64 Pläne zu je höchstens 1 MiB Schlüsselmustern.
//! - Sperrordnung: `rewrite_gate` (50), `flush_mutex` (100), Kernel-Zustand (150), …,
//!   Gate (960), siehe `lsm::lock_order`.
//!
//! ## Offene Lücken
//! Kein Produktweg setzt bisher `holds` (kein Legal Hold). Der Überblick über die ganze Kette
//! steht in `contextra-engine`, Modul `erasure`.
//!
//! ## Öffentliche Fläche
//! Ausschließlich [`StoreErasureKernel`], [`StoreErasureConfig`], [`BootReport`],
//! [`LegalHoldRecord`] und [`LegalHoldReleaseOutcome`] sind `pub`.

pub(crate) use crate::erase_filter as filter;
pub(crate) use crate::gate;
pub mod hold_coord;
pub mod holds;
pub(crate) mod inventory;
pub(crate) mod journal;
pub(crate) use crate::pending_delete as pending;
pub use crate::pending_signal;
pub(crate) mod purge_lsm;
pub(crate) mod purge_segments;
pub(crate) mod quarantine;
pub(crate) mod replay;
pub(crate) mod seal;
pub(crate) mod transitions;

pub use holds::{HoldState, LegalHoldRecord, LegalHoldReleaseOutcome};

use crate::erasure::filter::CollapseMap;
use crate::erasure::gate::{GatePhase, JobGate, StoreGate};
use crate::erasure::hold_coord::HoldCoordinator;
use crate::erasure::holds::{synthetic_hold_gate_id, HoldStore};
use crate::erasure::journal::{
    encode_resolved_scope, is_valid_key_revocation_kind, layer_sort_key, Journal, JournalRecord,
    MAX_KEY_REVOCATION_TARGETS,
};
use crate::erasure::pending::PendingDelete;
use crate::erasure::purge_lsm::{
    build_filter, collect_temp_file_paths, erase_compact_tick, erase_wal_cut, purge_memtables,
    KernelStoreScanner, StoreDeps, StorePrivilegedReader,
};
use crate::erasure::seal::{
    compute_guarantee, compute_witness_merkle_root, evaluate_witnesses, SealInput,
};
use contextra_ports::erasure::{
    AcceptReceipt, DocScope, EraseRequest, ErasureKernel, GateReceipt, JobView,
    KeyRevocationTarget, PrivilegedRead, PurgeCx, PurgeOutcome, ResolvedScope, SealReceipt,
};
use contextra_ports::gate::ReadGate;
use contextra_ports::scanner::{LayerScanner, LayerWitness, WitnessLayer};
use contextra_ports::BoxFuture;
use contextra_types::{
    ErasureError, ErasureException, ErasureId, ErasureIoStage, ErasurePolicy, ErasureState,
    ErasureStatus, Guarantee, LayerErrorKind, LayerProgress, LayerStatus, Seq, TargetKind,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// Vorabfüllung des Erasure-Journals. Nicht die Neuschreib-Reserve `RESERVE` (`D-98`,
/// [`crate::segments::DEFAULT_ERASE_RESERVE_BYTES`]), die G3 Platz für Ersatzdateien hält.
const DEFAULT_JOURNAL_RESERVE_BYTES: u64 = 64 * 1024;
const DEFAULT_MAX_OPEN_JOBS: u32 = 64;
const DEFAULT_MAX_PLAN_BYTES: u32 = 16 * 1024 * 1024;
const DEFAULT_ERASE_IO_SHARE: f32 = 0.5;
const DEFAULT_PENDING_RETRY_LIMIT: u32 = 10;

/// Konfiguration für den [`StoreErasureKernel`] (§3.1).
///
/// Besitzt bewusst kein `Default`, da `dir` explizit vom Datenpfad abgeleitet muss.
#[derive(Clone, Debug)]
pub struct StoreErasureConfig {
    /// Ablageverzeichnis für Journal und Pending-Delete-Liste (`<data_dir>/erasure`).
    pub dir: PathBuf,
    /// Vorab reservierter Speicherplatz für das Journal (Default: 64 KiB, lazy bei erstem Job).
    pub reserve_bytes: u64,
    /// Maximale Anzahl Pläne im Journal: offene Aufträge und beendete, deren Folgeschritte der
    /// Aufrufer noch nicht bestätigt hat (Default: 64).
    pub max_open_jobs: u32,
    /// Maximale Bytegröße eines einzelnen Journal-Frames (Default: 16 MiB).
    pub max_plan_bytes: u32,
    /// Anteil der I/O-Bandbreite für physisches Löschen gegenüber Compaction (Default: 0.5).
    pub erase_io_share: f32,
    /// Schwellwert für Wiederholungsversuche bei Pending-Delete vor Alarmierung (Default: 10).
    pub pending_retry_limit: u32,
}

impl StoreErasureConfig {
    /// Erzeugt eine Standardkonfiguration für das angegebene Store-Datenverzeichnis.
    pub fn for_data_dir(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("erasure"),
            reserve_bytes: DEFAULT_JOURNAL_RESERVE_BYTES,
            max_open_jobs: DEFAULT_MAX_OPEN_JOBS,
            max_plan_bytes: DEFAULT_MAX_PLAN_BYTES,
            erase_io_share: DEFAULT_ERASE_IO_SHARE,
            pending_retry_limit: DEFAULT_PENDING_RETRY_LIMIT,
        }
    }
}

/// Startbericht des Erasure-Kernels nach Recovery (§5.4).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct BootReport {
    /// `true`, wenn das Journal korrupt war und der Store im Fail-Closed-Modus gestartet ist.
    pub fail_closed: bool,
    /// Anzahl offener (nicht-terminaler) Aufträge nach Recovery.
    pub jobs_open: u32,
    /// `true`, wenn beim Boot ein unvollständiges Tail-Frame abgeschnitten wurde (CP-13).
    pub torn_tail_truncated: bool,
    /// Anzahl der beim Boot über Pending-Delete entfernten Dateien.
    pub pending_deleted: u32,
    /// SSTable-Pfade, die beim Start als unmanifestiert erkannt wurden.
    pub orphans: Vec<PathBuf>,
}

#[inline]
fn layer_map_key(layer: &WitnessLayer) -> (u8, String) {
    let (tag, name) = layer_sort_key(layer);
    (tag, name.to_string())
}

fn map_revocation_target(
    target: &KeyRevocationTarget,
) -> Result<(contextra_crypto::KeyKind, [u8; 16]), ErasureError> {
    let kind = match target.kind {
        KeyRevocationTarget::KIND_SUBJECT => contextra_crypto::KeyKind::Subject,
        KeyRevocationTarget::KIND_DOCUMENT => contextra_crypto::KeyKind::Document,
        KeyRevocationTarget::KIND_HOLD => contextra_crypto::KeyKind::Hold,
        _ => return Err(ErasureError::InvalidTarget("invalid key revocation kind")),
    };
    Ok((kind, target.id_hash))
}

#[derive(Clone)]
pub(crate) struct Job {
    pub id: ErasureId,
    pub state: ErasureState,
    pub plan: Arc<ResolvedScope>,
    pub policy: ErasurePolicy,
    pub expected_layers: Vec<WitnessLayer>,
    pub gated_seq: Option<Seq>,
    /// Nur im Speicher: Spätere Leser prüfen das Gate live (`INV-DELETE-2`). Nach einem
    /// Neustart steht es vor dem ersten Leser, deshalb genügt dort `0`.
    pub reader_mark: u64,
    pub layer_cursor: BTreeMap<(u8, String), LayerProgress>,
    pub layer_attempts: BTreeMap<(u8, String), u32>,
    pub layer_remaining: BTreeMap<(u8, String), u64>,
    pub collapse: CollapseMap,
    pub attempt: u32,
    pub guarantee_reached: Guarantee,
    pub exceptions: Vec<ErasureException>,
    pub holds: u32,
    pub requested_at: u64,
    pub gated_at: Option<u64>,
    pub sealed_at: Option<u64>,
    pub purge_started: bool,
    pub keys_destroyed: bool,
    pub revoke_targets: Vec<KeyRevocationTarget>,
    pub keys_base_epoch: Option<u64>,
    pub key_epoch: Option<u64>,
    pub witness_root: Option<[u8; 32]>,
    pub completed_at_ns: Option<u64>,
    pub purged_seq: Option<u64>,
    pub sealed_flag: Arc<AtomicBool>,
    pub raw_records: Vec<JournalRecord>,
}

impl Job {
    pub(crate) fn new_requested(
        id: ErasureId,
        plan: Arc<ResolvedScope>,
        policy: ErasurePolicy,
        expected_layers: Vec<WitnessLayer>,
        requested_at: u64,
        revoke_targets: Vec<KeyRevocationTarget>,
        raw_records: Vec<JournalRecord>,
    ) -> Self {
        Self {
            id,
            state: ErasureState::Requested,
            plan,
            policy,
            expected_layers,
            gated_seq: None,
            reader_mark: 0,
            layer_cursor: BTreeMap::new(),
            layer_attempts: BTreeMap::new(),
            layer_remaining: BTreeMap::new(),
            collapse: CollapseMap::new(),
            attempt: 0,
            guarantee_reached: Guarantee::NONE,
            exceptions: Vec::new(),
            holds: 0,
            requested_at,
            gated_at: None,
            sealed_at: None,
            purge_started: false,
            keys_destroyed: false,
            revoke_targets,
            keys_base_epoch: None,
            key_epoch: None,
            witness_root: None,
            completed_at_ns: None,
            purged_seq: None,
            sealed_flag: Arc::new(AtomicBool::new(false)),
            raw_records,
        }
    }

    /// Sequenz eines Lesers aus der Zeit vor dem Gate, der noch läuft. Nur er verzögert
    /// Siegel und Abschluss; neue Leser dürfen die Löschung nicht aushungern.
    fn reader_blocker(&self, readers: &crate::txn::SnapshotRegistry) -> Option<u64> {
        readers.min_older_than(self.reader_mark, self.gated_seq?.0)
    }

    pub(crate) fn transition_to(&mut self, next: ErasureState) -> Result<(), ErasureError> {
        transitions::check_transition(&self.state, &next)?;
        self.state = next;
        Ok(())
    }

    fn to_job_gate(&self) -> JobGate {
        JobGate {
            id: self.id,
            scope: Arc::new(self.plan.keys.clone()),
            docs: self.plan.docs.clone(),
            up_to: self.gated_seq.unwrap_or(crate::gate::UNBOUNDED_GATE_SEQ),
            phase: if self.purge_started {
                GatePhase::Erased
            } else {
                GatePhase::Restricted
            },
            reinsert_after_sealed: matches!(
                self.policy.reinsert,
                contextra_types::ReinsertPolicy::AllowAfterSealed
            ),
            sealed: matches!(self.state, ErasureState::Sealed | ErasureState::Completed),
        }
    }

    fn to_status(&self) -> ErasureStatus {
        let mut layers = Vec::with_capacity(self.expected_layers.len());
        for layer in &self.expected_layers {
            let lkey = layer_map_key(layer);
            let progress = self.layer_cursor.get(&lkey);
            let remaining = self.layer_remaining.get(&lkey).copied();
            let attempt = self.layer_attempts.get(&lkey).copied().unwrap_or(0);
            let lstate = transitions::layer_state_for_job(&self.state, layer.as_str(), progress);
            layers.push(LayerStatus {
                layer: layer.as_str().to_string(),
                state: lstate,
                attempt,
                remaining,
            });
        }

        ErasureStatus {
            id: self.id,
            state: self.state.clone(),
            reached: self.guarantee_reached,
            layers,
            exceptions: self.exceptions.clone(),
            requested_at: self.requested_at,
            gated_at: self.gated_at,
            sealed_at: self.sealed_at,
        }
    }

    fn to_job_view(&self) -> JobView {
        let mut layers_done = Vec::new();
        for layer in &self.expected_layers {
            if let Some(p) = self.layer_cursor.get(&layer_map_key(layer)) {
                if p.cursor.is_none() {
                    layers_done.push(layer.clone());
                }
            }
        }
        JobView {
            id: self.id,
            state: self.state.clone(),
            scope: Arc::clone(&self.plan),
            layers_done,
            attempt: self.attempt,
        }
    }
}

pub(crate) struct KernelState {
    pub jobs: BTreeMap<ErasureId, Job>,
    pub completed_summaries: BTreeMap<ErasureId, ErasureStatus>,
    pub journal: Journal,
}

struct BootParts {
    cfg: StoreErasureConfig,
    health: Arc<crate::health::HealthState>,
    clock: Arc<parking_lot::RwLock<Arc<dyn contextra_ports::Clock>>>,
    gate: Arc<StoreGate>,
    pending: Arc<PendingDelete>,
    holds: HoldStore,
    hold_coord: Arc<HoldCoordinator>,
}

impl KernelState {
    fn rebuild_collapse_map(&self) -> Arc<CollapseMap> {
        let mut merged = CollapseMap::new();
        for job in self.jobs.values() {
            for (k, seq) in &job.collapse {
                merged
                    .entry(k.clone())
                    .and_modify(|s| {
                        if *seq > *s {
                            *s = *seq;
                        }
                    })
                    .or_insert(*seq);
            }
        }
        Arc::new(merged)
    }
}

/// Zentraler Erasure-Kernel des `contextra-store` (Ring 1).
///
/// Implementiert [`ErasureKernel`].
pub struct StoreErasureKernel {
    cfg: StoreErasureConfig,
    health: Arc<crate::health::HealthState>,
    clock: Arc<parking_lot::RwLock<Arc<dyn contextra_ports::Clock>>>,
    deps: OnceLock<StoreDeps>,
    gate: Arc<StoreGate>,
    pending: Arc<PendingDelete>,
    holds: Arc<tokio::sync::Mutex<HoldStore>>,
    hold_coord: Arc<HoldCoordinator>,
    /// `holds.bin` ist unlesbar: Dann ist kein Hold-Stand bekannt (`D-231`).
    holds_unreadable: bool,
    state: Arc<crate::locking::lock_order::OrderedMutex<KernelState>>,
    /// Synchroner Snapshot für `open_jobs()` und `status()` ohne `.await` auf Rang 150.
    status_cache: Arc<parking_lot::RwLock<BTreeMap<ErasureId, ErasureStatus>>>,
    open_views_cache: Arc<parking_lot::RwLock<Vec<JobView>>>,
    sealed_flags_cache: Arc<parking_lot::RwLock<BTreeMap<ErasureId, Arc<AtomicBool>>>>,
    global_collapse: Arc<parking_lot::RwLock<Arc<CollapseMap>>>,
    /// Monotone Zeit der letzten Sichtung je Quarantäne-Datei; das Alter selbst liegt
    /// dauerhaft in [`quarantine::LEDGER_FILE`].
    quarantine_first_seen: parking_lot::Mutex<BTreeMap<PathBuf, u64>>,
}

impl StoreErasureKernel {
    /// B-502 (`D-197`): Lehnt Löschaufträge ab, die den Manifestschlüssel einer aktiven Quelle
    /// entfernen würden, da das Dokument danach dauerhaft unbeschreibbar wäre.
    async fn ensure_no_active_manifest_in_scope(
        &self,
        plan: &ResolvedScope,
    ) -> Result<(), ErasureError> {
        let Some(deps) = self.deps.get() else {
            return Ok(());
        };
        for (pattern, verdict) in plan.keys.rules() {
            if *verdict != contextra_ports::erasure::Verdict::In {
                continue;
            }
            let contextra_ports::erasure::KeyPattern::Exact(raw) = pattern else {
                continue;
            };
            let Some((tenant, col, doc_key)) = crate::record::decode_manifest_key(raw) else {
                continue;
            };
            let info = deps
                .pipeline
                .source_info(tenant, col, doc_key)
                .await
                .map_err(|e| ErasureError::Io(e.to_string()))?;
            if matches!(
                info,
                Some(ref rec) if rec.state == crate::catalog::state::SourceState::Active
            ) {
                return Err(ErasureError::InvalidTarget(
                    "cannot erase manifest key of an active source",
                ));
            }
        }
        Ok(())
    }

    /// A-4: idempotenter Übergang nach `Purging`, extrahiert aus `purge_store`.
    /// Liefert Scope und Versuchszähler aus derselben Sperre zurück.
    pub(crate) async fn begin_purge_inner(
        &self,
        id: ErasureId,
    ) -> Result<(Arc<ResolvedScope>, u32), ErasureError> {
        let mut batch = self.begin_purge_batch(std::slice::from_ref(&id)).await?;
        batch
            .pop()
            .map(|(_, scope, attempt)| (scope, attempt))
            .ok_or(ErasureError::NotFound)
    }

    /// Dedupliziert Auftrags-IDs unter Beibehaltung der ersten Vorkommensreihenfolge.
    fn dedup_erasure_ids(ids: &[ErasureId]) -> Vec<ErasureId> {
        let mut unique_ids = Vec::with_capacity(ids.len());
        let mut seen = std::collections::BTreeSet::new();
        for &id in ids {
            if seen.insert(id) {
                unique_ids.push(id);
            }
        }
        unique_ids
    }

    /// `AP4`: Ermittelt ehemals als `Restricted` gesperrte Dokumente, die inzwischen ohne aktiven
    /// Legal Hold sind (`ReadyToPurge`), damit `DiscardRule::MayDrop` sie physisch bereinigen darf.
    /// Aktive Holds bleiben geschützt im Gate.
    async fn collect_unheld_restricted_gates(
        &self,
    ) -> Result<(Vec<[u8; 32]>, Vec<ErasureId>), ErasureError> {
        let snap = self
            .gate
            .snapshot()
            .map_err(|e| ErasureError::Io(e.to_string()))?;
        if snap.restricted_doc_hashes.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let holds = self.holds.lock().await;
        let mut unheld = Vec::new();
        let mut drop_ids = Vec::new();
        for hash in &snap.restricted_doc_hashes {
            if holds.get_doc(hash).is_none() {
                unheld.push(*hash);
                drop_ids.push(synthetic_hold_gate_id(hash));
            }
        }
        Ok((unheld, drop_ids))
    }

    /// Validiert alle Batch-Kandidaten unter gehaltener Kernel-Sperre und sammelt fehlende
    /// `PurgeStart`-Journal-Einträge.
    fn collect_purge_batch_starts(
        ks: &KernelState,
        unique_ids: &[ErasureId],
        now: u64,
    ) -> Result<PurgeBatchPlan, ErasureError> {
        let mut results = Vec::with_capacity(unique_ids.len());
        let mut to_start: Vec<(ErasureId, JournalRecord)> = Vec::new();

        for &id in unique_ids {
            let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
            if !job.revoke_targets.is_empty() && !job.keys_destroyed {
                return Err(ErasureError::InvalidTransition);
            }
            if job.holds > 0 {
                return Err(ErasureError::InvalidTransition);
            }
            if !transitions::is_valid_begin_purge_state(&job.state) || job.gated_seq.is_none() {
                return Err(ErasureError::InvalidTransition);
            }
            let resume_transition = !matches!(&job.state, ErasureState::Purging);
            if !job.purge_started || resume_transition {
                transitions::check_transition(&job.state, &ErasureState::Purging)?;
                to_start.push((id, JournalRecord::PurgeStart { id, ts: now }));
            }
            results.push((id, Arc::clone(&job.plan), job.attempt));
        }

        Ok(PurgeBatchPlan { results, to_start })
    }

    /// Prüft die Batch-Kandidaten vor dem optionalen WAL-Schnitt auf Fail-Closed-Guards.
    fn inspect_purge_batch_preflight(
        ks: &KernelState,
        unique_ids: &[ErasureId],
    ) -> Result<PurgeBatchPreflight, ErasureError> {
        if ks.journal.is_poisoned() {
            return Err(ErasureError::JournalPoisoned);
        }
        let mut any_first_start = false;
        let mut hold_checks = Vec::with_capacity(unique_ids.len());
        for &id in unique_ids {
            let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
            // Fail-Closed-Guard: Ein Auftrag mit Widerrufsplan darf niemals an `destroy_keys`
            // vorbei in `Purging` übergehen (`B-573`, `L-7`).
            if !job.revoke_targets.is_empty() && !job.keys_destroyed {
                return Err(ErasureError::InvalidTransition);
            }
            if job.holds > 0 {
                return Err(ErasureError::InvalidTransition);
            }
            if job.gated_seq.is_some() && !job.purge_started {
                any_first_start = true;
            }
            hold_checks.push((job.revoke_targets.clone(), Arc::clone(&job.plan)));
        }
        Ok(PurgeBatchPreflight {
            first_start: any_first_start,
            hold_checks,
        })
    }

    /// Übernimmt durabel protokollierte `PurgeStart`-Einträge in den Live-Zustand und installiert
    /// sie in genau einem `GateSnapshot`-Wechsel.
    fn apply_purge_batch_starts(
        &self,
        ks: &mut KernelState,
        to_start: Vec<(ErasureId, JournalRecord)>,
        clear_hashes: &[[u8; 32]],
        drop_hold_gates: &[ErasureId],
    ) -> Result<(), ErasureError> {
        let mut upserted_gates = Vec::with_capacity(to_start.len());
        for (id, rec) in to_start {
            if let Some(job_mut) = ks.jobs.get_mut(&id) {
                job_mut.purge_started = true;
                job_mut.transition_to(ErasureState::Purging)?;
                job_mut.raw_records.push(rec);
                upserted_gates.push(job_mut.to_job_gate());
            }
        }
        self.gate
            .install_snapshot(|s, ep| {
                s.with_upserted_jobs(ep, upserted_gates.clone(), clear_hashes, drop_hold_gates)
            })
            .map_err(|e| ErasureError::Io(e.to_string()))?;
        self.refresh_caches(ks);
        Ok(())
    }

    /// `B-590a`: Schaltet mehrere bereite Löschaufträge atomar nach `Purging` um.
    ///
    /// - Prüft jeden Auftrag vorab gegen `revoke_targets`/`keys_destroyed` (Fail-Closed `B-573`/`L-7`)
    ///   sowie gegen aktive `LegalHold`s (`AP4`).
    /// - Führt `erase_wal_cut` genau einmal aus, falls irgendein Auftrag `first_start` ist (`B-585`).
    /// - Schreibt alle fehlenden `JournalRecord::PurgeStart`-Einträge atomar in einem `append_batch`.
    /// - Schaltet alle betroffenen Jobs in genau einem `GateSnapshot`-Wechsel auf `GatePhase::Erased`.
    pub(crate) async fn begin_purge_batch(
        &self,
        ids: &[ErasureId],
    ) -> Result<Vec<(ErasureId, Arc<ResolvedScope>, u32)>, ErasureError> {
        let unique_ids = Self::dedup_erasure_ids(ids);
        if unique_ids.is_empty() {
            return Ok(Vec::new());
        }

        // Phase 1: Fail-Closed-Vorprüfung und Feststellung, ob ein WAL-Schnitt nötig ist.
        // Vor `PurgeStart` steht alles bis zum Gate in den SSTables und hinter dem WAL-Schnitt
        // (`B-585`). Ab dann darf die Bereinigung Katalogzeilen entfernen und das Öffnen sie
        // verwerfen; stünde das Ausblenden nur im WAL, träfe der Replay auf eine unbekannte
        // Quelle. Ohne `state`-Sperre, der Schnitt nimmt eigene.
        let PurgeBatchPreflight {
            first_start,
            hold_checks,
        } = {
            let ks = self.state.lock().await;
            Self::inspect_purge_batch_preflight(&ks, &unique_ids)?
        };

        // `AP4`: Keinen Auftrag starten, dessen Ziele oder Scope unter einem aktiven Legal Hold
        // stehen — ein dritter gehaltener Schlüssel außerhalb der Scopes bleibt unberührt.
        for (revoke_targets, plan) in &hold_checks {
            if !self
                .active_holds_blocking_job(revoke_targets, plan)
                .await
                .is_empty()
            {
                return Err(ErasureError::InvalidTransition);
            }
        }

        if first_start {
            let filter = build_filter(&self.gate, &self.collapse_snapshot());
            erase_wal_cut(self.deps_ref()?, &self.gate, &filter, None, &self.pending).await?;
        }

        let (clear_hashes, drop_hold_gates) = self.collect_unheld_restricted_gates().await?;

        let mut ks = self.state.lock().await;
        if ks.journal.is_poisoned() {
            return Err(ErasureError::JournalPoisoned);
        }

        let now = self.clock.read().now_unix_nanos();
        let PurgeBatchPlan { results, to_start } =
            Self::collect_purge_batch_starts(&ks, &unique_ids, now)?;

        if !to_start.is_empty() {
            let records: Vec<JournalRecord> = to_start.iter().map(|(_, rec)| rec.clone()).collect();
            if let Err(e) = ks.journal.append_batch(&records).await {
                self.health.poison_journal();
                return Err(e);
            }
            self.apply_purge_batch_starts(&mut ks, to_start, &clear_hashes, &drop_hold_gates)?;
        }

        Ok(results)
    }
    /// Öffnet den Erasure-Kernel im Klartext-Journal-Modus (`v1`), validiert das Journal
    /// und rekonstruiert aktive Gates (§5.4).
    ///
    /// Delegiert an [`Self::open_early_with_key`] mit `key_manager = None`.
    #[cfg(test)]
    pub(crate) async fn open_early(
        cfg: StoreErasureConfig,
        data_dir: PathBuf,
        io: crate::io_seam::StoreIo,
        health: Arc<crate::health::HealthState>,
        clock: Arc<parking_lot::RwLock<Arc<dyn contextra_ports::Clock>>>,
    ) -> Result<(Self, BootReport, Vec<PathBuf>), ErasureError> {
        Self::open_early_with_key(cfg, data_dir, io, health, clock, None).await
    }

    fn build_fail_closed_kernel(
        parts: BootParts,
        holds_unreadable: bool,
        journal: Journal,
    ) -> (Self, BootReport, Vec<PathBuf>) {
        // I-7: Unlesbare oder unzulässige Journal-Historie oder korrupte holds.bin fail-closed behandeln.
        journal.poison();
        parts.gate.set_fail_closed();
        parts.health.poison_journal();
        let ks = KernelState {
            jobs: BTreeMap::new(),
            completed_summaries: BTreeMap::new(),
            journal,
        };
        let kernel = Self {
            cfg: parts.cfg,
            health: parts.health,
            clock: parts.clock,
            deps: OnceLock::new(),
            gate: parts.gate,
            pending: parts.pending,
            holds: Arc::new(tokio::sync::Mutex::new(parts.holds)),
            hold_coord: parts.hold_coord,
            holds_unreadable,
            state: Arc::new(crate::locking::lock_order::OrderedMutex::new(
                crate::locking::lock_order::RANK_ERASURE_KERNEL,
                ks,
            )),
            status_cache: Arc::new(parking_lot::RwLock::new(BTreeMap::new())),
            open_views_cache: Arc::new(parking_lot::RwLock::new(Vec::new())),
            sealed_flags_cache: Arc::new(parking_lot::RwLock::new(BTreeMap::new())),
            global_collapse: Arc::new(parking_lot::RwLock::new(Arc::new(CollapseMap::new()))),
            quarantine_first_seen: parking_lot::Mutex::new(BTreeMap::new()),
        };
        let report = BootReport {
            fail_closed: true,
            jobs_open: 0,
            torn_tail_truncated: false,
            pending_deleted: 0,
            orphans: Vec::new(),
        };
        (kernel, report, Vec::new())
    }

    /// Baut die Gate-Einträge aktiver Aufträge sowie persistierter Legal Holds (`AP4`).
    fn build_boot_gate_jobs(
        jobs: &BTreeMap<ErasureId, Job>,
        holds_store: &HoldStore,
        hold_coord: &HoldCoordinator,
    ) -> (Vec<Arc<JobGate>>, std::collections::BTreeSet<[u8; 32]>) {
        let mut gate_jobs = Vec::new();
        for job in jobs.values() {
            if job.state.gate_active() && !job.state.is_terminal() {
                gate_jobs.push(Arc::new(job.to_job_gate()));
            }
        }

        // `AP4`: Persistierte Legal Holds in `HoldCoordinator` und `StoreGate` hydrieren,
        // damit ein Neustart weder gehaltene Dokumente vergisst noch `Restricted` öffnet.
        let mut restricted_doc_hashes = std::collections::BTreeSet::new();
        let mut existing_gate_ids: std::collections::BTreeSet<ErasureId> =
            gate_jobs.iter().map(|j| j.id).collect();
        for doc in holds_store.docs().values() {
            let hold_ids: std::collections::BTreeSet<String> = doc.holds.keys().cloned().collect();
            if let Err(err) = hold_coord.restore_held_with_erasure(
                doc.doc_key_hash.to_vec(),
                hold_ids,
                doc.restricted,
                doc.erasure_id,
            ) {
                tracing::error!(
                    error = %err,
                    "INV-LOCK-1: restore_held_with_erasure beim Boot fehlgeschlagen"
                );
            }
            if !doc.restricted {
                continue;
            }
            restricted_doc_hashes.insert(doc.doc_key_hash);
            let gate_id = doc
                .erasure_id
                .unwrap_or_else(|| synthetic_hold_gate_id(&doc.doc_key_hash));
            if !existing_gate_ids.insert(gate_id) {
                continue;
            }
            let rules = std::iter::once(doc.doc_key_hash.to_vec())
                .chain(doc.restricted_keys.iter().cloned())
                .map(|key| {
                    (
                        contextra_ports::erasure::KeyPattern::Exact(key),
                        contextra_ports::erasure::Verdict::In,
                    )
                })
                .collect();
            match contextra_ports::erasure::KeyScope::new(rules) {
                Ok(scope) => {
                    gate_jobs.push(Arc::new(JobGate {
                        id: gate_id,
                        scope: Arc::new(scope),
                        docs: Vec::new(),
                        up_to: crate::gate::UNBOUNDED_GATE_SEQ,
                        phase: GatePhase::Restricted,
                        reinsert_after_sealed: false,
                        sealed: false,
                    }));
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Konnte Restricted-Gate-Scope beim Boot nicht bauen");
                }
            }
        }
        (gate_jobs, restricted_doc_hashes)
    }

    /// Rekonstruiert den Zustandsautomaten aus den Journal-Records (§5.4.3).
    ///
    /// Aufträge im Zustand `Requested` werden verworfen: Ohne Plan kennt der Auftrag keinen
    /// Schlüssel und `accept` hat ihn nie bestätigt, sodass er nie enden könnte.
    fn replay_boot_jobs(records: &[JournalRecord]) -> (BTreeMap<ErasureId, Job>, bool) {
        let mut jobs: BTreeMap<ErasureId, Job> = BTreeMap::new();
        let mut invalid_state_history = false;
        for rec in records {
            if replay::apply_record_to_jobs(&mut jobs, rec).is_err() {
                invalid_state_history = true;
                break;
            }
        }
        jobs.retain(|_, j| !matches!(j.state, ErasureState::Requested));
        (jobs, invalid_state_history)
    }

    /// Baut einen laufenden Kernel inkl. initialer Caches aus rekonstruierten Aufträgen auf.
    fn build_live_kernel(
        parts: BootParts,
        jobs: BTreeMap<ErasureId, Job>,
        journal: Journal,
    ) -> (Self, u32) {
        let jobs_open = u32::try_from(jobs.values().filter(|j| !j.state.is_terminal()).count())
            .unwrap_or(u32::MAX);
        let ks = KernelState {
            jobs,
            completed_summaries: BTreeMap::new(),
            journal,
        };
        let collapse_arc = ks.rebuild_collapse_map();
        let status_map: BTreeMap<ErasureId, ErasureStatus> =
            ks.jobs.iter().map(|(id, j)| (*id, j.to_status())).collect();
        let open_views: Vec<JobView> = ks
            .jobs
            .values()
            .filter(|j| !j.state.is_terminal())
            .map(Job::to_job_view)
            .collect();
        let sealed_flags: BTreeMap<ErasureId, Arc<AtomicBool>> = ks
            .jobs
            .iter()
            .map(|(id, j)| (*id, Arc::clone(&j.sealed_flag)))
            .collect();

        let kernel = Self {
            cfg: parts.cfg,
            health: parts.health,
            clock: parts.clock,
            deps: OnceLock::new(),
            gate: parts.gate,
            pending: parts.pending,
            holds: Arc::new(tokio::sync::Mutex::new(parts.holds)),
            hold_coord: parts.hold_coord,
            holds_unreadable: false,
            state: Arc::new(crate::locking::lock_order::OrderedMutex::new(
                crate::locking::lock_order::RANK_ERASURE_KERNEL,
                ks,
            )),
            status_cache: Arc::new(parking_lot::RwLock::new(status_map)),
            open_views_cache: Arc::new(parking_lot::RwLock::new(open_views)),
            sealed_flags_cache: Arc::new(parking_lot::RwLock::new(sealed_flags)),
            global_collapse: Arc::new(parking_lot::RwLock::new(collapse_arc)),
            quarantine_first_seen: parking_lot::Mutex::new(BTreeMap::new()),
        };
        (kernel, jobs_open)
    }

    /// Öffnet den Erasure-Kernel optional mit Store-DEK (`v2`-Journal, `AP3-6`), validiert das
    /// Journal und rekonstruiert aktive Gates (§5.4).
    ///
    /// # Fehler
    /// Liefert [`ErasureError::Io`] bei Basis-Verzeichnisfehlern.
    /// Bei korruptem Journal oder fehlendem/falschem Schlüssel startet der Kernel im
    /// Fail-Closed-Modus (`BootReport::fail_closed = true`).
    ///
    /// # Crash
    /// Schneidet unvollständige Tail-Frames ab (CP-13). Löscht keine Dateien: verwaiste Temp-Dateien
    /// gehen als Pfadliste zurück und werden mit [`Self::boot_cleanup`] abgeräumt.
    pub(crate) async fn open_early_with_key(
        cfg: StoreErasureConfig,
        data_dir: PathBuf,
        io: crate::io_seam::StoreIo,
        health: Arc<crate::health::HealthState>,
        clock: Arc<parking_lot::RwLock<Arc<dyn contextra_ports::Clock>>>,
        key_manager: Option<Arc<contextra_crypto::KeyManager>>,
    ) -> Result<(Self, BootReport, Vec<PathBuf>), ErasureError> {
        // Alt-Verzeichnis-Kompatibilität (SPEC §5.5): altes ledger.log protokollieren und ignorieren.
        let legacy_ledger = cfg.dir.join("ledger.log");
        if io.exists(&legacy_ledger).await.unwrap_or(false) {
            tracing::info!(
                path = %legacy_ledger.display(),
                "ignoring legacy erasure ledger.log (D-34 Rev. 6 / SPEC §5.5)"
            );
        }

        let pending = Arc::new(
            PendingDelete::open(
                io.clone(),
                &cfg.dir,
                data_dir.clone(),
                cfg.pending_retry_limit,
            )
            .await?,
        );
        let holds_open =
            HoldStore::open_with_key(io.clone(), cfg.dir.clone(), key_manager.clone()).await?;
        let hold_coord = Arc::new(HoldCoordinator::new());
        // Bewusst über den `run_blocking`-Wrapper statt `open_with_key_sync`: `open_early_with_key`
        // läuft als `async fn` auf einem Tokio-Worker, und das Öffnen führt Verzeichnis-/Sync-I/O aus.
        let j_open = Journal::open_with_key(
            io.clone(),
            cfg.dir.clone(),
            cfg.reserve_bytes,
            cfg.max_plan_bytes,
            key_manager,
        )
        .await?;
        let gate = Arc::new(StoreGate::new());
        let (jobs, invalid_state_history) = Self::replay_boot_jobs(&j_open.records);

        if j_open.corrupt || invalid_state_history || holds_open.corrupt {
            let parts = BootParts {
                cfg,
                health,
                clock,
                gate,
                pending,
                holds: holds_open.store,
                hold_coord,
            };
            return Ok(Self::build_fail_closed_kernel(
                parts,
                holds_open.corrupt,
                j_open.journal,
            ));
        }

        // Hier wird nichts gelöscht: Ohne angehängtes Manifest kennt `drain_pending` keine
        // referenzierten Dateien (B-511). Siehe `boot_cleanup`.
        let temp_paths = collect_temp_file_paths(&data_dir, &j_open.records);
        let (gate_jobs, restricted_doc_hashes) =
            Self::build_boot_gate_jobs(&jobs, &holds_open.store, &hold_coord);
        if !gate_jobs.is_empty() || !restricted_doc_hashes.is_empty() {
            if let Err(err) = gate.install_snapshot(|_old, ep| {
                GateSnapshot::from_jobs_and_restricted(
                    ep,
                    gate_jobs.clone(),
                    restricted_doc_hashes.clone(),
                )
            }) {
                tracing::error!(
                    error = %err,
                    "INV-LOCK-1: initialer Gate-Snapshot beim Boot fehlgeschlagen — fail-closed"
                );
                let parts = BootParts {
                    cfg,
                    health,
                    clock,
                    gate,
                    pending,
                    holds: holds_open.store,
                    hold_coord,
                };
                return Ok(Self::build_fail_closed_kernel(parts, false, j_open.journal));
            }
        }

        let parts = BootParts {
            cfg,
            health,
            clock,
            gate,
            pending,
            holds: holds_open.store,
            hold_coord,
        };
        let (kernel, jobs_open) = Self::build_live_kernel(parts, jobs, j_open.journal);
        let report = BootReport {
            fail_closed: false,
            jobs_open,
            torn_tail_truncated: j_open.torn_tail_truncated,
            pending_deleted: 0,
            orphans: Vec::new(),
        };
        Ok((kernel, report, temp_paths))
    }

    /// Synchroner Kern zu [`Self::boot_cleanup`]: arbeitet `pending-delete.list` und die
    /// übergebenen Temp-Dateien ohne Tokio-Abhängigkeit ab (`D-194` Schritt 1).
    #[expect(
        dead_code,
        reason = "D-194 Schritt 1: Sync-Kern für Schritt 2 (Aufrufer-Migration)"
    )]
    pub(crate) fn boot_cleanup_sync(&self, temp_paths: &[PathBuf]) -> Result<u32, ErasureError> {
        boot_cleanup_with_pending_sync(&self.pending, temp_paths)
    }

    /// Arbeitet `pending-delete.list` und die Temp-Dateien aus `TempFile`-Frames ab
    /// (§5.4.7, CP-15, CP-17, CP-18) und liefert die Zahl der entfernten Dateien.
    ///
    /// Erst nach `attach_manifest` aufrufen: Nur dann bleiben vom Manifest referenzierte
    /// Dateien auch bei einem veralteten Listeneintrag erhalten (B-511).
    pub(crate) async fn boot_cleanup(&self, temp_paths: &[PathBuf]) -> Result<u32, ErasureError> {
        // Beide synchronen I/O-Schritte in einem `spawn_blocking`-Hop bündeln (`M-3d-1`).
        let pending = Arc::clone(&self.pending);
        let temps = temp_paths.to_vec();
        tokio::task::spawn_blocking(move || boot_cleanup_with_pending_sync(&pending, &temps))
            .await
            .map_err(|e| ErasureError::Io(e.to_string()))?
    }

    pub(crate) fn attach_deps(&self, deps: StoreDeps) {
        self.gate.set_store_id(deps.manifest.state().store_id());
        if self.deps.set(deps).is_err() {
            tracing::warn!("erasure kernel store deps already attached");
        }
    }

    pub(crate) fn holds_store(&self) -> &Arc<tokio::sync::Mutex<HoldStore>> {
        &self.holds
    }

    pub(crate) fn hold_coord(&self) -> &Arc<HoldCoordinator> {
        &self.hold_coord
    }

    /// Wie [`Job::reader_blocker`], für den Auftrag `id`.
    pub(crate) async fn pending_reader(&self, id: ErasureId) -> Option<u64> {
        // Ohne angehängte Abhängigkeiten gibt es noch keine Leser.
        let deps = self.deps.get()?;
        crate::locking::lock_order::operation(async move {
            let ks = self.state.lock().await;
            ks.jobs.get(&id)?.reader_blocker(&deps.snapshot_registry)
        })
        .await
    }

    /// Prüft synchron über `open_views_cache`, ob für dieses Dokument bereits ein aktiver
    /// Löschauftrag im Gate oder im Purge läuft (verhindert späte Holds nach `publish_gate`).
    pub(crate) fn has_active_erasure_for_doc(&self, tenant: u32, col: u32, doc_key: &[u8]) -> bool {
        let Ok(dk) = contextra_types::DocKey::try_new(doc_key.to_vec()) else {
            return false;
        };
        let mkey = crate::record::manifest_key(
            contextra_types::TenantId(u64::from(tenant)),
            contextra_types::CatalogColId(col),
            &dk,
        );
        // Die Sicht enthält genau die nicht beendeten Aufträge, auch nur angenommene.
        let views = self.open_views_cache.read();
        views
            .iter()
            .any(|v| crate::erasure::gate::scope_contains(&v.scope.keys, mkey.as_ref()))
    }

    /// Kernel-Sperre, unter der Holds gesetzt, aufgehoben und Aufträge angenommen werden.
    pub(crate) fn state_ref(&self) -> &crate::locking::lock_order::OrderedMutex<KernelState> {
        &self.state
    }

    /// # Fehler
    /// `Storage`, wenn `holds.bin` beim Öffnen unlesbar war.
    pub(crate) fn ensure_holds_readable(&self) -> Result<(), ErasureError> {
        if self.holds_unreadable {
            return Err(ErasureError::Io(
                "erasure/holds.bin ist unlesbar: Hold-Stand unbekannt".into(),
            ));
        }
        Ok(())
    }

    fn collect_hold_store_matches(
        &self,
        holds: &HoldStore,
        targets: &[KeyRevocationTarget],
        plan: &ResolvedScope,
        include_scope_always: bool,
    ) -> std::collections::BTreeSet<String> {
        let store_id = self.deps.get().map(|d| d.manifest.state().store_id());
        let mut matched = std::collections::BTreeSet::new();
        for h in holds.matching_holds_for_key_targets(store_id, targets) {
            matched.insert(h);
        }
        let check_scope = include_scope_always
            || targets
                .iter()
                .any(|t| t.kind == KeyRevocationTarget::KIND_SUBJECT);
        if check_scope {
            for h in holds.matching_holds_for_scope(store_id, plan) {
                matched.insert(h);
            }
        }
        matched
    }

    fn extend_rekeying_hold_matches(
        &self,
        matched: &mut std::collections::BTreeSet<String>,
        targets: &[KeyRevocationTarget],
    ) {
        for t in targets {
            if t.kind == KeyRevocationTarget::KIND_DOCUMENT
                && self.hold_coord.has_active_or_rekeying_prefix16(&t.id_hash)
            {
                matched.insert("active-rekeying".to_string());
            }
        }
    }

    async fn active_holds_blocking_key_targets(
        &self,
        targets: &[KeyRevocationTarget],
        plan: &ResolvedScope,
    ) -> Vec<String> {
        let mut matched = {
            let holds = self.holds.lock().await;
            self.collect_hold_store_matches(&holds, targets, plan, false)
        };
        self.extend_rekeying_hold_matches(&mut matched, targets);
        matched.into_iter().collect()
    }

    async fn active_holds_blocking_job(
        &self,
        targets: &[KeyRevocationTarget],
        plan: &ResolvedScope,
    ) -> Vec<String> {
        let mut matched = {
            let holds = self.holds.lock().await;
            self.collect_hold_store_matches(&holds, targets, plan, true)
        };
        self.extend_rekeying_hold_matches(&mut matched, targets);
        matched.into_iter().collect()
    }

    fn deps_ref(&self) -> Result<&StoreDeps, ErasureError> {
        self.deps
            .get()
            .ok_or_else(|| ErasureError::Io("erasure kernel store deps not yet attached".into()))
    }

    fn collect_boot_gate_records(
        &self,
        ks: &KernelState,
        last_applied_seq: u64,
        now: u64,
    ) -> (Vec<JournalRecord>, Vec<ErasureId>) {
        let mut to_append = Vec::new();
        let mut updated_ids = Vec::new();
        for (id, job) in &ks.jobs {
            if matches!(job.state, ErasureState::Gating) && job.gated_seq.is_none() {
                let next_ep = self.gate.epoch().saturating_add(1);
                to_append.push(JournalRecord::Gated {
                    id: *id,
                    gated_seq: last_applied_seq,
                    epoch: next_ep,
                    ts: now,
                });
                updated_ids.push(*id);
            }
        }
        (to_append, updated_ids)
    }

    fn apply_boot_gate_records(
        &self,
        ks: &mut KernelState,
        updated_ids: &[ErasureId],
        records: &[JournalRecord],
        last_applied_seq: u64,
        now: u64,
    ) -> Result<(), ErasureError> {
        for (idx, id) in updated_ids.iter().enumerate() {
            if let Some(rec) = records.get(idx) {
                if let Some(job) = ks.jobs.get_mut(id) {
                    job.gated_seq = Some(Seq(last_applied_seq));
                    job.gated_at = Some(now);
                    job.transition_to(ErasureState::Gated)?;
                    job.guarantee_reached = Guarantee {
                        gated: true,
                        purged: false,
                        crypto_erased: false,
                    };
                    job.raw_records.push(rec.clone());
                    let jg = job.to_job_gate();
                    self.gate
                        .install_snapshot(|s, ep| s.with_upserted_job(ep, jg.clone()))
                        .map_err(|e| ErasureError::Io(e.to_string()))?;
                }
            }
        }
        self.refresh_caches(ks);
        Ok(())
    }

    /// Nach dem WAL-Replay + Start-Flush: für Aufträge mit `GateIntent` ohne `Gated`
    /// das `Gated{gated_seq = last_applied_seq}` nachtragen (§5.4.6, CP-3/CP-4).
    pub(crate) async fn finalize_boot_gates(
        &self,
        last_applied_seq: u64,
    ) -> Result<(), ErasureError> {
        if self.gate.is_fail_closed() {
            return Ok(());
        }
        let mut ks = self.state.lock().await;
        let now = self.clock.read().now_unix_nanos();
        let (to_append, updated_ids) = self.collect_boot_gate_records(&ks, last_applied_seq, now);

        if !to_append.is_empty() {
            if let Err(e) = ks.journal.append_batch(&to_append).await {
                self.health.poison_journal();
                return Err(e);
            }
            self.apply_boot_gate_records(&mut ks, &updated_ids, &to_append, last_applied_seq, now)?;
        }
        Ok(())
    }

    pub(crate) fn gate_ref(&self) -> &Arc<StoreGate> {
        &self.gate
    }

    pub(crate) fn pending_ref(&self) -> &Arc<PendingDelete> {
        &self.pending
    }

    pub(crate) fn collapse_snapshot(&self) -> Arc<CollapseMap> {
        Arc::clone(&self.global_collapse.read())
    }

    pub(crate) fn global_collapse_handle(&self) -> Arc<parking_lot::RwLock<Arc<CollapseMap>>> {
        Arc::clone(&self.global_collapse)
    }

    fn refresh_caches(&self, ks: &KernelState) {
        let mut status_map = self.status_cache.write();
        *status_map = ks.completed_summaries.clone();
        for (id, job) in &ks.jobs {
            status_map.insert(*id, job.to_status());
        }
        let views: Vec<JobView> = ks
            .jobs
            .values()
            .filter(|j| !j.state.is_terminal())
            .map(Job::to_job_view)
            .collect();
        *self.open_views_cache.write() = views;
        let flags: BTreeMap<ErasureId, Arc<AtomicBool>> = ks
            .jobs
            .iter()
            .map(|(id, j)| (*id, Arc::clone(&j.sealed_flag)))
            .collect();
        *self.sealed_flags_cache.write() = flags;
    }

    fn default_expected_layers() -> Vec<WitnessLayer> {
        vec![
            WitnessLayer::LsmMemtable,
            WitnessLayer::SsTableAllLevels,
            WitnessLayer::WalAllSegments,
            WitnessLayer::VectorSegments,
            WitnessLayer::TextSegments,
        ]
    }

    /// Führt unter gehaltenem `rewrite_gate` alle Vorprüfungen vor dem Schreiben des Siegels aus:
    /// ausstehende Löschungen, Zeugenauswertung, Quarantäne-Bereinigung, Inventur sowie
    /// Hardlink- und Snapshot-Ausnahmen.
    async fn run_seal_preflight_checks(
        &self,
        deps: &StoreDeps,
        input: &SealInput,
        w: &[LayerWitness],
        active_hold_ids: &[String],
    ) -> Result<(seal::WitnessEvaluation, u32, bool), ErasureError> {
        // Ausstehende Dateilöschungen können Nutzdaten außerhalb jeder Scanner-Sicht
        // tragen (alte Segmente/SSTables nach dem Manifest-Wechsel): nie `Sealed`, solange
        // die Liste nicht leer ist (WPS-06). Ein Versuch, sie abzuarbeiten, geht voraus.
        // `snapshot_entries_sync` liest nur das In-Memory-Set; `has_outstanding` bleibt async,
        // bis `pending_delete.rs` seine Hülle im Folgeschritt entfernt.
        if self.pending.has_outstanding().await? {
            self.pending.drain_pending().await?;
            let outstanding_files = self.pending.snapshot_entries_sync()?.len();
            if outstanding_files > 0 {
                return Err(ErasureError::PendingUnlink { outstanding_files });
            }
        }

        let mut eval = evaluate_witnesses(input, w, active_hold_ids);

        // D-91: Quarantäne-Dateien, die Daten des Scopes tragen können, entsorgt die
        // ausdrückliche Löschung selbst; sie wartet nicht auf den Fristablauf.
        // B-55c: Uhr-Guard vor dem blockierenden Verzeichnis-I/O sofort freigeben.
        let clk = Arc::clone(&*self.clock.read());
        let unexpired = scan_and_prune_quarantine(
            &deps.io,
            &deps.data_dir,
            deps.quarantine_retention,
            clk.as_ref(),
            &self.quarantine_first_seen,
            Some(&self.pending),
        )?;
        quarantine::dispose_for_purge_sync(deps, &input.plan.keys, &unexpired, &self.pending)?;
        // `B-571`: Keine unbekannte oder unreferenzierte Datei beim Siegel.
        // `flush_mutex` hält parallele Flushes fern; Verdichtung und Segment-Merge sperrt
        // der Aufrufer über `rewrite_gate` (`B-595`).
        if input.gated_seq.is_some() {
            let _flush_lock = deps.flush_mutex.lock().await;
            let mut files = deps.manifest.state().file_names();
            files.extend(deps.sstables.read().await.iter().filter_map(|s| {
                s.file_path()
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
            }));
            files.extend(
                deps.staged_ssts
                    .lock()
                    .iter()
                    .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned)),
            );
            let min_replay_seg_id = deps.wal_anchor.lock().0;
            inventory::verify_sync(deps, files, min_replay_seg_id)?;
        }
        // `D-222` Nr. 6: Weitere Namen entfernter Dateien liegen außerhalb unseres Zugriffs.
        let hardlinked = self.pending.hardlinked_removals();
        if hardlinked > 0 {
            eval.exceptions
                .push(ErasureException::ExternalHardlink { files: hardlinked });
        }
        let mut has_overlapping_snapshot = false;
        if let Some(gs) = input.gated_seq {
            if let Some(min_seq) = deps
                .snapshot_registry
                .min_older_than(input.reader_mark, gs.0)
            {
                has_overlapping_snapshot = true;
                eval.exceptions
                    .push(ErasureException::OverlappingSnapshotPinned { min_seq });
            }
        }
        Ok((eval, hardlinked, has_overlapping_snapshot))
    }

    /// Übernimmt ein bereits durabel ins Journal geschriebenes Siegel in den Live-Zustand und
    /// aktualisiert den Gate-Snapshot.
    fn apply_seal_to_job(
        &self,
        ks: &mut KernelState,
        id: ErasureId,
        input: &SealInput,
        meta: SealCommitMeta,
        eval: &seal::WitnessEvaluation,
        records: Vec<JournalRecord>,
    ) -> Result<(), ErasureError> {
        if let Some(job_mut) = ks.jobs.get_mut(&id) {
            // Das Journal schreibt bei Purging `Verified` gefolgt von `Sealed`. Replay wendet
            // beide Übergänge an (Purging -> Verifying -> Sealed). Der Live-Pfad muss denselben
            // Zustandspfad gehen, sonst lehnt er die Versiegelung ab, die das Journal bereits
            // bestätigt hat (Live/Replay-Divergenz, siehe `erasure_kernel_e2e`).
            if matches!(input.current_state, ErasureState::Purging) {
                job_mut.transition_to(ErasureState::Verifying)?;
            }
            job_mut.witness_root = Some(meta.layers_root);
            if meta.guarantee.purged {
                job_mut.transition_to(ErasureState::Sealed)?;
                job_mut.sealed_at = Some(meta.now);
                job_mut.sealed_flag.store(true, Ordering::Release);
            }
            job_mut.guarantee_reached = meta.guarantee;
            job_mut.exceptions = eval.exceptions.clone();
            job_mut.layer_remaining = eval.remaining_map.clone();
            job_mut.raw_records.extend(records);
            let jg = job_mut.to_job_gate();
            self.gate
                .install_snapshot(|s, ep| s.with_upserted_job(ep, jg.clone()))
                .map_err(|e| ErasureError::Io(e.to_string()))?;
        }
        Ok(())
    }
}

/// Ergebnis der Vorprüfung vor dem optionalen WAL-Schnitt in `begin_purge_batch`.
struct PurgeBatchPreflight {
    first_start: bool,
    hold_checks: Vec<(Vec<KeyRevocationTarget>, Arc<ResolvedScope>)>,
}

/// Ergebnis der Batch-Validierung vor dem Schreiben von `PurgeStart`.
struct PurgeBatchPlan {
    results: Vec<(ErasureId, Arc<ResolvedScope>, u32)>,
    to_start: Vec<(ErasureId, JournalRecord)>,
}

/// Gebündelte Siegel-Metadaten für die Übernahme in den Live-Zustand.
struct SealCommitMeta {
    layers_root: [u8; 32],
    guarantee: Guarantee,
    now: u64,
}

/// Arbeitet `pending-delete.list` und die übergebenen Temp-Dateien synchron ab.
fn boot_cleanup_with_pending_sync(
    pending: &PendingDelete,
    temp_paths: &[PathBuf],
) -> Result<u32, ErasureError> {
    let mut deleted = pending.drain_pending_sync()?;
    if !temp_paths.is_empty() {
        deleted = deleted.saturating_add(pending.remove_after_commit_sync(temp_paths)?);
    }
    Ok(deleted)
}

/// Ergebnis der synchronen Vorbereitung von `accept_with_keys`.
enum AcceptPrep {
    Existing(AcceptReceipt),
    Ready {
        batch: Vec<JournalRecord>,
        expected_layers: Vec<WitnessLayer>,
        now: u64,
    },
}

/// Validiert Idempotenz, Auftragslimit, Plan-Größe und Speicherplatz für `accept_with_keys`.
fn prepare_accept_job(
    ks: &KernelState,
    cfg: &StoreErasureConfig,
    req: &EraseRequest,
    plan: &ResolvedScope,
    norm_targets: &[KeyRevocationTarget],
    now: u64,
) -> Result<AcceptPrep, ErasureError> {
    // (1) Idempotenzprüfung
    if let Some(existing) = ks.jobs.get(&req.id) {
        if existing.plan.plan_hash == plan.plan_hash && existing.revoke_targets == norm_targets {
            return Ok(AcceptPrep::Existing(AcceptReceipt {
                id: req.id,
                existing: true,
            }));
        }
        return Err(ErasureError::IdempotencyConflict);
    }

    // (2) max_open_jobs: auch unbestätigte Pläne belegen einen Platz, sonst wächst das
    // Journal unbegrenzt, solange die Folgeschritte scheitern (`B-564`).
    if ks.jobs.len() >= cfg.max_open_jobs as usize {
        return Err(ErasureError::Busy {
            active: u32::try_from(ks.jobs.len()).unwrap_or(u32::MAX),
        });
    }

    // (3) Plan-Größe prüfen und Journal-Batch aufbauen
    let (batch, expected_layers) =
        build_accept_batch(req, plan, norm_targets, cfg.max_plan_bytes, now)?;

    let mut est_bytes = 0u64;
    for rec in &batch {
        est_bytes = est_bytes.saturating_add(ks.journal.estimate_frame_len(rec)? as u64);
    }

    // (4) Platzbedarf prüfen
    let needed = est_bytes.saturating_add(cfg.reserve_bytes);
    if !ks.journal.has_space_for(needed) {
        return Err(ErasureError::InsufficientSpace {
            needed,
            available: 0,
        });
    }

    Ok(AcceptPrep::Ready {
        batch,
        expected_layers,
        now,
    })
}

/// Übernimmt einen durabel ins Journal geschriebenen Auftrag in den Live-Zustand.
fn commit_accept_job(
    ks: &mut KernelState,
    req: &EraseRequest,
    plan: &ResolvedScope,
    norm_targets: Vec<KeyRevocationTarget>,
    expected_layers: Vec<WitnessLayer>,
    batch: Vec<JournalRecord>,
    now: u64,
) -> Result<AcceptReceipt, ErasureError> {
    let mut job = Job::new_requested(
        req.id,
        Arc::new(plan.clone()),
        req.policy.clone(),
        expected_layers,
        now,
        norm_targets,
        batch,
    );
    job.transition_to(ErasureState::Planned)?;
    ks.jobs.insert(req.id, job);
    Ok(AcceptReceipt {
        id: req.id,
        existing: false,
    })
}

/// Baut den `LayerProgress`-Journal-Eintrag nach Prüfung von Zustand und Journal-Integrität.
fn prepare_record_layer(
    ks: &KernelState,
    id: ErasureId,
    layer: &WitnessLayer,
    p: &LayerProgress,
) -> Result<JournalRecord, ErasureError> {
    if ks.journal.is_poisoned() {
        return Err(ErasureError::JournalPoisoned);
    }
    let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
    if !matches!(&job.state, ErasureState::Purging) {
        return Err(ErasureError::InvalidTransition);
    }
    let attempt = job
        .layer_attempts
        .get(&layer_map_key(layer))
        .copied()
        .unwrap_or(0);
    let cursor_bytes = p
        .cursor
        .as_ref()
        .map_or_else(Vec::new, |c| c.as_bytes().to_vec());
    Ok(JournalRecord::LayerProgress {
        id,
        layer: layer.clone(),
        cursor: cursor_bytes,
        units_done: p.units_done,
        bytes_freed: p.bytes_freed,
        attempt,
    })
}

/// Prüft die Freigabebedingungen (§6.5, I-9) und baut `CompletedV2`.
fn prepare_complete_record(
    ks: &KernelState,
    deps: &StoreDeps,
    id: ErasureId,
    now: u64,
) -> Result<(JournalRecord, u64), ErasureError> {
    if ks.journal.is_poisoned() {
        return Err(ErasureError::JournalPoisoned);
    }
    let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
    if !matches!(job.state, ErasureState::Sealed) {
        return Err(ErasureError::InvalidTransition);
    }

    // 1. Alle erwarteten Layer remaining == 0
    for layer in &job.expected_layers {
        match job.layer_remaining.get(&layer_map_key(layer)) {
            Some(0) => {}
            _ => return Err(ErasureError::InvalidTransition),
        }
    }
    // 2. Kein LegalHold
    if job.holds > 0
        || job
            .exceptions
            .iter()
            .any(|e| matches!(e, ErasureException::LegalHold { .. }))
    {
        return Err(ErasureError::InvalidTransition);
    }
    // 3. Snapshot-Freigabe: dieselbe Bedingung wie beim Siegel (`D-224`).
    if job.reader_blocker(&deps.snapshot_registry).is_some() {
        return Err(ErasureError::InvalidTransition);
    }

    let gated_seq = job.gated_seq.map_or(0, |s| s.0);
    let purged_seq = deps.pipeline.visible_seq_u64().max(gated_seq);
    Ok((
        JournalRecord::CompletedV2 {
            id,
            ts: now,
            purged_seq,
        },
        purged_seq,
    ))
}

/// Berechnet den nächsten Fehlerzustand und die zu schreibenden Journal-Einträge.
fn prepare_fail_records(
    ks: &KernelState,
    id: ErasureId,
    layer: Option<&WitnessLayer>,
    kind: LayerErrorKind,
) -> Result<(u32, ErasureState, ErasureState, Vec<JournalRecord>), ErasureError> {
    if ks.journal.is_poisoned() {
        return Err(ErasureError::JournalPoisoned);
    }
    let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
    if job.state.is_terminal() {
        return Err(ErasureError::InvalidTransition);
    }

    let next_attempt = job.attempt.saturating_add(1);
    let (failed_state, new_state) =
        transitions::next_state_on_fail(&job.state, layer, next_attempt)?;

    let failed_rec = JournalRecord::Failed {
        id,
        layer: layer.cloned(),
        kind,
        attempt: next_attempt,
    };
    let mut records = vec![failed_rec];
    if let (true, Some(l)) = (next_attempt >= 10, layer) {
        records.push(JournalRecord::Quarantined {
            id,
            layer: l.clone(),
        });
    }
    Ok((next_attempt, failed_state, new_state, records))
}

/// Übernimmt einen durabel protokollierten Fehlerübergang in den Live-Zustand.
fn apply_fail_to_job(
    ks: &mut KernelState,
    id: ErasureId,
    layer: Option<&WitnessLayer>,
    next_attempt: u32,
    failed_state: ErasureState,
    new_state: &ErasureState,
    records: Vec<JournalRecord>,
) -> Result<(), ErasureError> {
    if let Some(job_mut) = ks.jobs.get_mut(&id) {
        job_mut.attempt = next_attempt;
        job_mut.transition_to(failed_state)?;
        if matches!(new_state, ErasureState::Quarantined { .. }) {
            job_mut.transition_to(new_state.clone())?;
        }
        if let Some(l) = layer {
            job_mut
                .layer_attempts
                .insert(layer_map_key(l), next_attempt);
        }
        job_mut.raw_records.extend(records);
    }
    Ok(())
}

/// Sammelt alle beendeten Aufträge aus dem aktuellen `KernelState`.
fn collect_completed_plans(ks: &KernelState) -> Vec<CompletedErasure> {
    ks.jobs
        .values()
        .filter(|j| j.state.is_terminal())
        .map(|j| {
            let gated_seq = j.gated_seq.map_or(0, |s| s.0);
            let purged_seq = j.purged_seq.unwrap_or(gated_seq).max(gated_seq);
            CompletedErasure {
                id: j.id,
                scope: Arc::clone(&j.plan),
                exceptions: j.exceptions.clone(),
                gated_seq,
                purged_seq,
                key_epoch: j.key_epoch.unwrap_or(0),
                witness_root: j.witness_root.unwrap_or([0u8; 32]),
                guarantee: j.guarantee_reached,
                completed_at_ns: j.completed_at_ns.unwrap_or(0),
            }
        })
        .collect()
}

/// Trennt beizubehaltende Journal-Records von zu entfernenden beendeten Aufträgen.
fn collect_compact_journal_entries(
    ks: &KernelState,
) -> (Vec<JournalRecord>, Vec<(ErasureId, ErasureStatus)>) {
    let mut compact_records = Vec::new();
    let mut done = Vec::new();
    for (jid, j) in &ks.jobs {
        if j.state.is_terminal() {
            done.push((*jid, j.to_status()));
        } else {
            compact_records.extend(j.raw_records.iter().cloned());
        }
    }
    (compact_records, done)
}

/// Validiert, sortiert und dedupliziert die Schlüsselwiderrufsziele eines Löschauftrags.
fn normalize_key_revocation_targets(
    targets: &[KeyRevocationTarget],
) -> Result<Vec<KeyRevocationTarget>, ErasureError> {
    if targets.len() > MAX_KEY_REVOCATION_TARGETS {
        return Err(ErasureError::InvalidTarget(
            "key revocation plan exceeds maximum target count (4096)",
        ));
    }
    for target in targets {
        if !is_valid_key_revocation_kind(target.kind) {
            return Err(ErasureError::InvalidTarget("invalid key revocation kind"));
        }
    }
    let mut norm_targets = targets.to_vec();
    norm_targets.sort_unstable();
    norm_targets.dedup();
    Ok(norm_targets)
}

/// Kodiert den Scope-Plan, prüft `max_plan_bytes` und baut den Journal-Batch für `accept`.
fn build_accept_batch(
    req: &EraseRequest,
    plan: &ResolvedScope,
    norm_targets: &[KeyRevocationTarget],
    max_plan_bytes: u32,
    now: u64,
) -> Result<(Vec<JournalRecord>, Vec<WitnessLayer>), ErasureError> {
    let plan_blob = encode_resolved_scope(plan)?;
    if plan_blob.len() > max_plan_bytes as usize {
        return Err(ErasureError::InvalidTarget(
            "resolved plan exceeds max_plan_bytes",
        ));
    }

    let mut expected_layers = StoreErasureKernel::default_expected_layers();
    for layer in &plan.expected_layers {
        if !expected_layers.contains(layer) {
            expected_layers.push(layer.clone());
        }
    }
    let target_hash = *blake3::hash(&req.target.canonical_bytes()).as_bytes();

    let r_req = JournalRecord::Requested {
        id: req.id,
        target_hash,
        reason: req.reason,
        policy: req.policy.clone(),
        ts: now,
    };
    let r_plan = JournalRecord::Planned {
        id: req.id,
        plan_hash: plan.plan_hash,
        expected_layers: expected_layers.clone(),
        plan_blob,
        unprovenanced: plan.unprovenanced,
    };
    let mut batch = vec![r_req, r_plan];
    if !norm_targets.is_empty() {
        batch.push(JournalRecord::KeyPlan {
            id: req.id,
            targets: norm_targets.to_vec(),
        });
    }
    Ok((batch, expected_layers))
}

use crate::erasure::gate::GateSnapshot;

impl ErasureKernel for StoreErasureKernel {
    fn accept<'a>(
        &'a self,
        req: &'a EraseRequest,
        plan: &'a ResolvedScope,
    ) -> BoxFuture<'a, Result<AcceptReceipt, ErasureError>> {
        self.accept_with_keys(req, plan, &[])
    }

    fn accept_with_keys<'a>(
        &'a self,
        req: &'a EraseRequest,
        plan: &'a ResolvedScope,
        targets: &'a [KeyRevocationTarget],
    ) -> BoxFuture<'a, Result<AcceptReceipt, ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            req.target.validate()?;
            let norm_targets = normalize_key_revocation_targets(targets)?;

            self.ensure_no_active_manifest_in_scope(plan).await?;

            // `AP4` (`D-222` Nr. 12): Fail-Closed-Guard — kein Schlüsselwiderrufsplan für
            // Ziele unter aktivem Legal Hold.
            if !norm_targets.is_empty()
                && !self
                    .active_holds_blocking_key_targets(&norm_targets, plan)
                    .await
                    .is_empty()
            {
                return Err(ErasureError::InvalidTransition);
            }

            let mut ks = self.state.lock().await;
            if ks.journal.is_poisoned() {
                return Err(ErasureError::JournalPoisoned);
            }

            // Kein Löschauftrag über ein gehaltenes Dokument (`D-231`); unter derselben
            // Sperre wie `set_legal_hold`, sonst läge zwischen Prüfung und Annahme ein Hold.
            {
                let store_id = self.deps.get().map(|d| d.manifest.state().store_id());
                if !self
                    .holds
                    .lock()
                    .await
                    .matching_holds_for_scope(store_id, plan)
                    .is_empty()
                {
                    return Err(ErasureError::InvalidTransition);
                }
            }

            let now = self.clock.read().now_unix_nanos();
            let (batch, expected_layers, now) =
                match prepare_accept_job(&ks, &self.cfg, req, plan, &norm_targets, now)? {
                    AcceptPrep::Existing(receipt) => return Ok(receipt),
                    AcceptPrep::Ready {
                        batch,
                        expected_layers,
                        now,
                    } => (batch, expected_layers, now),
                };

            // (5) Requested + Planned (+ optional KeyPlan) atomar in einem append_batch + sync_data
            if let Err(e) = ks.journal.append_batch(&batch).await {
                self.health.poison_journal();
                return Err(e);
            }

            let receipt = commit_accept_job(
                &mut ks,
                req,
                plan,
                norm_targets,
                expected_layers,
                batch,
                now,
            )?;
            self.refresh_caches(&ks);
            Ok(receipt)
        }))
    }

    fn destroy_keys<'a>(&'a self, id: ErasureId) -> BoxFuture<'a, Result<u64, ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            let deps = self.deps_ref()?;

            // Phase 0 (`AP4`, `D-222` Nr. 12): Fail-Closed-Vorprüfung gegen persistente Legal
            // Holds und laufendes `HoldRekeying`, bevor `KeysDestroying` ins Journal geschrieben
            // oder irgendein Schlüssel widerrufen wird.
            let (peek_targets, peek_plan) = {
                let ks = self.state.lock().await;
                if ks.journal.is_poisoned() {
                    return Err(ErasureError::JournalPoisoned);
                }
                let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
                (job.revoke_targets.clone(), Arc::clone(&job.plan))
            };
            if !self
                .active_holds_blocking_job(&peek_targets, &peek_plan)
                .await
                .is_empty()
            {
                return Err(ErasureError::InvalidTransition);
            }

            // Phase 1: Zustand prüfen, ggf. `KeysDestroying` durabel protokollieren, Sperre lösen.
            let (registry, base_epoch, mapped_targets) = {
                let mut ks = self.state.lock().await;
                if ks.journal.is_poisoned() {
                    return Err(ErasureError::JournalPoisoned);
                }
                let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
                if !transitions::is_valid_destroy_keys_state(&job.state) || job.gated_seq.is_none()
                {
                    return Err(ErasureError::InvalidTransition);
                }
                if job.holds > 0 {
                    return Err(ErasureError::InvalidTransition);
                }
                if job.revoke_targets.iter().any(|t| {
                    t.kind == KeyRevocationTarget::KIND_DOCUMENT
                        && self.hold_coord.has_active_or_rekeying_prefix16(&t.id_hash)
                }) {
                    return Err(ErasureError::InvalidTransition);
                }
                if job.keys_destroyed {
                    return Ok(job.key_epoch.unwrap_or(0));
                }
                if job.revoke_targets.is_empty() {
                    return Ok(deps.manifest.state().epoch_kek_id());
                }
                let Some(registry) = deps.key_registry.clone() else {
                    return Err(ErasureError::InvalidTransition);
                };

                if matches!(job.state, ErasureState::Gated) {
                    let base = deps.manifest.state().epoch_kek_id();
                    let rec = JournalRecord::KeysDestroying {
                        id,
                        vault_generation: base,
                    };
                    if let Err(e) = ks.journal.append_batch(std::slice::from_ref(&rec)).await {
                        self.health.poison_journal();
                        return Err(e);
                    }
                    if let Some(job_mut) = ks.jobs.get_mut(&id) {
                        job_mut.transition_to(ErasureState::KeysDestroying)?;
                        job_mut.keys_base_epoch = Some(base);
                        job_mut.raw_records.push(rec);
                    }
                    self.refresh_caches(&ks);
                }

                let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
                let base_epoch = job.keys_base_epoch.unwrap_or(0);
                let mapped_targets = job
                    .revoke_targets
                    .iter()
                    .map(map_revocation_target)
                    .collect::<Result<Vec<_>, _>>()?;
                (registry, base_epoch, mapped_targets)
            };

            // Phase 2: Widerruf (`revoke_many` -> `MANIFEST` -> `overwrite_previous`) ohne
            // Kernel-Sperre (`R-5`). Bei Fehler bleibt der Auftrag in `KeysDestroying` mit
            // `keys_destroyed == false` (`D-222` Nr. 11).
            let new_epoch = crate::key_registry::revoke_targets(
                &registry,
                &deps.manifest,
                base_epoch,
                &mapped_targets,
            )
            .await
            .map_err(|e| ErasureError::from((ErasureIoStage::Swap, &e)))?;

            // Phase 3: Erst nach abgeschlossenem `MANIFEST` + `overwrite_previous` durabel als
            // `KeysDestroyed` markieren.
            let mut ks = self.state.lock().await;
            if ks.journal.is_poisoned() {
                return Err(ErasureError::JournalPoisoned);
            }
            let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
            if job.keys_destroyed {
                return Ok(job.key_epoch.unwrap_or(new_epoch));
            }
            if !matches!(job.state, ErasureState::KeysDestroying) {
                return Err(ErasureError::InvalidTransition);
            }
            let rec = JournalRecord::KeysDestroyed {
                id,
                key_epoch: new_epoch,
            };
            if let Err(e) = ks.journal.append_batch(std::slice::from_ref(&rec)).await {
                self.health.poison_journal();
                return Err(e);
            }
            if let Some(job_mut) = ks.jobs.get_mut(&id) {
                job_mut.keys_destroyed = true;
                job_mut.key_epoch = Some(new_epoch);
                job_mut.raw_records.push(rec);
            }
            self.refresh_caches(&ks);
            Ok(new_epoch)
        }))
    }

    fn publish_gate<'a>(
        &'a self,
        id: ErasureId,
    ) -> BoxFuture<'a, Result<GateReceipt, ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            let mut ks = self.state.lock().await;
            if ks.journal.is_poisoned() {
                return Err(ErasureError::JournalPoisoned);
            }

            let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
            // Ein vor dem Gate gescheiterter Auftrag hat keine Absicht im Journal oder eine
            // durch `Failed` überholte: Er braucht sie wie ein geplanter.
            let needs_intent = transitions::publish_gate_needs_intent(&job.state)?;

            let deps = self.deps_ref()?;
            let now = self.clock.read().now_unix_nanos();
            if needs_intent {
                let intent_rec = JournalRecord::GateIntent { id, ts: now };
                if let Err(e) = ks
                    .journal
                    .append_batch(std::slice::from_ref(&intent_rec))
                    .await
                {
                    self.health.poison_journal();
                    return Err(e);
                }

                if let Some(job_mut) = ks.jobs.get_mut(&id) {
                    job_mut.transition_to(ErasureState::Gating)?;
                    job_mut.raw_records.push(intent_rec);
                }
            }

            // Protokoll §6.2 Schritt 4..10: aktueller visible_seq als Cut-Seq + Gate-Snapshot (Rang 960)
            let (gated_seq, epoch, reader_mark, target_kind, docs) = {
                let seq_val = deps.pipeline.visible_seq_u64();
                let job_ref = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
                let mut jg = job_ref.to_job_gate();
                jg.up_to = Seq(seq_val);
                jg.phase = GatePhase::Restricted;
                let ep = self
                    .gate
                    .install_snapshot(|s, new_ep| s.with_upserted_job(new_ep, jg.clone()))
                    .map_err(|e| ErasureError::Io(e.to_string()))?;
                (
                    seq_val,
                    ep,
                    deps.snapshot_registry.registration_mark(),
                    job_ref.plan.target_kind,
                    job_ref.plan.docs.clone(),
                )
            };

            let gated_rec = JournalRecord::Gated {
                id,
                gated_seq,
                epoch,
                ts: now,
            };
            if let Err(e) = ks
                .journal
                .append_batch(std::slice::from_ref(&gated_rec))
                .await
            {
                self.health.poison_journal();
                return Err(e);
            }

            if let Some(job_mut) = ks.jobs.get_mut(&id) {
                job_mut.gated_seq = Some(Seq(gated_seq));
                job_mut.reader_mark = reader_mark;
                job_mut.gated_at = Some(now);
                job_mut.transition_to(ErasureState::Gated)?;
                job_mut.guarantee_reached = Guarantee {
                    gated: true,
                    purged: false,
                    crypto_erased: false,
                };
                job_mut.raw_records.push(gated_rec);
            }

            // Schritt 12: Snapshot-Entzug nur für Tenant-Aufträge (§6.2, K-21)
            if target_kind == TargetKind::Tenant {
                for ds in docs {
                    if let DocScope::Tenant { tenant } = ds {
                        let revoked = deps.snapshot_registry.revoke_covering(
                            tenant,
                            0..gated_seq.saturating_add(1),
                            gated_seq,
                        );
                        tracing::debug!(%tenant, revoked, "revoked tenant snapshots on gate publish");
                    }
                }
            }

            self.refresh_caches(&ks);

            Ok(GateReceipt {
                id,
                gated_seq: Seq(gated_seq),
                epoch,
            })
        }))
    }

    fn begin_purge<'a>(&'a self, id: ErasureId) -> BoxFuture<'a, Result<(), ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            self.begin_purge_inner(id).await.map(|_| ())
        }))
    }

    fn purge_store<'a>(
        &'a self,
        id: ErasureId,
        cx: &'a PurgeCx<'a>,
    ) -> BoxFuture<'a, Result<PurgeOutcome, ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            if cx.cancel.is_cancelled() {
                return Err(ErasureError::Cancelled);
            }

            let (scope, attempt) = self.begin_purge_inner(id).await?;

            let deps = self.deps_ref()?;
            let collapse = self.collapse_snapshot();
            let filter = build_filter(&self.gate, &collapse);

            // Phase 1: MemTable-Retain (§7.1)
            let (mem_dropped, mem_freed) = purge_memtables(deps, &filter).await;

            // Phase 2: Erase-Compaction über SSTables (§7.3)
            let (next_cursor, sst_units, sst_freed) = erase_compact_tick(
                deps,
                purge_lsm::CompactTickJob {
                    id,
                    scope: &scope,
                    filter: &filter,
                    collapse: &collapse,
                    reserve_bytes: self.cfg.reserve_bytes,
                    attempt,
                },
                cx,
                &self.pending,
                &self.state,
            )
            .await?;

            // Phase 3: WAL-Schnitt nur, wenn alle SSTables durch sind (§7.4)
            let (wal_dropped, wal_freed) = if next_cursor.is_none() {
                erase_wal_cut(deps, &self.gate, &filter, Some(&scope.keys), &self.pending).await?
            } else {
                (0, 0)
            };

            // Phase 4: G3-Neuschreiben der Vektor- und Text-Segmente (WPS-06)
            let (seg_units, seg_freed) = if next_cursor.is_none() {
                self.erase_segment_layers(deps, &scope, cx).await?
            } else {
                (0, 0)
            };

            let total_units = mem_dropped
                .saturating_add(sst_units)
                .saturating_add(wal_dropped)
                .saturating_add(seg_units);
            let total_freed = mem_freed
                .saturating_add(sst_freed)
                .saturating_add(wal_freed)
                .saturating_add(seg_freed);

            Ok(PurgeOutcome {
                progress: LayerProgress {
                    cursor: next_cursor,
                    units_done: total_units,
                    bytes_freed: total_freed,
                },
                units_committed: total_units,
                bytes_freed: total_freed,
            })
        }))
    }

    fn record_layer<'a>(
        &'a self,
        id: ErasureId,
        layer: &'a WitnessLayer,
        p: &'a LayerProgress,
    ) -> BoxFuture<'a, Result<(), ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            let mut ks = self.state.lock().await;
            let rec = prepare_record_layer(&ks, id, layer, p)?;
            if let Err(e) = ks.journal.append_batch(std::slice::from_ref(&rec)).await {
                self.health.poison_journal();
                return Err(e);
            }
            if let Some(job_mut) = ks.jobs.get_mut(&id) {
                job_mut.layer_cursor.insert(layer_map_key(layer), p.clone());
                job_mut.raw_records.push(rec);
            }
            self.refresh_caches(&ks);
            Ok(())
        }))
    }

    fn seal<'a>(
        &'a self,
        id: ErasureId,
        w: &'a [LayerWitness],
    ) -> BoxFuture<'a, Result<SealReceipt, ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            let input = {
                let ks = self.state.lock().await;
                if ks.journal.is_poisoned() {
                    return Err(ErasureError::JournalPoisoned);
                }
                let job = ks.jobs.get(&id).ok_or(ErasureError::NotFound)?;
                if !transitions::is_valid_seal_state(&job.state) {
                    return Err(ErasureError::InvalidTransition);
                }
                SealInput::from_job(job)
            };

            let active_hold_ids = self
                .active_holds_blocking_job(&input.revoke_targets, &input.plan)
                .await;

            // `B-595`: Verdichtung und Merge zu Ende kommen lassen und bis zur Inventur keine neue
            // beginnen. Sonst wäre ihre Ausgabe oder eine noch nicht entfernte Eingabe
            // „unbekannt“.
            let deps = self.deps_ref()?;
            let _rewrites = deps.rewrite_gate.write().await;
            let (eval, hardlinked, has_overlapping_snapshot) = self
                .run_seal_preflight_checks(deps, &input, w, &active_hold_ids)
                .await?;

            let layers_root = compute_witness_merkle_root(&eval.witness_leaves);
            let has_active_holds = input.holds > 0 || !active_hold_ids.is_empty();
            let (guarantee, g_byte) = compute_guarantee(
                input.gated_seq.is_some(),
                input.keys_destroyed,
                deps.manifest.state().sealed_since_genesis(),
                eval.all_zero_remaining,
                eval.missing_or_disabled,
                has_active_holds,
                has_overlapping_snapshot,
            )?;
            let now = self.clock.read().now_unix_nanos();
            let r_ver = JournalRecord::Verified {
                id,
                witness_root: layers_root,
                attempt: input.attempt,
            };
            let r_seal = JournalRecord::Sealed {
                id,
                guarantee: g_byte,
                exceptions: eval.exceptions.clone(),
            };

            let mut ks = self.state.lock().await;
            if ks.journal.is_poisoned() {
                return Err(ErasureError::JournalPoisoned);
            }
            if ks.jobs.get(&id).map(|job| &job.state) != Some(&input.current_state) {
                return Err(ErasureError::InvalidTransition);
            }
            // Ohne `purged` kein Siegel: `Sealed` führt nur noch zu `Completed`, das ohne Beleg
            // je Schicht nie zulässig ist. Der Auftrag bleibt in `Verifying` und wiederholbar.
            // `Verified` wird auch bei Wiederholung aus `Verifying` geschrieben, damit die
            // aktuelle `witness_root` durabel im Journal steht.
            let mut records = vec![r_ver];
            if guarantee.purged {
                records.push(r_seal);
            }
            if let Err(e) = ks.journal.append_batch(&records).await {
                self.health.poison_journal();
                return Err(e);
            }

            let meta = SealCommitMeta {
                layers_root,
                guarantee,
                now,
            };
            self.apply_seal_to_job(&mut ks, id, &input, meta, &eval, records)?;
            self.refresh_caches(&ks);
            drop(ks);

            // Nachdem `Sealed` samt `ExternalHardlink` durabel im Journal steht, werden genau
            // die in diesem Siegel gemeldeten Hardlink-Entfernungen abgebaut, damit sie nicht
            // alle künftigen Siegel dauerhaft kontaminieren. Ein gleichzeitiger neuer Befund
            // bleibt durch `saturating_sub(hardlinked)` erhalten.
            if guarantee.purged && hardlinked > 0 {
                if let Err(e) = self
                    .pending
                    .acknowledge_external_hardlinks(hardlinked)
                    .await
                {
                    tracing::error!(
                        acknowledged = hardlinked,
                        error = %e,
                        "pending-delete: Konnte gemeldete ExternalHardlink-Zahl nicht zuruecksetzen"
                    );
                }
            }

            Ok(SealReceipt {
                id,
                guarantee,
                exceptions: eval.exceptions,
            })
        }))
    }

    fn complete<'a>(&'a self, id: ErasureId) -> BoxFuture<'a, Result<(), ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            let deps = self.deps_ref()?;
            let mut ks = self.state.lock().await;
            let now = self.clock.read().now_unix_nanos();
            let (comp_rec, purged_seq) = prepare_complete_record(&ks, deps, id, now)?;
            if let Err(e) = ks
                .journal
                .append_batch(std::slice::from_ref(&comp_rec))
                .await
            {
                self.health.poison_journal();
                return Err(e);
            }

            if let Some(job_mut) = ks.jobs.get_mut(&id) {
                job_mut.completed_at_ns = Some(now);
                job_mut.purged_seq = Some(purged_seq);
                job_mut.transition_to(ErasureState::Completed)?;
                job_mut.raw_records.push(comp_rec);
            }

            // Gate-Eintrag entfernen und Epoche erhöhen (§4.2)
            self.gate
                .install_snapshot(|s, ep| s.without_job(ep, id))
                .map_err(|e| ErasureError::Io(e.to_string()))?;

            // Keine Verdichtung hier: Der Plan bleibt stehen, bis der Aufrufer die Folgeschritte
            // bestätigt hat ([`Self::forget_completed`], `B-564`).
            let new_collapse = ks.rebuild_collapse_map();
            *self.global_collapse.write() = new_collapse;
            self.refresh_caches(&ks);
            Ok(())
        }))
    }

    fn fail<'a>(
        &'a self,
        id: ErasureId,
        layer: Option<&'a WitnessLayer>,
        kind: LayerErrorKind,
    ) -> BoxFuture<'a, Result<ErasureState, ErasureError>> {
        Box::pin(crate::locking::lock_order::operation(async move {
            let mut ks = self.state.lock().await;
            let (next_attempt, failed_state, new_state, records) =
                prepare_fail_records(&ks, id, layer, kind)?;

            if let Err(e) = ks.journal.append_batch(&records).await {
                self.health.poison_journal();
                return Err(e);
            }

            apply_fail_to_job(
                &mut ks,
                id,
                layer,
                next_attempt,
                failed_state,
                &new_state,
                records,
            )?;
            self.refresh_caches(&ks);
            Ok(new_state)
        }))
    }

    fn open_jobs(&self) -> Vec<JobView> {
        self.open_views_cache.read().clone()
    }

    fn status(&self, id: ErasureId) -> Option<ErasureStatus> {
        self.status_cache.read().get(&id).cloned()
    }

    fn privileged_reader(&self, id: ErasureId) -> Result<Arc<dyn PrivilegedRead>, ErasureError> {
        let deps = self.deps_ref()?.clone();
        let views = self.open_views_cache.read();
        let view = views
            .iter()
            .find(|v| v.id == id)
            .ok_or(ErasureError::NotFound)?;
        if !transitions::is_valid_privileged_reader_state(&view.state) {
            return Err(ErasureError::InvalidTransition);
        }
        let sealed_flag = self
            .sealed_flags_cache
            .read()
            .get(&id)
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        Ok(Arc::new(StorePrivilegedReader::new(
            deps,
            Arc::clone(&view.scope),
            sealed_flag,
        )))
    }

    fn gate(&self) -> Arc<dyn ReadGate> {
        Arc::clone(&self.gate) as Arc<dyn ReadGate>
    }

    fn store_scanners(&self) -> Vec<Arc<dyn LayerScanner>> {
        let Some(deps) = self.deps.get().cloned() else {
            return Vec::new();
        };
        vec![
            Arc::new(
                KernelStoreScanner::new(WitnessLayer::LsmMemtable, deps.clone())
                    .with_gate(Arc::clone(&self.gate)),
            ),
            Arc::new(
                KernelStoreScanner::new(WitnessLayer::SsTableAllLevels, deps.clone())
                    .with_gate(Arc::clone(&self.gate)),
            ),
            Arc::new(KernelStoreScanner::new(
                WitnessLayer::WalAllSegments,
                deps.clone(),
            )),
            Arc::new(KernelStoreScanner::new(
                WitnessLayer::VectorSegments,
                deps.clone(),
            )),
            Arc::new(KernelStoreScanner::new(WitnessLayer::TextSegments, deps)),
        ]
    }
}

/// Beendeter Auftrag, dessen Plan noch im Journal steht ([`StoreErasureKernel::completed_plans`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedErasure {
    /// Auftrags-ID.
    pub id: ErasureId,
    /// Plan mit den gelöschten Schlüsseln (Klartext, bis zum Verwerfen).
    pub scope: Arc<ResolvedScope>,
    /// Im Siegel festgehaltene Ausnahmen.
    pub exceptions: Vec<ErasureException>,
    /// Commit-Sequenz der Live-Sperre (`Gated`).
    pub gated_seq: u64,
    /// Commit-Sequenz des Abschlusses (`>= gated_seq`).
    pub purged_seq: u64,
    /// Schlüssel-Epoche nach abgeschlossenem Widerruf (`0` ohne Widerruf).
    pub key_epoch: u64,
    /// Kanonische Wurzel der Schicht-Zeugen (`compute_witness_merkle_root`).
    pub witness_root: [u8; 32],
    /// Im Siegel bestätigte Garantie (`G1+G3` bzw. `G1+G2+G3`).
    pub guarantee: Guarantee,
    /// Abschlusszeitpunkt in Unix-Nanosekunden.
    pub completed_at_ns: u64,
}

impl StoreErasureKernel {
    /// Schreibt das Journal ohne die beendeten Aufträge neu; nur nach bestätigten Folgeschritten
    /// aufrufen. Der Speicherstand ändert sich erst, wenn das neue Journal dauerhaft ist.
    async fn compact_journal(&self, ks: &mut KernelState) -> Result<(), ErasureError> {
        let (compact_records, done) = collect_compact_journal_entries(ks);
        // Bewusst `compact` (`run_blocking`) statt `compact_sync`: läuft auf Tokio-Workern und
        // führt `journal.new` + `sync_all` + `rename` + `sync_dir` aus.
        ks.journal.compact(&compact_records).await?;
        for (jid, status) in done {
            ks.jobs.remove(&jid);
            ks.completed_summaries.insert(jid, status);
        }
        Ok(())
    }

    /// Beendete Aufträge, deren Folgeschritte (Quellenzustand, Löschbeleg) noch nicht bestätigt
    /// sind. Nach einem Absturz zwischen `Completed` und [`Self::forget_completed`] findet der
    /// Aufrufer sie hier wieder.
    pub(crate) async fn completed_plans(&self) -> Vec<CompletedErasure> {
        let ks = self.state.lock().await;
        collect_completed_plans(&ks)
    }

    /// Entfernt die Pläne aller beendeten Aufträge aus dem Journal. Danach stehen deren
    /// Dokumentschlüssel dort nicht mehr.
    ///
    /// # Fehler
    /// Journal- und I/O-Fehler; die Pläne bleiben dann bis zum nächsten Aufruf stehen.
    pub(crate) async fn forget_completed(&self) -> Result<(), ErasureError> {
        crate::locking::lock_order::operation(async move {
            let mut ks = self.state.lock().await;
            if ks.journal.is_poisoned() {
                return Err(ErasureError::JournalPoisoned);
            }
            if !ks.jobs.values().any(|j| j.state.is_terminal()) {
                return Ok(());
            }
            self.compact_journal(&mut ks).await?;
            self.refresh_caches(&ks);
            Ok(())
        })
        .await
    }

    /// Phase 4 des Purge (WPS-06): I/O-Budget, dann G3-Neuschreiben (Platz-Preflight je Datei).
    async fn erase_segment_layers(
        &self,
        deps: &StoreDeps,
        scope: &Arc<ResolvedScope>,
        cx: &PurgeCx<'_>,
    ) -> Result<(u64, u64), ErasureError> {
        let keys = Arc::new(scope.keys.clone());
        // Gate-Stand einmal für Kosten und Neuschreiben (Bündelung `D-99` Nr. 2).
        let gate = self
            .gate
            .snapshot()
            .map_err(|e| ErasureError::Io(e.to_string()))?;
        let cost = purge_segments::erase_segments_cost(deps, &keys, &gate).await;
        if cost == 0 {
            return Ok((0, 0));
        }
        cx.budget
            .acquire(contextra_ports::erasure::IoClass::Erase, cost)
            .await?;
        if cx.cancel.is_cancelled() {
            return Err(ErasureError::Cancelled);
        }
        purge_segments::erase_segments(deps, keys, gate, &self.pending, self.cfg.reserve_bytes)
            .await
    }

    /// Prüft, ob in `quarantine/` oder `wal.quarantine/` noch nicht abgelaufene Dateien liegen (`D-91`).
    pub fn quarantine_has_blockers(&self) -> Result<bool, ErasureError> {
        let deps = self.deps_ref()?;
        // B-55c: Uhr-Guard nicht über das blockierende Verzeichnis-I/O halten.
        let clk = Arc::clone(&*self.clock.read());
        let blockers = scan_and_prune_quarantine(
            &deps.io,
            &deps.data_dir,
            deps.quarantine_retention,
            clk.as_ref(),
            &self.quarantine_first_seen,
            Some(&self.pending),
        )?;
        Ok(!blockers.is_empty())
    }

    /// Verwirft alle Dateien in `quarantine/` und `wal.quarantine/` explizit (`D-91`).
    pub fn discard_quarantine(&self) -> Result<usize, ErasureError> {
        let deps = self.deps_ref()?;
        discard_quarantine_in_io(
            &deps.io,
            &deps.data_dir,
            &self.quarantine_first_seen,
            Some(&self.pending),
        )
    }
}

fn discard_quarantine_in_io(
    io: &crate::io_seam::StoreIo,
    data_dir: &Path,
    seen_map: &parking_lot::Mutex<BTreeMap<PathBuf, u64>>,
    pending: Option<&PendingDelete>,
) -> Result<usize, ErasureError> {
    let mut removed = 0usize;
    let mut removed_paths = Vec::new();
    let vfs = io.vfs();
    for sub in quarantine::QUARANTINE_DIRS {
        let dir = data_dir.join(sub);
        let names = match vfs.list_dir(&dir) {
            Ok(n) => n,
            Err(contextra_types::ContextraError::NotFound(_)) => continue,
            Err(contextra_types::ContextraError::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                continue
            }
            Err(e) => return Err(ErasureError::Io(e.to_string())),
        };
        for name in names {
            if sub == "orphan" && name == ".open_gen" {
                continue;
            }
            let path = dir.join(&name);
            if let Some(pdl) = pending {
                match vfs.link_count(&path) {
                    Ok(Some(links)) if links > 1 => {
                        pdl.record_external_hardlink_blocking(1)?;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::debug!(path = %path.display(), error = %e, "Quarantäne-Namenszahl nicht lesbar");
                    }
                }
            }
            match vfs.remove_file(&path) {
                Ok(()) => {
                    removed_paths.push(path);
                    removed += 1;
                }
                Err(contextra_types::ContextraError::NotFound(_)) => {}
                Err(contextra_types::ContextraError::Io(e))
                    if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(ErasureError::Io(e.to_string())),
            }
        }
        // F-01: Ohne bestätigtes `sync_dir` kann ein Stromausfall die entfernte
        // Quarantäne-Datei samt personenbezogenen Daten zurückbringen. Fehler also
        // melden statt Erfolg vorzutäuschen; der Aufrufer wiederholt.
        vfs.sync_dir(&dir)
            .map_err(|e| ErasureError::from((ErasureIoStage::QuarantineSyncDir, &e)))?;
    }
    if !removed_paths.is_empty() {
        let mut seen = seen_map.lock();
        for path in removed_paths {
            seen.remove(&path);
        }
    }
    Ok(removed)
}

/// Entfernt abgelaufene Quarantäne-Dateien und liefert die übrigen (`D-91`).
///
/// Fällig ist eine Datei, sobald ihr dauerhaft fortgeschriebenes Alter die Frist erreicht,
/// gemessen an monotoner Laufzeit oder Wanduhr-Differenz, was größer ist.
fn scan_and_prune_quarantine(
    io: &crate::io_seam::StoreIo,
    data_dir: &Path,
    retention: std::time::Duration,
    clock: &dyn contextra_ports::Clock,
    seen_map: &parking_lot::Mutex<BTreeMap<PathBuf, u64>>,
    pending: Option<&PendingDelete>,
) -> Result<Vec<PathBuf>, ErasureError> {
    let mono_now = clock.monotonic_nanos();
    let wall_now = clock.now_unix_nanos();
    let retention_ns = u64::try_from(retention.as_nanos()).unwrap_or(u64::MAX);
    let mut blockers = Vec::new();
    let mut expired = Vec::new();
    let vfs = io.vfs();
    {
        let mut seen = seen_map.lock();
        let previous = quarantine::load_ledger(vfs.as_ref(), data_dir)?;
        let mut ledger = quarantine::Ledger::new();

        for sub in quarantine::QUARANTINE_DIRS {
            let dir = data_dir.join(sub);
            let names = match vfs.list_dir(&dir) {
                Ok(n) => n,
                Err(contextra_types::ContextraError::NotFound(_)) => continue,
                Err(contextra_types::ContextraError::Io(e))
                    if e.kind() == std::io::ErrorKind::NotFound =>
                {
                    continue
                }
                Err(e) => return Err(ErasureError::Io(e.to_string())),
            };
            for name in names {
                if sub == "orphan" && name == ".open_gen" {
                    continue;
                }
                let path = dir.join(&name);
                let len = vfs
                    .len(&path)
                    .map_err(|e| ErasureError::Io(e.to_string()))?;
                let key = format!("{sub}/{name}");
                let mono_delta = seen
                    .insert(path.clone(), mono_now)
                    .map_or(0, |last| mono_now.saturating_sub(last));
                let mut sighting = previous
                    .as_ref()
                    .and_then(|l| l.get(&key))
                    .filter(|s| s.len == len)
                    .copied()
                    .unwrap_or(quarantine::Sighting {
                        age_ns: 0,
                        last_wall_ns: wall_now,
                        len,
                    });
                let by_wall_only = wall_now.saturating_sub(sighting.last_wall_ns) > mono_delta;
                sighting.advance(wall_now, mono_delta);
                ledger.insert(key, sighting);
                if sighting.age_ns >= retention_ns {
                    expired.push((path, by_wall_only));
                } else {
                    blockers.push(path);
                }
            }
        }

        // Erst das Alter dauerhaft festhalten, dann löschen: Ein Absturz dazwischen verliert nichts.
        if (previous.is_some() || !ledger.is_empty()) && previous.as_ref() != Some(&ledger) {
            quarantine::store_ledger(vfs.as_ref(), data_dir, &ledger)?;
        }
    }

    let mut touched = std::collections::BTreeSet::new();
    let mut removed_paths = Vec::new();
    for (path, by_wall_only) in expired {
        if by_wall_only {
            tracing::warn!(
                path = %path.display(),
                "Quarantäne-Frist nach Wanduhr abgelaufen; ein Uhrensprung nach vorn \
                 löscht die Analysekopie früher"
            );
        }
        if let Some(pdl) = pending {
            match vfs.link_count(&path) {
                Ok(Some(links)) if links > 1 => {
                    pdl.record_external_hardlink_blocking(1)?;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::debug!(path = %path.display(), error = %e, "Quarantäne-Namenszahl nicht lesbar");
                }
            }
        }
        match vfs.remove_file(&path) {
            Ok(()) | Err(contextra_types::ContextraError::NotFound(_)) => {}
            Err(contextra_types::ContextraError::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ErasureError::Io(e.to_string())),
        }
        removed_paths.push(path.clone());
        if let Some(dir) = path.parent() {
            touched.insert(dir.to_path_buf());
        }
    }
    if !removed_paths.is_empty() {
        let mut seen = seen_map.lock();
        for path in removed_paths {
            seen.remove(&path);
        }
    }
    // F-01: Entfernungen erst nach bestätigtem `sync_dir` als dauerhaft behandeln.
    for dir in touched {
        vfs.sync_dir(&dir)
            .map_err(|e| ErasureError::from((ErasureIoStage::QuarantineSyncDir, &e)))?;
    }
    Ok(blockers)
}

#[cfg(test)]
mod quarantine_restart_tests {
    use super::*;
    use contextra_testkit::ManualClock;

    /// Die Frist überlebt den Neustart (Zeitdatei): 90 s vorher plus 20 s nachher reichen.
    /// Früher begann sie neu, womit häufige Neustarts die Löschung beliebig verschoben.
    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[test]
    fn neustart_erhaelt_quarantaene_frist() {
        let (dir, f, io) = quarantine_fixture();
        let retention = std::time::Duration::from_secs(100);
        let clock = ManualClock::new(1_000_000_000_000);

        let seen = parking_lot::Mutex::new(BTreeMap::new());
        scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
        clock.advance(std::time::Duration::from_secs(90));
        let seen = parking_lot::Mutex::new(BTreeMap::new());
        scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
        assert!(f.exists(), "vor Fristende darf nichts fallen");
        clock.advance(std::time::Duration::from_secs(20));
        let seen = parking_lot::Mutex::new(BTreeMap::new());
        scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
        assert!(!f.exists(), "Neustart darf die Frist nicht verlängern");
    }

    fn quarantine_fixture() -> (tempfile::TempDir, PathBuf, crate::io_seam::StoreIo) {
        let dir = tempfile::tempdir().unwrap();
        let q = dir.path().join("quarantine");
        std::fs::create_dir_all(&q).unwrap();
        let f = q.join("seg-1.quar");
        std::fs::write(&f, b"x").unwrap();
        (dir, f, crate::io_seam::StoreEnv::system().io)
    }

    /// Ein Lauf eines frischen Prozesses (leere Map, monotone Uhr ab 0).
    fn run_process(io: &crate::io_seam::StoreIo, dir: &Path, wall: u64) -> usize {
        let clock = SprungUhr {
            wall: wall.into(),
            mono: 0.into(),
        };
        let seen = parking_lot::Mutex::new(BTreeMap::new());
        scan_and_prune_quarantine(
            io,
            dir,
            std::time::Duration::from_nanos(100),
            &clock,
            &seen,
            None,
        )
        .unwrap()
        .len()
    }

    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[test]
    fn zehn_neustarts_verlaengern_die_frist_nicht() {
        let (dir, f, io) = quarantine_fixture();
        for n in 0..10u64 {
            assert_eq!(run_process(&io, dir.path(), 1_000 + n * 11), 1, "Lauf {n}");
        }
        assert_eq!(run_process(&io, dir.path(), 1_000 + 10 * 11), 0);
        assert!(!f.exists());
    }

    /// Rückwärts gestellte Wanduhr: das aufgelaufene Alter bleibt, weiter zählt es sofort.
    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[test]
    fn wanduhr_ruecksprung_verlaengert_die_frist_nicht() {
        let (dir, f, io) = quarantine_fixture();
        run_process(&io, dir.path(), 1_000_000);
        run_process(&io, dir.path(), 1_000_060);
        assert_eq!(run_process(&io, dir.path(), 500), 1);
        assert_eq!(run_process(&io, dir.path(), 540), 0, "60 + 40 = Frist");
        assert!(!f.exists());
    }

    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[test]
    fn fehlende_oder_defekte_zeitdatei_startet_neu() {
        let (dir, f, io) = quarantine_fixture();
        let ledger = dir.path().join(quarantine::LEDGER_FILE);
        run_process(&io, dir.path(), 1_000);
        std::fs::remove_file(&ledger).unwrap();
        assert_eq!(run_process(&io, dir.path(), 2_000), 1);
        let valid = std::fs::read(&ledger).unwrap();
        // Defekt: abgeschnitten (Absturz eines nicht atomaren Schreibers) und Müll.
        for broken in [valid[..valid.len() / 2].to_vec(), b"muell".to_vec()] {
            std::fs::write(&ledger, broken).unwrap();
            assert_eq!(run_process(&io, dir.path(), 3_000), 1);
            assert!(f.exists(), "defekte Zeitdatei darf nicht früher löschen");
        }
        assert_eq!(run_process(&io, dir.path(), 3_100), 0);
    }

    /// Absturz beim Schreiben der Zeitdatei: fail-closed, danach gilt ein vollständiger Stand.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn absturz_beim_schreiben_der_zeitdatei() {
        use contextra_ports::Vfs;
        use contextra_testkit::crash_vfs::{CrashPolicy, CrashSeed, CrashVfs, ErrKind};

        let vfs = CrashVfs::new(CrashSeed(91));
        let data_dir = Path::new("/store");
        vfs.create_dir_all(&data_dir.join("quarantine")).unwrap();
        vfs.sync_dir(Path::new("/")).unwrap();
        vfs.write_atomic(&data_dir.join("quarantine/seg-1.quar"), b"pii")
            .unwrap();
        let io = crate::io_seam::StoreIo::new(Arc::new(vfs.clone()));
        assert_eq!(run_process(&io, data_dir, 1_000), 1);
        vfs.fail_sync(data_dir, 0, ErrKind::Io);
        let clock = SprungUhr {
            wall: 1_050.into(),
            mono: 0.into(),
        };
        let seen = parking_lot::Mutex::new(BTreeMap::new());
        let retention = std::time::Duration::from_nanos(100);
        let res = scan_and_prune_quarantine(&io, data_dir, retention, &clock, &seen, None);
        assert!(matches!(res, Err(ErasureError::Io(_))), "{res:?}");
        // Neustart nach dem Absturz: `fail_sync` gilt für dieses Dateisystem dauerhaft.
        let vfs = vfs.restart(CrashPolicy::DropUnsynced);
        let io = crate::io_seam::StoreIo::new(Arc::new(vfs));
        assert_eq!(run_process(&io, data_dir, 1_060), 1);
        assert_eq!(run_process(&io, data_dir, 1_200), 0);
    }

    /// Uhr mit frei stellbarer Wanduhr und eigener monotoner Zeit.
    struct SprungUhr {
        wall: std::sync::atomic::AtomicU64,
        mono: std::sync::atomic::AtomicU64,
    }

    impl contextra_ports::Clock for SprungUhr {
        fn now_unix_nanos(&self) -> u64 {
            self.wall.load(Ordering::SeqCst)
        }
        fn monotonic_nanos(&self) -> u64 {
            self.mono.load(Ordering::SeqCst)
        }
    }

    /// Ohne Wanduhr-Fortschritt genügt die monotone Laufzeit; ein Sprung nach vorn lässt
    /// die Frist ablaufen (gemeldet per Log).
    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[test]
    fn quarantaene_frist_monoton_oder_wanduhr() {
        for (wall, mono) in [(1_000_000, 1_101), (u64::MAX / 2, 1_000)] {
            let (dir, f, io) = quarantine_fixture();
            let retention = std::time::Duration::from_nanos(100);
            let clock = SprungUhr {
                wall: 1_000_000.into(),
                mono: 1_000.into(),
            };
            let seen = parking_lot::Mutex::new(BTreeMap::new());
            scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
            assert!(f.exists());
            clock.wall.store(wall, Ordering::SeqCst);
            clock.mono.store(mono, Ordering::SeqCst);
            scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
            assert!(!f.exists(), "wall={wall} mono={mono}");
        }
    }

    /// Die Stufe ist auswertbar, und kein Pfad gelangt in den Fehler.
    #[cfg(feature = "fault-injection")]
    fn assert_quarantine_sync_dir(err: &ErasureError) {
        assert!(
            matches!(
                err,
                ErasureError::IoStage {
                    stage: contextra_types::ErasureIoStage::QuarantineSyncDir,
                    ..
                }
            ),
            "unerwartet: {err:?}"
        );
        assert!(!format!("{err} {err:?}").contains("store"), "Pfad: {err:?}");
    }

    /// `B-55c`: Schlägt `sync_dir` nach dem Entfernen abgelaufener Quarantäne-Dateien fehl,
    /// muss `scan_and_prune_quarantine` fail-closed die Stufe `QuarantineSyncDir` melden.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn scan_and_prune_quarantine_sync_dir_fehler_ist_fail_closed() {
        use contextra_ports::Vfs;
        use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs, ErrKind};

        let vfs = CrashVfs::new(CrashSeed(55));
        let data_dir = Path::new("/store");
        let q_dir = data_dir.join("quarantine");
        vfs.create_dir_all(&q_dir).unwrap();
        vfs.sync_dir(Path::new("/")).unwrap();
        vfs.write_atomic(&q_dir.join("seg-1.quar"), b"pii").unwrap();
        vfs.fail_sync(&q_dir, 0, ErrKind::Io);

        let io = crate::io_seam::StoreIo::new(Arc::new(vfs));
        let clock = ManualClock::new(1_000_000_000_000);
        let seen = parking_lot::Mutex::new(BTreeMap::new());
        let err = scan_and_prune_quarantine(
            &io,
            data_dir,
            std::time::Duration::ZERO,
            &clock,
            &seen,
            None,
        )
        .expect_err("sync_dir-Fehler muss fail-closed gemeldet werden");
        assert_quarantine_sync_dir(&err);
    }

    /// `B-55c`: Schlägt `sync_dir` in `discard_quarantine` fehl, meldet der Aufruf dieselbe Stufe.
    #[cfg(feature = "fault-injection")]
    #[tokio::test]
    async fn discard_quarantine_sync_dir_fehler_ist_fail_closed() {
        use contextra_ports::Vfs;
        use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs, ErrKind};

        let vfs = CrashVfs::new(CrashSeed(55));
        let data_dir = Path::new("/store");
        let q_dir = data_dir.join("quarantine");
        vfs.create_dir_all(&q_dir).unwrap();
        vfs.sync_dir(Path::new("/")).unwrap();
        vfs.write_atomic(&q_dir.join("seg-2.quar"), b"pii").unwrap();
        vfs.fail_sync(&q_dir, 0, ErrKind::Io);

        let io = crate::io_seam::StoreIo::new(Arc::new(vfs));
        let err = discard_quarantine_in_io(
            &io,
            data_dir,
            &parking_lot::Mutex::new(BTreeMap::new()),
            None,
        )
        .expect_err("sync_dir-Fehler muss fail-closed gemeldet werden");
        assert_quarantine_sync_dir(&err);
    }
}

/// Löschaufträge ohne Nachweis dürfen nie in einem Zustand landen, aus dem sie nicht mehr
/// weiterlaufen (Befunde L-01, L-02), auch nicht nach einem Neustart.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod unfinished_tests {
    use crate::erasure::journal::{Journal, JournalRecord};
    use contextra_ports::erasure::{
        EraseRequest, EraseTarget, KeyPattern, KeyScope, ResolvedScope, Verdict,
    };
    use contextra_types::{
        ErasureId, ErasurePolicy, ErasureReason, ErasureState, TargetKind, TenantId,
    };
    use std::sync::Arc;
    use std::time::Duration;

    use crate::{LsmConfig, LsmStorage};

    fn auftrag() -> (EraseRequest, ResolvedScope) {
        let id = ErasureId([7; 16]);
        let target = EraseTarget::Tenant {
            tenant: TenantId(9),
        };
        let keys =
            KeyScope::new(vec![(KeyPattern::Prefix(b"t:9:".to_vec()), Verdict::In)]).unwrap();
        let plan = ResolvedScope::new(id, TargetKind::Tenant, &target, keys, vec![], 0);
        let req = EraseRequest {
            id,
            target,
            reason: ErasureReason::LegalRequest,
            policy: ErasurePolicy::default(),
        };
        (req, plan)
    }

    /// Früher schrieb `seal` ohne Belege trotzdem `Sealed`; `complete` lehnte danach für immer ab.
    #[tokio::test]
    async fn siegel_ohne_beleg_laesst_den_auftrag_wiederholbar() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LsmConfig {
            path: dir.path().to_path_buf(),
            ..LsmConfig::default()
        };
        let (req, plan) = auftrag();
        let id = req.id;
        {
            let storage = LsmStorage::open(cfg.clone()).await.unwrap();
            let kernel = storage.erasure_kernel();
            kernel.accept(&req, &plan).await.unwrap();
            kernel.publish_gate(id).await.unwrap();
            kernel.begin_purge(id).await.unwrap();
            let siegel = kernel.seal(id, &[]).await.unwrap();
            assert!(!siegel.guarantee.purged);
            assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);
            assert!(kernel.complete(id).await.is_err());
            storage.close().await.unwrap();
        }
        let storage = LsmStorage::open(cfg).await.unwrap();
        let kernel = storage.erasure_kernel();
        assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);
        kernel.begin_purge(id).await.unwrap();
        storage.close().await.unwrap();
    }

    /// Ältere Journale tragen je beendetem Auftrag einen `Summary`-Satz. Sie müssen weiter
    /// öffnen, ohne den Kern fail-closed zu schalten.
    #[tokio::test]
    async fn altes_journal_mit_summary_saetzen_oeffnet() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = LsmConfig {
            path: dir.path().to_path_buf(),
            ..LsmConfig::default()
        };
        LsmStorage::open(cfg.clone())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        let mut journal = Journal::open(
            cfg.env.io.clone(),
            dir.path().join("erasure"),
            64 * 1024,
            16 * 1024 * 1024,
        )
        .await
        .unwrap()
        .journal;
        journal
            .compact(&[JournalRecord::Summary {
                id_hmac: [1; 32],
                plan_hmac: [2; 32],
                guarantee: 3,
                completed_at: 4,
            }])
            .await
            .unwrap();
        drop(journal);

        let storage = LsmStorage::open(cfg).await.unwrap();
        let (req, plan) = auftrag();
        storage.erasure_kernel().accept(&req, &plan).await.unwrap();
        storage.close().await.unwrap();
    }

    /// Ein Stoppsignal beendet den Aufräum-Worker auch dann, wenn es vor seinem ersten Warten kommt.
    #[tokio::test]
    async fn aufraeum_worker_verliert_kein_stoppsignal() {
        let dir = tempfile::tempdir().unwrap();
        let storage = LsmStorage::open(LsmConfig {
            path: dir.path().to_path_buf(),
            ..LsmConfig::default()
        })
        .await
        .unwrap();
        let storage = Arc::new(storage);
        storage.pending_delete_signal().stop().unwrap();
        let worker = Arc::clone(&storage);
        let run = tokio::task::spawn_blocking(move || worker.run_pending_delete_worker());
        tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .expect("Stoppsignal verloren")
            .unwrap()
            .unwrap();
        Arc::into_inner(storage).unwrap().close().await.unwrap();
    }

    /// `D-222` Nr. 12: Ein Auftrag mit `holds > 0` darf im Siegel niemals `purged = true`
    /// erhalten, selbst wenn alle erwarteten Schichten `remaining == 0` melden.
    #[tokio::test]
    async fn seal_verweigert_purged_bei_aktivem_hold() {
        use super::{StoreErasureConfig, StoreErasureKernel};
        use contextra_ports::erasure::ErasureKernel;
        use contextra_ports::scanner::ScanTechnique;
        use contextra_types::{ErasureException, RequestContext, TxId};

        let dir_store = tempfile::tempdir().unwrap();
        let dir_kernel = tempfile::tempdir().unwrap();
        let storage = LsmStorage::open(LsmConfig {
            path: dir_store.path().to_path_buf(),
            ..LsmConfig::default()
        })
        .await
        .unwrap();
        let deps = storage.store_deps_for_test();
        let clock: Arc<dyn contextra_ports::Clock> =
            Arc::new(contextra_ports::clock::SystemClock::new());
        let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
        let health = Arc::new(crate::health::HealthState::default());

        let (kernel, report, _) = StoreErasureKernel::open_early(
            StoreErasureConfig::for_data_dir(dir_kernel.path()),
            dir_store.path().to_path_buf(),
            deps.io.clone(),
            health,
            clock_lock,
        )
        .await
        .unwrap();
        assert!(!report.fail_closed);
        kernel.attach_deps(deps);

        let (req, plan) = auftrag();
        let id = req.id;
        kernel.accept(&req, &plan).await.unwrap();
        kernel.publish_gate(id).await.unwrap();
        kernel.begin_purge(id).await.unwrap();

        {
            let mut ks = kernel.state.lock().await;
            ks.jobs.get_mut(&id).unwrap().holds = 1;
        }

        let ctx = RequestContext::new(TenantId::SYSTEM, TxId(1));
        let mut witnesses = Vec::new();
        for scanner in kernel.store_scanners() {
            witnesses.push(
                scanner
                    .scan(&ctx, &plan, ScanTechnique::Structural, clock.as_ref())
                    .unwrap(),
            );
        }
        assert!(!witnesses.is_empty());
        assert!(witnesses.iter().all(|w| w.remaining() == 0));

        let receipt = kernel.seal(id, &witnesses).await.unwrap();
        assert!(receipt.guarantee.gated);
        assert!(
            !receipt.guarantee.purged,
            "mit aktivem Hold darf seal niemals purged=true vergeben"
        );
        assert!(
            receipt
                .exceptions
                .iter()
                .any(|e| matches!(e, ErasureException::LegalHold { .. })),
            "LegalHold-Ausnahme fehlt: {:?}",
            receipt.exceptions
        );
        assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);
        assert!(kernel.complete(id).await.is_err());

        // Gegenprobe: Sobald kein Hold mehr aktiv ist, siegelt derselbe Zeugenstand mit purged=true.
        {
            let mut ks = kernel.state.lock().await;
            ks.jobs.get_mut(&id).unwrap().holds = 0;
        }
        let receipt_unheld = kernel.seal(id, &witnesses).await.unwrap();
        assert!(receipt_unheld.guarantee.purged);
        assert_eq!(kernel.status(id).unwrap().state, ErasureState::Sealed);

        drop(kernel);
        storage.close().await.unwrap();
    }

    #[tokio::test]
    async fn seal_mit_ueberlappendem_snapshot_ergibt_kein_purged() {
        use super::{StoreErasureConfig, StoreErasureKernel};
        use contextra_ports::erasure::ErasureKernel;
        use contextra_ports::scanner::ScanTechnique;
        use contextra_types::{ErasureException, RequestContext, TxId};

        let dir_store = tempfile::tempdir().unwrap();
        let dir_kernel = tempfile::tempdir().unwrap();
        let storage = LsmStorage::open(LsmConfig {
            path: dir_store.path().to_path_buf(),
            ..LsmConfig::default()
        })
        .await
        .unwrap();
        let deps = storage.store_deps_for_test();
        let snap_registry = Arc::clone(&deps.snapshot_registry);
        let clock: Arc<dyn contextra_ports::Clock> =
            Arc::new(contextra_ports::clock::SystemClock::new());
        let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
        let health = Arc::new(crate::health::HealthState::default());

        let (kernel, report, _) = StoreErasureKernel::open_early(
            StoreErasureConfig::for_data_dir(dir_kernel.path()),
            dir_store.path().to_path_buf(),
            deps.io.clone(),
            health,
            clock_lock,
        )
        .await
        .unwrap();
        assert!(!report.fail_closed);
        kernel.attach_deps(deps);

        let (req, plan) = auftrag();
        let id = req.id;
        kernel.accept(&req, &plan).await.unwrap();
        // Ein Leser von vor dem Gate.
        let guard = storage.pin_current();
        let gate = kernel.publish_gate(id).await.unwrap();
        kernel.begin_purge(id).await.unwrap();

        let ctx = RequestContext::new(TenantId::SYSTEM, TxId(1));
        let mut witnesses = Vec::new();
        for scanner in kernel.store_scanners() {
            witnesses.push(
                scanner
                    .scan(&ctx, &plan, ScanTechnique::Structural, clock.as_ref())
                    .unwrap(),
            );
        }
        assert!(witnesses.iter().all(|w| w.remaining() == 0));

        let receipt = kernel.seal(id, &witnesses).await.unwrap();
        assert!(receipt.guarantee.gated);
        assert!(
            !receipt.guarantee.purged,
            "mit überlappendem Snapshot darf seal niemals purged=true vergeben"
        );
        assert!(
            receipt
                .exceptions
                .iter()
                .any(|e| matches!(e, ErasureException::OverlappingSnapshotPinned { .. })),
            "OverlappingSnapshotPinned-Ausnahme fehlt: {:?}",
            receipt.exceptions
        );
        assert_eq!(kernel.status(id).unwrap().state, ErasureState::Verifying);

        // Gegenprobe: Nach Freigabe des Snapshots siegelt derselbe Zeugenstand mit purged=true.
        // Ein Leser von nach dem Gate steht auf derselben Sequenz. Er sieht das Gate und darf
        // weder Siegel noch Abschluss aufhalten, sonst hungern neue Leser die Löschung aus.
        let _late = snap_registry.register(gate.gated_seq.0);
        drop(guard);
        let receipt_unpinned = kernel.seal(id, &witnesses).await.unwrap();
        assert!(receipt_unpinned.guarantee.purged);
        assert_eq!(kernel.status(id).unwrap().state, ErasureState::Sealed);
        kernel.complete(id).await.unwrap();

        drop(kernel);
        storage.close().await.unwrap();
    }

    #[tokio::test]
    async fn seal_kontaminiert_folgende_siegel_nicht_durch_hardlinked() {
        use super::{StoreErasureConfig, StoreErasureKernel};
        use contextra_ports::erasure::ErasureKernel;
        use contextra_ports::scanner::ScanTechnique;
        use contextra_types::{ErasureException, RequestContext, TxId};

        let dir_store = tempfile::tempdir().unwrap();
        let dir_kernel = tempfile::tempdir().unwrap();
        let storage = LsmStorage::open(LsmConfig {
            path: dir_store.path().to_path_buf(),
            ..LsmConfig::default()
        })
        .await
        .unwrap();
        let deps = storage.store_deps_for_test();
        let clock: Arc<dyn contextra_ports::Clock> =
            Arc::new(contextra_ports::clock::SystemClock::new());
        let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
        let health = Arc::new(crate::health::HealthState::default());

        let (kernel, report, _) = StoreErasureKernel::open_early(
            StoreErasureConfig::for_data_dir(dir_kernel.path()),
            dir_store.path().to_path_buf(),
            deps.io.clone(),
            health,
            clock_lock,
        )
        .await
        .unwrap();
        assert!(!report.fail_closed);
        kernel.attach_deps(deps);

        // 1. Auftrag mit einem zuvor entfernten Hardlink: Ausnahme muss im Siegel stehen.
        kernel.pending.record_external_hardlink_blocking(1).unwrap();
        let (req1, plan1) = auftrag();
        let id1 = req1.id;
        kernel.accept(&req1, &plan1).await.unwrap();
        kernel.publish_gate(id1).await.unwrap();
        kernel.begin_purge(id1).await.unwrap();
        let ctx = RequestContext::new(TenantId::SYSTEM, TxId(1));
        let witnesses1: Vec<_> = kernel
            .store_scanners()
            .into_iter()
            .map(|s| {
                s.scan(&ctx, &plan1, ScanTechnique::Structural, clock.as_ref())
                    .unwrap()
            })
            .collect();
        let receipt1 = kernel.seal(id1, &witnesses1).await.unwrap();
        assert!(receipt1.guarantee.purged);
        assert!(receipt1
            .exceptions
            .iter()
            .any(|e| matches!(e, ErasureException::ExternalHardlink { files: 1 })));
        assert_eq!(kernel.pending.hardlinked_removals(), 0);

        // 2. Nächster Auftrag ohne neuen Hardlink darf die alte Ausnahme nicht erben.
        let (mut req2, plan2) = auftrag();
        req2.id = ErasureId([0x43; 16]);
        let id2 = req2.id;
        kernel.accept(&req2, &plan2).await.unwrap();
        kernel.publish_gate(id2).await.unwrap();
        kernel.begin_purge(id2).await.unwrap();
        let witnesses2: Vec<_> = kernel
            .store_scanners()
            .into_iter()
            .map(|s| {
                s.scan(&ctx, &plan2, ScanTechnique::Structural, clock.as_ref())
                    .unwrap()
            })
            .collect();
        let receipt2 = kernel.seal(id2, &witnesses2).await.unwrap();
        assert!(receipt2.guarantee.purged);
        assert!(
            !receipt2
                .exceptions
                .iter()
                .any(|e| matches!(e, ErasureException::ExternalHardlink { .. })),
            "alter Hardlink-Befund darf Folgesiegel nicht kontaminieren: {:?}",
            receipt2.exceptions
        );

        drop(kernel);
        storage.close().await.unwrap();
    }

    /// `B-590a`: Zwei gleichzeitig bereite Löschaufträge auf derselben SSTable werden in
    /// genau einer Gate-Epoche auf `Erased` geschaltet und in einem einzigen
    /// `erase_compact_tick_for_scopes`-Durchlauf mit nur 1× SSTable-Rewrite bereinigt.
    /// Ein dritter gehaltener (`LegalHold`) Schlüssel bleibt unberührt, und ein Batch mit
    /// einem Auftrag auf diesem gehaltenen Schlüssel wird fail-closed abgelehnt.
    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test]
    async fn begin_purge_batch_buendelt_sst_rewrite_und_schuetzt_legal_hold() {
        use super::purge_lsm::{build_filter, erase_compact_tick_for_scopes, CompactTickJob};
        use super::{StoreErasureConfig, StoreErasureKernel};
        use contextra_ports::erasure::{
            Cancel, ErasureKernel, IoBudget, IoClass, PressureHint, ProgressSink, PurgeCx,
        };
        use contextra_ports::gate::{DiscardRule, ReadGate};
        use contextra_ports::scanner::WitnessLayer;
        use contextra_ports::{BoxFuture, StorageEngine};
        use contextra_types::{ErasureError, LayerProgress, Seq, TxId};

        struct NoCancel;
        impl Cancel for NoCancel {
            fn is_cancelled(&self) -> bool {
                false
            }
            fn cancelled(&self) -> BoxFuture<'_, ()> {
                Box::pin(std::future::pending())
            }
        }

        struct UnlimitedBudget;
        impl IoBudget for UnlimitedBudget {
            fn acquire<'a>(
                &'a self,
                _class: IoClass,
                _bytes: u64,
            ) -> BoxFuture<'a, Result<(), ErasureError>> {
                Box::pin(async { Ok(()) })
            }
            fn pressure(&self) -> PressureHint {
                PressureHint::Normal
            }
        }

        struct NoopProgress;
        impl ProgressSink for NoopProgress {
            fn record<'a>(
                &'a self,
                _layer: &'a WitnessLayer,
                _p: &'a LayerProgress,
            ) -> BoxFuture<'a, Result<(), ErasureError>> {
                Box::pin(async { Ok(()) })
            }
        }

        let dir_store = tempfile::tempdir().unwrap();
        let dir_kernel = tempfile::tempdir().unwrap();
        let storage = LsmStorage::open(LsmConfig {
            path: dir_store.path().to_path_buf(),
            ..LsmConfig::default()
        })
        .await
        .unwrap();

        storage.put(TxId(1), b"victim-1", b"val-1").await.unwrap();
        storage.put(TxId(1), b"victim-2", b"val-2").await.unwrap();
        storage.put(TxId(1), b"held-3", b"val-3").await.unwrap();
        storage.commit(TxId(1)).await.unwrap();
        storage.flush().await.unwrap();

        let deps = storage.store_deps_for_test();
        let ssts_before = deps.sstables.read().await.clone();
        assert_eq!(ssts_before.len(), 1, "genau eine SSTable erwartet");
        let sst_path_before = ssts_before[0].file_path().to_path_buf();

        let clock: Arc<dyn contextra_ports::Clock> =
            Arc::new(contextra_ports::clock::SystemClock::new());
        let clock_lock = Arc::new(parking_lot::RwLock::new(Arc::clone(&clock)));
        let health = Arc::new(crate::health::HealthState::default());

        let (kernel, report, _) = StoreErasureKernel::open_early(
            StoreErasureConfig::for_data_dir(dir_kernel.path()),
            dir_store.path().to_path_buf(),
            deps.io.clone(),
            health,
            clock_lock,
        )
        .await
        .unwrap();
        assert!(!report.fail_closed);
        kernel.attach_deps(deps.clone());

        let make_job = |id_byte: u8, key: &[u8]| {
            let id = ErasureId([id_byte; 16]);
            let target = EraseTarget::Tenant {
                tenant: TenantId(9),
            };
            let keys = KeyScope::new(vec![(KeyPattern::Exact(key.to_vec()), Verdict::In)]).unwrap();
            let plan = ResolvedScope::new(id, TargetKind::Tenant, &target, keys, vec![], 0);
            let req = EraseRequest {
                id,
                target,
                reason: ErasureReason::LegalRequest,
                policy: ErasurePolicy::default(),
            };
            (req, plan)
        };

        let (req1, plan1) = make_job(0x11, b"victim-1");
        let (req2, plan2) = make_job(0x22, b"victim-2");
        let (req_held, plan_held) = make_job(0x33, b"held-3");
        let (id1, id2, id_held) = (req1.id, req2.id, req_held.id);

        kernel.accept(&req1, &plan1).await.unwrap();
        kernel.accept(&req2, &plan2).await.unwrap();
        kernel.accept(&req_held, &plan_held).await.unwrap();
        kernel.publish_gate(id1).await.unwrap();
        kernel.publish_gate(id2).await.unwrap();
        kernel.publish_gate(id_held).await.unwrap();

        // Dritten Auftrag über `holds` sperren: ein Batch mit ihm muss fail-closed ablehnen.
        {
            let mut ks = kernel.state.lock().await;
            ks.jobs.get_mut(&id_held).unwrap().holds = 1;
        }
        let err = kernel
            .begin_purge_batch(&[id1, id_held])
            .await
            .expect_err("Batch mit gehaltenem Job muss abgelehnt werden");
        assert!(matches!(err, ErasureError::InvalidTransition), "{err:?}");
        assert_eq!(kernel.status(id1).unwrap().state, ErasureState::Gated);
        assert_eq!(kernel.status(id_held).unwrap().state, ErasureState::Gated);

        // Die beiden bereiten Jobs werden atomar in genau einer neuen Epoche auf `Erased` geschaltet.
        let epoch_before = kernel.gate_ref().epoch();
        let started = kernel.begin_purge_batch(&[id1, id2]).await.unwrap();
        let epoch_after = kernel.gate_ref().epoch();
        assert_eq!(started.len(), 2);
        assert_eq!(
            epoch_after,
            epoch_before + 1,
            "beide Jobs müssen in genau einem Gate-Snapshot-Wechsel umgeschaltet werden"
        );
        assert_eq!(kernel.status(id1).unwrap().state, ErasureState::Purging);
        assert_eq!(kernel.status(id2).unwrap().state, ErasureState::Purging);
        assert_eq!(kernel.status(id_held).unwrap().state, ErasureState::Gated);

        assert_eq!(
            kernel.gate_ref().discard_rule(b"victim-1", Seq(1)),
            DiscardRule::MayDrop
        );
        assert_eq!(
            kernel.gate_ref().discard_rule(b"victim-2", Seq(1)),
            DiscardRule::MayDrop
        );
        assert_eq!(
            kernel.gate_ref().discard_rule(b"held-3", Seq(1)),
            DiscardRule::Keep
        );

        let collapse = kernel.collapse_snapshot();
        let filter = build_filter(kernel.gate_ref(), &collapse);
        let budget = UnlimitedBudget;
        let cancel = NoCancel;
        let progress = NoopProgress;
        let reader = kernel.privileged_reader(started[0].0).unwrap();
        let cx = PurgeCx {
            erasure_id: started[0].0,
            clock: clock.as_ref(),
            cancel: &cancel,
            budget: &budget,
            cursor: None,
            reader: reader.as_ref(),
            progress: &progress,
            max_units: 16,
        };
        let scopes: Vec<&ResolvedScope> = started.iter().map(|(_, s, _)| s.as_ref()).collect();
        let (next_cursor, units, _freed) = erase_compact_tick_for_scopes(
            &deps,
            CompactTickJob {
                id: started[0].0,
                scope: scopes[0],
                filter: &filter,
                collapse: &collapse,
                reserve_bytes: kernel.cfg.reserve_bytes,
                attempt: started[0].2,
            },
            &scopes,
            &cx,
            kernel.pending_ref(),
            kernel.state_ref(),
        )
        .await
        .unwrap();

        assert!(next_cursor.is_none());
        assert_eq!(
            units, 1,
            "die gemeinsame SSTable darf nur genau 1× umgeschrieben werden"
        );

        let ssts_after = deps.sstables.read().await.clone();
        assert_eq!(ssts_after.len(), 1);
        assert_ne!(
            ssts_after[0].file_path(),
            sst_path_before.as_path(),
            "SSTable muss ersetzt worden sein"
        );
        assert!(ssts_after[0]
            .get_at(b"victim-1", u64::MAX, u64::MAX)
            .await
            .unwrap()
            .is_none());
        assert!(ssts_after[0]
            .get_at(b"victim-2", u64::MAX, u64::MAX)
            .await
            .unwrap()
            .is_none());
        let kept = ssts_after[0]
            .get_at(b"held-3", u64::MAX, u64::MAX)
            .await
            .unwrap()
            .expect("gehaltener Schlüssel muss erhalten bleiben");
        assert_eq!(kept.0.as_ref(), b"val-3");

        drop(kernel);
        storage.close().await.unwrap();
    }
}
