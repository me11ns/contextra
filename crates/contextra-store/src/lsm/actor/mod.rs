//! Einzelschreiber-WAL-Writer-Aktor und Applier-Task (`SPEC §6.9`, `D-79`..`D-83`, `D-89`, `D-90`, `D-97`).
//!
//! Datenfluss:
//! ```text
//! Aufrufer ──CommitRequest──▶ [WAL-Writer-Aktor] ──Arc<DurableBatch>──▶ [Applier-Task] ──▶ visible_seq + watch<CommitSeq>
//!   (slotlos, lock-frei)       FCW · CommitSeq · ChunkSlot ·            MemTable/TimeIndex,   (Publikation)
//!                              Katalog/FP · Budget · MFW5 · 1 fsync     dann CommitApplier
//! ```

mod admission;
mod applier;
mod segment;
mod writer;

pub(crate) use admission::col_prefix;
pub(crate) use applier::{apply_batch_to_memtable, apply_op_to_memtable};

use admission::{col_not_found, last_mutation};
use applier::{run_applier_task, ApplierTaskCtx};
use segment::{PrewarmHandle, PrezeroHandle};
use writer::run_wal_writer_actor;

use crate::budget::{BudgetLedger, BudgetReservation};
use crate::commit_ticket::{CommitCompleter, CommitTicket};
use crate::erasure::gate::StoreGate;
use crate::lsm::catalog_kv::ChangedRow;
use crate::lsm::catalog_state::{ActiveGenerations, CatalogState, DocState, GenerationSnapshot};
use crate::lsm::guard::LsmState;
use crate::lsm::lock_order::OrderedRwLock;
use crate::manifest::ConfirmedWal;
use crate::time_index::TimeIndex;
use crate::txn::SnapshotRegistry;
use crate::wal::mfw5::{derive_wal_key, WalCheckpoint};
use contextra_crypto::KeyManager;
use contextra_ports::erasure::KeyScope;
use contextra_ports::{Clock, CommitApplier, CommitOutcome, CommitRequest, DurableBatch, StagedOp};
use contextra_types::{
    CatalogColId, ChunkSlot, CommitSeq, ContextraError, DocKey, DurabilityMode, PoisonCauseKind,
    Result, TenantId,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};

/// Standardkapazität des gebundenen Eingangskanals vor Backpressure.
const WRITER_CHANNEL_CAP: usize = 1024;
/// Standardkapazität des gebundenen Applier-Kanals (`D-80`).
const APPLIER_CHANNEL_CAP: usize = 256;
/// Abstand zwischen zwei Budget-Versuchen eines wartenden Commits (`SB-32`).
const BUDGET_POLL: std::time::Duration = std::time::Duration::from_millis(5);
/// Empfohlene Wartezeit in `Overloaded`, nachdem `write_deadline` verstrichen ist.
const BUDGET_RETRY_AFTER_MS: u32 = 25;
/// Maximale Commits je Group-Commit-Batch (`D-04`).
pub(super) const MAX_BATCH_COMMITS: usize = 128;
/// Bytegrenze je Group-Commit-Batch (geschätzte Anfragegröße, Rückstau `D-55`).
///
/// Begrenzt den Schreibpuffer, damit ein Batch aus vielen großen Anfragen den
/// RAM nicht unbegrenzt belegt; der Rest wartet im gebundenen Eingangskanal.
pub(super) const MAX_BATCH_BYTES: u64 = 8 * 1024 * 1024;
/// Nach großen WAL-Batches wird `ctx.write_buf` auf höchstens 256 KiB geschrumpft (`B-548`).
const WAL_WRITE_BUF_SHRINK_CAP: usize = 256 * 1024;

/// Schrumpft den wiederverwendeten WAL-Schreibpuffer nach einem großen Batch (`B-548`).
pub(super) fn shrink_write_buf(buf: &mut Vec<u8>) {
    if buf.capacity() > WAL_WRITE_BUF_SHRINK_CAP {
        buf.shrink_to(WAL_WRITE_BUF_SHRINK_CAP);
    }
}

pub use crate::flush_barrier::FlushBarrierSnapshot;

/// Auslöser für den automatischen Flush (ST-18).
///
/// Der Applier signalisiert, sobald die aktive MemTable `limit_bytes` erreicht. `Notify`
/// speichert höchstens eine Erlaubnis: Mehrere Signale vor dem nächsten Flush fallen zu
/// einem zusammen, es entsteht keine Warteschlange.
#[derive(Clone)]
pub(crate) struct FlushTrigger {
    pub(crate) notify: Arc<tokio::sync::Notify>,
    pub(crate) limit_bytes: usize,
    pub(crate) max_wal_bytes: u64,
}

/// Konfigurations- und Initialparameter für den WAL-Writer-Aktor beim Store-Start.
pub struct ActorInit {
    /// Neuschreib-Reserve (`D-98`).
    pub(crate) reserve: Arc<crate::lsm::reserve::EraseReserve>,
    pub data_dir: PathBuf,
    pub durability_mode: DurabilityMode,
    pub max_segment_bytes: u64,
    pub key_manager: Option<Arc<KeyManager>>,
    pub clock: Arc<dyn Clock>,
    pub entropy: Arc<dyn crate::key_source::KeyMaterialSource>,
    pub applier: Arc<dyn CommitApplier>,
    pub state: Arc<OrderedRwLock<LsmState>>,
    /// Atomare Schnappschuss-Sicht des Lesepfads (`E-1`); `None` in isolierten Actor-Tests.
    pub(crate) read_view: Option<crate::lsm::ops::read::ReadViewSlot>,
    pub snapshots: Arc<SnapshotRegistry>,
    pub budget: Arc<BudgetLedger>,
    pub initial_seq: CommitSeq,
    pub initial_time_index: TimeIndex,
    /// So viele Einträge von [`Self::initial_time_index`] stehen schon in Katalogzeilen.
    pub(crate) persisted_time_entries: usize,
    /// Fristuhr des Stores für das Alter der MemTables (`B-593`).
    pub(crate) deadline_clock: Arc<crate::compaction::deadline::DeadlineClock>,
    pub active_seg_id: u32,
    pub active_seg_path: PathBuf,
    pub active_seg_offset: u64,
    pub active_header_written: bool,
    pub initial_prev_tag: [u8; 16],
    /// Hier meldet der Writer jede mit `fsync` bestätigte Grenze.
    pub(crate) confirmed_wal: Arc<ConfirmedWal>,
    /// Katalogzustand aus Snapshot und Replay (ST-05).
    pub initial_catalog_state: CatalogState,
    /// Generationsstand der Compaction (`B-599`); der Applier schreibt ihn je Flush-Barriere fort.
    pub(crate) active_generations: ActiveGenerations,
    /// Wie lange [`Mfw5PipelineHandle::submit`] auf freies Schreibbudget wartet (SPEC §9.1).
    pub write_deadline: std::time::Duration,
    /// Einziger Weg für Hintergrund-Tasks (Writer, Applier, Reaper); hält die Verzeichnissperre.
    pub(crate) spawner: crate::lsm::lifetime::StoreSpawner,
    /// Erasure-Gate: jede Zulassung prüft die Zielschlüssel (ST-11).
    pub(crate) gate: Arc<StoreGate>,
    /// Dateisystem für WAL-Segmente (ST-15).
    pub(crate) io: crate::io_seam::StoreIo,
    /// Strict-Mode (`INCOMPAT_SEALED_SINCE_GENESIS`, `AP3-8`): weist unversiegelte
    /// Chunks, Records und Manifeste im Aktor mit `CryptoError::IntegrityViolation` ab.
    pub sealed_since_genesis: bool,
    /// Signal an die Flush-Schleife; `None` = kein automatischer Flush (Unit-Tests).
    pub(crate) flush_trigger: Option<FlushTrigger>,
    #[cfg(feature = "fault-injection")]
    pub faults: crate::wal::WalFaults,
}

pub use crate::segments::ViewFreeze;

pub(super) enum WriterCmd {
    Commit {
        req: CommitRequest,
        /// Vorab reserviertes Schreibbudget; Ablehnung oder Abbruch geben es per `Drop` frei.
        reservation: BudgetReservation,
        /// `0-tokio`-Abschlusssignal (`B-541`); Drop ohne Abschluss meldet fail-closed `DurabilityOutcomeUnknown`.
        completer: CommitCompleter,
    },
    FlushBarrier {
        views: ViewFreeze,
        /// Gelöschte Schlüssel: Ausgeblendete Quellen darunter verlassen den Katalog, bevor
        /// er eingefroren wird (`D-222` Nr. 2).
        erased: Option<KeyScope>,
        reply: oneshot::Sender<Result<FlushBarrierSnapshot>>,
    },
    SetReadOnlyDegraded {
        degraded: bool,
    },
    /// Stand einer Collection für Phase A von `compact` (WPS-10).
    StageInfo {
        tenant: TenantId,
        col: CatalogColId,
        reply: oneshot::Sender<Result<StageInfo>>,
    },
    /// Quellendatensatz eines Dokuments (`B-20`).
    RetiredSeqs {
        tenant: TenantId,
        col: CatalogColId,
        slots: Vec<ChunkSlot>,
        reply: oneshot::Sender<Result<Vec<Option<CommitSeq>>>>,
    },
    SourceInfo {
        tenant: TenantId,
        col: CatalogColId,
        doc_key: DocKey,
        reply: oneshot::Sender<Result<Option<DocState>>>,
    },
    /// Markiert eine nicht aktive Quelle als physisch entfernt (`B-20`).
    MarkSourcePurged {
        tenant: TenantId,
        col: CatalogColId,
        doc_key: DocKey,
        reply: oneshot::Sender<Result<()>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<()>>,
    },
}

/// Stand einer Collection im Aktor zum Zeitpunkt der Anfrage (WPS-10).
pub(crate) use crate::flush_barrier::StageInfo;

pub(super) enum ApplierMsg {
    Batch {
        batch: Arc<DurableBatch>,
        reservation: BudgetReservation,
        completer: CommitCompleter,
    },
    FlushBarrier {
        cut_seq: CommitSeq,
        views: ViewFreeze,
        /// Geänderte Katalogzeilen (`B-585`).
        catalog_rows: Vec<ChangedRow>,
        /// Generationsstand zu `cut_seq` (`B-599`).
        generations: GenerationSnapshot,
        wal_checkpoint: WalCheckpoint,
        sealed_wal_path: Option<PathBuf>,
        reply: oneshot::Sender<Result<FlushBarrierSnapshot>>,
    },
    /// Antwort auf [`WriterCmd::StageInfo`] nach allen zuvor gesendeten Batches.
    StageBarrier {
        info: StageInfo,
        reply: oneshot::Sender<Result<StageInfo>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<()>>,
    },
}

/// Adaptive Gruppenbildung für WAL-Commits (`D-208 §4.5`, S-05).
///
/// Sammelt nur bei echter Nebenläufigkeit (`in_flight >= min_siblings`) und nie für P0
/// oder Einzelschreiber (`0 µs` Wartezeit). Die Wartezeit skaliert mit der EWMA der
/// gemessenen `fdatasync`-Dauer und ist profilabhängig nach oben begrenzt.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AdaptiveBatchPolicy {
    ewma_sync_us: u64,
    max_delay_us: u64,
    min_siblings: usize,
}

impl AdaptiveBatchPolicy {
    pub(crate) fn for_profile(profile: contextra_types::DeploymentProfile) -> Self {
        let max_delay_us = match profile {
            contextra_types::DeploymentProfile::Micro => 1_500,
            contextra_types::DeploymentProfile::Edge
            | contextra_types::DeploymentProfile::Standard
            | contextra_types::DeploymentProfile::Regulated => 300,
        };
        Self {
            ewma_sync_us: 0,
            max_delay_us,
            min_siblings: 2,
        }
    }

    pub(crate) fn record_sync_us(&mut self, sample_us: u64) {
        if sample_us == 0 {
            return;
        }
        if self.ewma_sync_us == 0 {
            self.ewma_sync_us = sample_us;
        } else {
            self.ewma_sync_us = self
                .ewma_sync_us
                .saturating_mul(7)
                .saturating_add(sample_us)
                / 8;
        }
    }

    /// Wartezeit in Mikrosekunden: `0` für P0 und Einzelschreiber (`in_flight < min_siblings`).
    pub(crate) fn delay_us(&self, in_flight: usize, is_p0: bool) -> u64 {
        if is_p0 || in_flight < self.min_siblings || self.max_delay_us == 0 {
            return 0;
        }
        (self.ewma_sync_us / 4).min(self.max_delay_us)
    }
}

struct InFlightGuard(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Handle auf die laufende `V3`-Commit-Pipeline (`WAL-Writer-Aktor -> Applier-Task`).
#[derive(Clone)]
pub struct Mfw5PipelineHandle {
    reserve: Arc<crate::lsm::reserve::EraseReserve>,
    tx: mpsc::Sender<WriterCmd>,
    visible_seq: Arc<AtomicU64>,
    visible_watch_rx: watch::Receiver<CommitSeq>,
    snapshots: Arc<SnapshotRegistry>,
    budget: Arc<BudgetLedger>,
    clock: Arc<dyn Clock>,
    write_deadline: std::time::Duration,
    flush_notify: Option<Arc<tokio::sync::Notify>>,
    poisoned_code: Arc<AtomicU8>,
    read_only_degraded: Arc<AtomicBool>,
    time_index: Arc<parking_lot::RwLock<TimeIndex>>,
    applier: Arc<dyn CommitApplier>,
    in_flight_commits: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(feature = "fault-injection")]
    pub(crate) faults: crate::wal::WalFaults,
}

impl std::fmt::Debug for Mfw5PipelineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mfw5PipelineHandle")
            .field("visible_seq", &self.visible_seq.load(Ordering::Relaxed))
            .field("poisoned", &self.is_poisoned())
            .field("read_only_degraded", &self.is_read_only_degraded())
            .finish()
    }
}

impl Mfw5PipelineHandle {
    /// Startet WAL-Writer-Aktor und Applier-Task aus dem wiederhergestellten Startzustand.
    pub fn spawn(init: ActorInit) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<WriterCmd>(WRITER_CHANNEL_CAP);
        let (apply_tx, apply_rx) = mpsc::channel::<ApplierMsg>(APPLIER_CHANNEL_CAP);

        let visible_seq = Arc::new(AtomicU64::new(init.initial_seq.as_u64()));
        let (visible_watch_tx, visible_watch_rx) = watch::channel(init.initial_seq);
        let poisoned_code = Arc::new(AtomicU8::new(0));
        let read_only_degraded = Arc::new(AtomicBool::new(false));
        let seed_unix_ms = init
            .initial_time_index
            .entries()
            .last()
            .map_or(0, |&(ts, _)| ts);
        let time_index = Arc::new(parking_lot::RwLock::new(init.initial_time_index));

        #[cfg(feature = "fault-injection")]
        let handle_faults = init.faults.clone();

        let clock = Arc::clone(&init.clock);
        let flush_notify = init.flush_trigger.as_ref().map(|t| Arc::clone(&t.notify));

        // Starte Applier-Task (einziger Schreiber für MemTable, TimeIndex, CommitApplier, visible_seq).
        let applier_task_ctx = ApplierTaskCtx {
            state: Arc::clone(&init.state),
            read_view: init.read_view.clone(),
            time_index: Arc::clone(&time_index),
            applier: Arc::clone(&init.applier),
            active_generations: init.active_generations,
            visible_seq: Arc::clone(&visible_seq),
            visible_watch_tx,
            poisoned_code: Arc::clone(&poisoned_code),
            flush_trigger: init.flush_trigger.clone(),
            budget: Arc::clone(&init.budget),
            persisted_time_entries: init.persisted_time_entries,
            deadline_clock: init.deadline_clock,
        };
        init.spawner
            .spawn(run_applier_task(apply_rx, applier_task_ctx));

        // D-103: Wartungstakt (alle 1 s) widerruft abgelaufene Snapshot-Registrierungen
        // (max_pin_age = 60 s). Das Alter misst die Registry mit ihrer injizierten Uhr.
        #[cfg(not(contextra_loom))]
        {
            let reaper_snapshots = Arc::clone(&init.snapshots);
            let reaper_shutdown = visible_watch_rx.clone();
            let cancel = init.spawner.cancel_token();
            init.spawner.spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        _ = ticker.tick() => {}
                    }
                    if reaper_shutdown.has_changed().is_err() {
                        break;
                    }
                    let reaped = reaper_snapshots.reap_expired_now();
                    if !reaped.is_empty() {
                        tracing::warn!(
                            count = reaped.len(),
                            "D-103: abgelaufene Snapshots widerrufen"
                        );
                    }
                }
            });
        }

        // Starte WAL-Writer-Aktor (einziger Schreiber für WAL, CommitSeq, ChunkSlot, FCW, Katalog, FP).
        let next_seq = init
            .initial_seq
            .next()
            .ok_or_else(|| ContextraError::InvalidSequenceNumber(init.initial_seq.as_u64()))?;
        let mut boot_random = [0u8; 8];
        init.entropy.fill_key_bytes(&mut boot_random)?;

        let wal_key = init
            .key_manager
            .as_deref()
            .map(derive_wal_key)
            .transpose()?;

        let in_flight_commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let writer_ctx = WalWriterActorCtx {
            rx,
            apply_tx,
            data_dir: init.data_dir,
            durability_mode: init.durability_mode,
            max_segment_bytes: init.max_segment_bytes.max(4096),
            wal_key,
            clock: init.clock,
            entropy: init.entropy,
            poisoned_code: Arc::clone(&poisoned_code),
            read_only_degraded: Arc::clone(&read_only_degraded),
            next_seq,
            last_unix_ms: seed_unix_ms,
            seg_id: init.active_seg_id,
            seg_path: init.active_seg_path,
            seg_offset: init.active_seg_offset,
            durable_to: init.active_seg_offset,
            confirmed_wal: init.confirmed_wal,
            preallocated_len: init.active_seg_offset,
            header_written: init.active_header_written,
            seg_file: None,
            write_buf: Vec::new(),
            prev_tag: init.initial_prev_tag,
            boot_random,
            frame_counter: 0,
            catalog: init.initial_catalog_state,
            col_mutation: BTreeMap::new(),
            mutation_floor: init.initial_seq,
            gate: init.gate,
            io: init.io,
            sealed_since_genesis: init.sealed_since_genesis,
            spawner: init.spawner.clone(),
            reserve: Arc::clone(&init.reserve),
            synced_prealloc: init.active_seg_offset,
            next_prewarmed: None,
            bg_prezero: None,
            in_flight_commits: Arc::clone(&in_flight_commits),
            batch_policy: AdaptiveBatchPolicy::for_profile(
                contextra_types::DeploymentProfile::default(),
            ),
            #[cfg(feature = "fault-injection")]
            faults: init.faults,
        };
        init.spawner.spawn(run_wal_writer_actor(writer_ctx));

        Ok(Self {
            reserve: init.reserve,
            tx,
            visible_seq,
            visible_watch_rx,
            snapshots: init.snapshots,
            budget: init.budget,
            clock,
            write_deadline: init.write_deadline,
            flush_notify,
            poisoned_code,
            read_only_degraded,
            time_index,
            applier: init.applier,
            in_flight_commits,
            #[cfg(feature = "fault-injection")]
            faults: handle_faults,
        })
    }

    /// Übergibt einen [`CommitRequest`] und liefert ein dreiwertiges [`CommitOutcome`] (`D-89`).
    ///
    /// Abbruch der zurückgegebenen Future nach Einreihen bricht Schreiben/Anwenden/Publikation nicht ab (`I-6`).
    pub async fn submit(&self, req: CommitRequest) -> CommitOutcome {
        self.in_flight_commits.fetch_add(1, Ordering::AcqRel);
        let _in_flight = InFlightGuard(Arc::clone(&self.in_flight_commits));
        let reservation = match self.reserve_budget(&req).await {
            Ok(reservation) => reservation,
            Err(err) => return CommitOutcome::Rejected(err),
        };
        let (ticket, completer) = CommitTicket::pair();
        if self
            .tx
            .send(WriterCmd::Commit {
                req,
                reservation,
                completer,
            })
            .await
            .is_err()
        {
            return CommitOutcome::Rejected(ContextraError::Poisoned {
                cause: decode_poison_code(self.poisoned_code.load(Ordering::Acquire)),
            });
        }
        ticket.await
    }

    /// Backpressure (`D-90`, SPEC §9.1, `SB-32`): reserviert das Schreibbudget **außerhalb**
    /// des Aktors, damit Löschungen und Barrieren nie hinter einem Wartenden stehen. Jede
    /// Ablehnung weckt den Flush; nach `write_deadline` kommt `Overloaded`. Ein Abbruch der
    /// Future hinterlässt nichts, die Reservierung ist RAII.
    async fn reserve_budget(&self, req: &CommitRequest) -> Result<BudgetReservation> {
        let bytes = estimate_request_bytes(req);
        let limit = self.budget.write_share_bytes();
        if bytes > limit {
            return Err(ContextraError::InvalidInput(format!(
                "commit needs about {bytes} bytes, the write budget is {limit} bytes; raise max_ram_mb or split the batch"
            ).into()));
        }
        let deadline_nanos = u64::try_from(self.write_deadline.as_nanos()).unwrap_or(u64::MAX);
        let deadline = self.clock.monotonic_nanos().saturating_add(deadline_nanos);
        loop {
            // Zustände, in denen Warten nichts ändert.
            if self.is_poisoned() {
                return Err(ContextraError::Poisoned {
                    cause: decode_poison_code(self.poisoned_code.load(Ordering::Acquire)),
                });
            }
            if self.is_read_only_degraded() && !is_delete_only(req) {
                return Err(ContextraError::ReadOnlyDegraded);
            }
            match self.budget.try_reserve_write(bytes, BUDGET_RETRY_AFTER_MS) {
                Ok(reservation) => return Ok(reservation),
                Err(err) => {
                    if let Some(notify) = &self.flush_notify {
                        notify.notify_one();
                    }
                    if self.clock.monotonic_nanos() >= deadline {
                        return Err(err);
                    }
                }
            }
            tokio::time::sleep(BUDGET_POLL).await;
        }
    }

    /// Synchronisiert eine `FlushBarrier` durch WAL-Writer -> Applier (`V4`, `D-80`).
    pub async fn flush_barrier(&self, views: ViewFreeze) -> Result<FlushBarrierSnapshot> {
        self.send_flush_barrier(views, None).await
    }

    /// Zyklenfreies Handle für `StoreDeps` (`erasure/` ohne Kante nach `lsm::actor`).
    pub(crate) fn flush_barrier_handle(&self) -> crate::flush_barrier::FlushBarrierHandle {
        let h_barrier = self.clone();
        let h_source = self.clone();
        let h_stage = self.clone();
        let h_submit = self.clone();
        let h_degraded = self.clone();
        crate::flush_barrier::FlushBarrierHandle::new(
            Arc::clone(&self.visible_seq),
            Arc::clone(&self.poisoned_code),
            Arc::clone(&self.read_only_degraded),
            Arc::clone(&self.budget),
            Arc::clone(&self.snapshots),
            crate::flush_barrier::FlushBarrierCallbacks {
                send_barrier: Arc::new(move |views, erased| {
                    let h = h_barrier.clone();
                    Box::pin(async move { h.send_flush_barrier(views, erased).await })
                }),
                source_info: Arc::new(move |tenant, col, doc_key| {
                    let h = h_source.clone();
                    Box::pin(async move { h.source_info(tenant, col, doc_key).await })
                }),
                stage_info: Arc::new(move |tenant, col| {
                    let h = h_stage.clone();
                    Box::pin(async move { h.stage_info(tenant, col).await })
                }),
                submit: Arc::new(move |req| {
                    let h = h_submit.clone();
                    Box::pin(async move { h.submit(req).await })
                }),
                set_read_only_degraded: Arc::new(move |val| {
                    let h = h_degraded.clone();
                    Box::pin(async move { h.set_read_only_degraded(val).await })
                }),
                decode_poison: |code| ContextraError::Poisoned {
                    cause: decode_poison_code(code),
                },
            },
        )
    }

    async fn send_flush_barrier(
        &self,
        views: ViewFreeze,
        erased: Option<KeyScope>,
    ) -> Result<FlushBarrierSnapshot> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(WriterCmd::FlushBarrier {
                views,
                erased,
                reply: reply_tx,
            })
            .await
            .map_err(|_| ContextraError::Poisoned {
                cause: decode_poison_code(self.poisoned_code.load(Ordering::Acquire)),
            })?;
        reply_rx.await.map_err(|_| ContextraError::Poisoned {
            cause: decode_poison_code(self.poisoned_code.load(Ordering::Acquire)),
        })?
    }

    /// Fragt den Stand einer Collection ab (Phase A von `compact`, WPS-10). Bei Erfolg ist
    /// `visible_seq >= last_mutation`.
    pub(crate) async fn stage_info(
        &self,
        tenant: TenantId,
        col: CatalogColId,
    ) -> Result<StageInfo> {
        let poisoned = || ContextraError::Poisoned {
            cause: decode_poison_code(self.poisoned_code.load(Ordering::Acquire)),
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(WriterCmd::StageInfo {
                tenant,
                col,
                reply: reply_tx,
            })
            .await
            .map_err(|_| poisoned())?;
        reply_rx.await.map_err(|_| poisoned())?
    }

    /// Quellendatensatz (`aktiv | retired | purged`, Slots) eines Dokuments (`B-20`).
    pub(crate) async fn source_info(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: DocKey,
    ) -> Result<Option<DocState>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(WriterCmd::SourceInfo {
                tenant,
                col,
                doc_key,
                reply: reply_tx,
            })
            .await
            .map_err(|_| self.poisoned_error())?;
        reply_rx.await.map_err(|_| self.poisoned_error())?
    }

    /// Beginn der Löschfrist je Slot in Unix-Millisekunden (`INV-DELETE-5`).
    pub(crate) async fn retired_at_unix_ms(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        slots: Vec<ChunkSlot>,
    ) -> Result<Vec<Option<u64>>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(WriterCmd::RetiredSeqs {
                tenant,
                col,
                slots,
                reply: reply_tx,
            })
            .await
            .map_err(|_| self.poisoned_error())?;
        let seqs = reply_rx.await.map_err(|_| self.poisoned_error())??;
        let time_index = self.time_index.read();
        Ok(seqs
            .into_iter()
            .map(|seq| seq.and_then(|seq| time_index.unix_ms_at(seq)))
            .collect())
    }

    /// Markiert eine weich gelöschte Quelle als physisch entfernt (`B-20`).
    pub(crate) async fn mark_source_purged(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: DocKey,
    ) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(WriterCmd::MarkSourcePurged {
                tenant,
                col,
                doc_key,
                reply: reply_tx,
            })
            .await
            .map_err(|_| self.poisoned_error())?;
        reply_rx.await.map_err(|_| self.poisoned_error())?
    }

    fn poisoned_error(&self) -> ContextraError {
        ContextraError::Poisoned {
            cause: decode_poison_code(self.poisoned_code.load(Ordering::Acquire)),
        }
    }

    /// Setzt/entfernt `ReadOnlyDegraded` (z. B. nach ENOSPC bei Flush/Compaction, `I-8`, `R-10`).
    pub async fn set_read_only_degraded(&self, degraded: bool) {
        self.read_only_degraded.store(degraded, Ordering::Release);
        if degraded {
            release_reserve(&self.reserve).await;
        }
        // Aktor beendet: das Flag ist oben bereits gesetzt, mehr ist nicht zu tun.
        if self
            .tx
            .send(WriterCmd::SetReadOnlyDegraded { degraded })
            .await
            .is_err()
        {}
    }

    /// Beendet WAL-Writer und Applier geordnet und wartet deren Drain ab.
    pub async fn shutdown(&self) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(WriterCmd::Shutdown { reply: reply_tx })
            .await
            .is_err()
        {
            return Ok(());
        }
        match reply_rx.await {
            Ok(res) => res,
            Err(_) => Ok(()),
        }
    }

    /// Atomarer Snapshot-Pin unter `active.lock()` (`I-4`, Loom **L1**).
    pub fn pin_current(&self) -> crate::txn::SnapshotGuard {
        self.snapshots.pin_current(&self.visible_seq)
    }

    /// `gc_horizon(&visible_seq)` unter `active.lock()` (`I-4`).
    pub fn gc_horizon(&self) -> u64 {
        self.snapshots.gc_horizon(&self.visible_seq)
    }

    /// Rohreferenz auf `visible_seq` (nur für `SnapshotRegistry::pin_current`).
    pub fn visible_atomic(&self) -> &AtomicU64 {
        &self.visible_seq
    }

    /// Aktuell publizierte `CommitSeq` (`Ordering::Acquire`).
    pub fn visible_seq_u64(&self) -> u64 {
        self.visible_seq.load(Ordering::Acquire)
    }

    /// Watch-Empfänger auf publizierte [`CommitSeq`]s (`SPEC §6.9` Schritt 4).
    pub fn watch_visible(&self) -> watch::Receiver<CommitSeq> {
        self.visible_watch_rx.clone()
    }

    /// Übersetzt einen Unix-Zeitstempel deterministisch in `CommitSeq` (`T-15`).
    pub fn resolve_time_at(&self, unix_ms: u64) -> Option<CommitSeq> {
        self.time_index.read().resolve_at_or_before(unix_ms)
    }

    /// `Err(Poisoned)`, sobald vergiftet (ST-06).
    pub fn ensure_unpoisoned(&self) -> Result<()> {
        ensure_unpoisoned(&self.poisoned_code)
    }

    /// Prüft auf irreversibles Poison (`I-7`).
    pub fn is_poisoned(&self) -> bool {
        self.poisoned_code.load(Ordering::Acquire) != 0
    }

    /// Gespeicherte Poison-Ursache (erste gewinnt), `None` solange unvergiftet.
    pub fn poison_cause(&self) -> Option<PoisonCauseKind> {
        match self.poisoned_code.load(Ordering::Acquire) {
            0 => None,
            code => Some(decode_poison_code(code)),
        }
    }

    /// Prüft auf `ReadOnlyDegraded` (`I-8`).
    pub fn is_read_only_degraded(&self) -> bool {
        self.read_only_degraded.load(Ordering::Acquire)
    }

    /// Zugriff auf den lock-freien `BudgetLedger`.
    pub fn budget(&self) -> &Arc<BudgetLedger> {
        &self.budget
    }

    /// Zugriff auf den injizierten `CommitApplier`.
    pub fn applier(&self) -> &Arc<dyn CommitApplier> {
        &self.applier
    }
}

/// Beantwortet einen Oneshot; ein bereits verschwundener Empfänger ist kein Fehler (`I-6`).
pub(super) fn send_reply<T>(tx: oneshot::Sender<T>, value: T) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "D-93/receiver-gone: Aufrufer hat die Future abgebrochen; Commit bleibt gültig (I-6)"
    )]
    let _ = tx.send(value);
}

/// Setzt Poison genau einmal; die erste Ursache bleibt erhalten (`I-7`).
pub(super) fn poison_once(code: &AtomicU8, cause: PoisonCauseKind) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "D-93/none-is-meaning: Fehlschlag heißt bereits vergiftet, erste Ursache gewinnt"
    )]
    let _ = code.compare_exchange(
        0,
        encode_poison_code(cause),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

#[allow(deprecated)] // `HmacChainDiverged` bleibt dekodierbar (SB-16).
fn encode_poison_code(cause: PoisonCauseKind) -> u8 {
    match cause {
        PoisonCauseKind::FsyncFailed => 1,
        PoisonCauseKind::WriteFailed => 2,
        PoisonCauseKind::TruncateFailed => 3,
        PoisonCauseKind::HmacChainDiverged => 4,
        PoisonCauseKind::TornWrite => 5,
        PoisonCauseKind::ApplyInvariantViolated => 6,
        _ => 1,
    }
}

/// `Err(Poisoned)`, sobald der Store vergiftet ist (ST-06): Flush, Rotation und Löschen
/// dürfen danach nichts mehr am Verzeichnis ändern, das WAL bleibt die Beweislage.
pub(crate) fn ensure_unpoisoned(code: &AtomicU8) -> Result<()> {
    match code.load(Ordering::Acquire) {
        0 => Ok(()),
        c => Err(ContextraError::Poisoned {
            cause: decode_poison_code(c),
        }),
    }
}

#[allow(deprecated)] // `HmacChainDiverged` bleibt dekodierbar (SB-16).
pub(super) fn decode_poison_code(code: u8) -> PoisonCauseKind {
    match code {
        2 => PoisonCauseKind::WriteFailed,
        3 => PoisonCauseKind::TruncateFailed,
        4 => PoisonCauseKind::HmacChainDiverged,
        5 => PoisonCauseKind::TornWrite,
        6 => PoisonCauseKind::ApplyInvariantViolated,
        _ => PoisonCauseKind::FsyncFailed,
    }
}

pub(super) struct WalWriterActorCtx {
    pub(super) reserve: Arc<crate::lsm::reserve::EraseReserve>,
    /// Bis hier ist die Vorabfüllung synchronisiert; liegt [`Self::preallocated_len`] darüber,
    /// braucht der nächste Commit `sync_all`.
    pub(super) synced_prealloc: u64,
    pub(super) rx: mpsc::Receiver<WriterCmd>,
    /// Startet Vornullung und Pre-Warming. Sein Abbruch-Token schließt den Eingang; bereits
    /// angenommene Befehle laufen zu Ende.
    pub(super) spawner: crate::lsm::lifetime::StoreSpawner,
    pub(super) apply_tx: mpsc::Sender<ApplierMsg>,
    pub(super) data_dir: PathBuf,
    pub(super) durability_mode: DurabilityMode,
    pub(super) max_segment_bytes: u64,
    /// Einmal beim Spawn aus dem Store-DEK abgeleiteter WAL-Domänenschlüssel (`B-304`, `Domain::Wal`).
    pub(super) wal_key: Option<KeyManager>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) entropy: Arc<dyn crate::key_source::KeyMaterialSource>,
    pub(super) poisoned_code: Arc<AtomicU8>,
    pub(super) read_only_degraded: Arc<AtomicBool>,
    pub(super) next_seq: CommitSeq,
    pub(super) last_unix_ms: u64,
    pub(super) seg_id: u32,
    pub(super) seg_path: PathBuf,
    pub(super) seg_offset: u64,
    /// Bis hier ist das aktive Segment mit `fsync` bestätigt (`B-551`). Beim Fortsetzen das
    /// ganze Segment: Das Öffnen schreibt es dauerhaft neu.
    pub(super) durable_to: u64,
    pub(super) confirmed_wal: Arc<ConfirmedWal>,
    pub(super) preallocated_len: u64,
    pub(super) header_written: bool,
    /// Offenes Schreib-Handle des aktiven Segments (`I-STO-11`): einmal je Segment
    /// geöffnet, bei Rotation oder Schreibfehler verworfen.
    pub(super) seg_file: Option<Arc<dyn contextra_ports::VfsFile>>,
    /// Wiederverwendeter Schreibpuffer für Header und Frames eines Batches.
    pub(super) write_buf: Vec<u8>,
    pub(super) prev_tag: [u8; 16],
    pub(super) boot_random: [u8; 8],
    pub(super) frame_counter: u32,
    pub(super) catalog: CatalogState,
    /// Letzte zugelassene Mutation je Collection (WPS-10). Nicht persistiert: Nach einem
    /// Neustart gilt für jede Collection [`Self::mutation_floor`], Stages aus einem früheren
    /// Lauf sind damit ungültig.
    pub(super) col_mutation: BTreeMap<(TenantId, CatalogColId), CommitSeq>,
    /// Start-Seq des Aktors; Untergrenze für [`Self::col_mutation`].
    pub(super) mutation_floor: CommitSeq,
    pub(super) gate: Arc<StoreGate>,
    pub(super) io: crate::io_seam::StoreIo,
    /// Strict-Mode (`INCOMPAT_SEALED_SINCE_GENESIS`, `AP3-8`).
    pub(super) sealed_since_genesis: bool,
    /// Hintergrund-Pre-Warming für das nächste WAL-Segment (`B-544`), eliminiert 1-MiB-Stalls
    /// im Commit-Hotpath beim Segmentwechsel.
    next_prewarmed: Option<(u32, PrewarmHandle)>,
    /// Hintergrund-Vornullung des nächsten 1-MiB-Blocks im aktiven WAL-Segment (S-05).
    bg_prezero: Option<(u32, u64, PrezeroHandle)>,
    pub(super) in_flight_commits: Arc<std::sync::atomic::AtomicUsize>,
    pub(super) batch_policy: AdaptiveBatchPolicy,
    #[cfg(feature = "fault-injection")]
    pub(super) faults: crate::wal::WalFaults,
}

impl WalWriterActorCtx {
    pub(super) fn poison(&self, cause: PoisonCauseKind) {
        poison_once(&self.poisoned_code, cause);
    }

    pub(super) fn is_poisoned(&self) -> bool {
        self.poisoned_code.load(Ordering::Acquire) != 0
    }

    pub(super) fn stage_info(&self, tenant: TenantId, col: CatalogColId) -> Result<StageInfo> {
        let meta = self
            .catalog
            .col(tenant, col)
            .ok_or_else(|| col_not_found(tenant, col))?;
        Ok(StageInfo {
            last_mutation: last_mutation(&self.col_mutation, self.mutation_floor, tenant, col),
            generation: meta.generation,
            docs: self.catalog.present_docs(tenant, col),
        })
    }
}

/// Synchrone Freigabe der `RESERVE`-Datei für `0-tokio`-Pfade (`M-4c`).
pub(super) fn release_reserve_sync(reserve: &crate::lsm::reserve::EraseReserve) {
    if let Err(error) = reserve.release() {
        tracing::warn!(%error, "RESERVE nicht freigebbar");
    }
}

pub(super) async fn release_reserve(reserve: &Arc<crate::lsm::reserve::EraseReserve>) {
    let reserve = Arc::clone(reserve);
    if let Err(error) = tokio::task::spawn_blocking(move || release_reserve_sync(&reserve)).await {
        tracing::warn!(%error, "Freigabe der RESERVE abgebrochen");
    }
}

pub(super) fn is_delete_only(req: &CommitRequest) -> bool {
    match req {
        CommitRequest::SubmitBatch { ops } => ops.iter().all(|op| {
            matches!(
                op,
                StagedOp::Retire { .. }
                    | StagedOp::KvDelete { .. }
                    | StagedOp::DeleteManifest { .. }
            )
        }),
        CommitRequest::DropCollection { .. } => true,
        CommitRequest::CreateCollection { .. }
        | CommitRequest::BindFingerprint { .. }
        | CommitRequest::CompactCutover { .. } => false,
    }
}

pub(super) fn estimate_request_bytes(req: &CommitRequest) -> u64 {
    match req {
        CommitRequest::CreateCollection {
            name,
            fingerprint_bytes,
            ..
        } => (64 + name.as_str().len() + fingerprint_bytes.as_ref().map_or(0, Vec::len)) as u64,
        CommitRequest::BindFingerprint {
            fingerprint_bytes, ..
        } => (64 + fingerprint_bytes.len()) as u64,
        CommitRequest::CompactCutover {
            rewritten_manifests,
            ..
        } => {
            let mut sum = 128u64;
            for (dk, _, mb) in rewritten_manifests {
                sum = sum.saturating_add(64 + dk.as_bytes().len() as u64 + mb.len() as u64);
            }
            sum
        }
        CommitRequest::DropCollection {
            name,
            intent_key,
            intent_value,
            ..
        } => (64 + name.as_str().len() + intent_key.len() + intent_value.len()) as u64,
        CommitRequest::SubmitBatch { ops } => {
            let mut sum = 32u64;
            for op in ops {
                sum = sum.saturating_add(match op {
                    StagedOp::PutChunk {
                        record_bytes,
                        vector,
                        ..
                    } => {
                        let v_bytes = vector.as_ref().map_or(0, |(_, vals)| {
                            vals.len().saturating_mul(4).saturating_add(64)
                        });
                        64 + record_bytes.len() as u64 + v_bytes as u64
                    }
                    StagedOp::PutSealedChunk {
                        record_bytes,
                        vector,
                        ..
                    } => {
                        let v_bytes = vector
                            .as_ref()
                            .map_or(0, |(_, bytes)| bytes.len().saturating_add(64));
                        64 + record_bytes.len() as u64 + v_bytes as u64
                    }
                    StagedOp::Retire { .. } => 32,
                    StagedOp::PutManifest {
                        doc_key,
                        manifest_bytes,
                        ..
                    } => 64 + doc_key.as_bytes().len() as u64 + manifest_bytes.len() as u64,
                    StagedOp::KvPut { key, value } => 48 + key.len() as u64 + value.len() as u64,
                    StagedOp::KvDelete { key } => 48 + key.len() as u64,
                    StagedOp::DeleteManifest { doc_key, .. } => {
                        48 + doc_key.as_bytes().len() as u64
                    }
                });
            }
            sum
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::segment::prezero_sync_and_advise;
    use super::*;
    use crate::memtable::MemTable;
    use bytes::Bytes;
    use contextra_ports::{
        ApplyInvariantViolation, FrozenViews, NoopCommitApplier, SystemClock, WalOp,
    };
    use contextra_types::GenerationId;
    use std::sync::atomic::AtomicUsize;

    fn test_init(
        dir: &std::path::Path,
        applier: Arc<dyn CommitApplier>,
    ) -> (ActorInit, crate::lsm::lifetime::StoreLifetime) {
        let lock = crate::util::StoreDirLock::try_acquire(dir, DurabilityMode::Synced)
            .unwrap()
            .unwrap();
        let lifetime = crate::lsm::lifetime::StoreLifetime::new(lock);
        let state = Arc::new(OrderedRwLock::new(
            crate::lsm::lock_order::RANK_STATE_RWLOCK,
            LsmState {
                memtable: Arc::new(MemTable::new()),
                immutable_memtables: Vec::new(),
            },
        ));
        let init = ActorInit {
            reserve: Arc::new(crate::lsm::reserve::EraseReserve::new(
                crate::io_seam::StoreEnv::system().io,
                dir.to_path_buf(),
                0,
            )),
            data_dir: dir.to_path_buf(),
            durability_mode: DurabilityMode::Synced,
            max_segment_bytes: 1024 * 1024,
            key_manager: None,
            clock: Arc::new(SystemClock::new()),
            entropy: Arc::new(crate::key_source::OsKeyMaterialSource),
            applier,
            state,
            read_view: None,
            snapshots: Arc::new(SnapshotRegistry::new()),
            budget: Arc::new(BudgetLedger::new(64 * 1024 * 1024)),
            initial_seq: CommitSeq::ZERO,
            initial_time_index: TimeIndex::new(),
            persisted_time_entries: 0,
            deadline_clock: Arc::new(crate::compaction::deadline::DeadlineClock::resume(
                Arc::new(contextra_testkit::ManualClock::default()),
                0,
            )),
            confirmed_wal: Arc::default(),
            active_seg_id: 1,
            active_seg_path: dir.join("wal_000001.wal"),
            active_seg_offset: 0,
            active_header_written: false,
            initial_prev_tag: [0u8; 16],
            initial_catalog_state: CatalogState::default(),
            active_generations: ActiveGenerations::default(),
            write_deadline: std::time::Duration::from_millis(50),
            spawner: lifetime.spawner(),
            gate: Arc::new(StoreGate::new()),
            io: crate::io_seam::StoreEnv::system().io,
            sealed_since_genesis: false,
            flush_trigger: None,
            #[cfg(feature = "fault-injection")]
            faults: crate::wal::WalFaults::default(),
        };
        (init, lifetime)
    }

    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test]
    async fn actor_pipeline_assigns_seq_and_slots_and_fcw_and_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let applied_count = Arc::new(AtomicUsize::new(0));
        struct CountingApplier(Arc<AtomicUsize>);
        impl CommitApplier for CountingApplier {
            fn apply_batch(
                &self,
                _batch: &DurableBatch,
            ) -> std::result::Result<(), ApplyInvariantViolation> {
                self.0.fetch_add(1, Ordering::AcqRel);
                Ok(())
            }
            fn restore(
                &self,
                _views: &contextra_ports::FrozenViews,
            ) -> contextra_types::Result<()> {
                // Testapplier ohne Segmentstand: Restore bewusst ohne Wirkung.
                Ok(())
            }

            fn freeze_at(&self, seq: CommitSeq) -> Result<FrozenViews> {
                Ok(FrozenViews {
                    seq,
                    collections: Vec::new(),
                })
            }
        }

        let (init, _lifetime) = test_init(
            dir.path(),
            Arc::new(CountingApplier(Arc::clone(&applied_count))),
        );
        let handle = Mfw5PipelineHandle::spawn(init).unwrap();

        let t = TenantId::try_new(1).unwrap();
        let col_name = contextra_types::CollectionName::try_new("docs").unwrap();
        // D-97 (b): concurrent collection creation allocates exactly one ID.
        let (o1, o2) = tokio::join!(
            handle.submit(CommitRequest::CreateCollection {
                tenant: t,
                name: col_name.clone(),
                expected_dim: None,
                fingerprint_bytes: None,
            }),
            handle.submit(CommitRequest::CreateCollection {
                tenant: t,
                name: col_name,
                expected_dim: None,
                fingerprint_bytes: None,
            }),
        );
        assert!(matches!(o1, CommitOutcome::Committed(_)));
        assert!(matches!(o2, CommitOutcome::Committed(_)));

        // D-97 (a): first BindFingerprint wins, mismatch gets ModelMismatch!
        let c = CatalogColId(1);
        assert!(matches!(
            handle
                .submit(CommitRequest::BindFingerprint {
                    tenant: t,
                    col: c,
                    dim: 4,
                    fingerprint_bytes: Bytes::from_static(b"fp-a"),
                })
                .await,
            CommitOutcome::Committed(_)
        ));
        let conflict = handle
            .submit(CommitRequest::BindFingerprint {
                tenant: t,
                col: c,
                dim: 4,
                fingerprint_bytes: Bytes::from_static(b"fp-b"),
            })
            .await;
        assert!(
            matches!(
                conflict,
                CommitOutcome::Rejected(ContextraError::ModelMismatch(_))
            ),
            "{conflict:?}"
        );

        // PutChunk + PutManifest FCW (`I-2`, `D-83`)
        let dk = contextra_types::DocKey::try_new(b"d1".to_vec()).unwrap();
        let ok1 = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![
                    StagedOp::PutChunk {
                        tenant: t,
                        col: c,
                        record_bytes: Bytes::from_static(b"r0"),
                        vector: Some((4, vec![1.0, 0.0, 0.0, 0.0])),
                    },
                    StagedOp::PutManifest {
                        tenant: t,
                        col: c,
                        expected_version: None,
                        doc_key: dk.clone(),
                        manifest_bytes: Bytes::from_static(b"m1"),
                    },
                ],
            })
            .await;
        assert!(matches!(ok1, CommitOutcome::Committed(_)));

        // Zweiter Writer mit veralteter `expected_version: None` -> Rejected(Conflict)
        let fcw_err = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::PutManifest {
                    tenant: t,
                    col: c,
                    expected_version: None,
                    doc_key: dk,
                    manifest_bytes: Bytes::from_static(b"m2"),
                }],
            })
            .await;
        assert!(
            matches!(
                fcw_err,
                CommitOutcome::Rejected(ContextraError::Conflict(_))
            ),
            "{fcw_err:?}"
        );

        // Retire out-of-range slot -> Rejected(InvalidInput)
        let bad_retire = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::Retire {
                    tenant: t,
                    col: c,
                    gen: GenerationId(0),
                    slot: ChunkSlot(999),
                }],
            })
            .await;
        assert!(
            matches!(
                bad_retire,
                CommitOutcome::Rejected(ContextraError::InvalidInput(_))
            ),
            "{bad_retire:?}"
        );

        // PutChunk wrong vector dimension against bound fingerprint (dim=4) -> Rejected(EmbeddingDimensionMismatch)
        let bad_dim = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::PutChunk {
                    tenant: t,
                    col: c,
                    record_bytes: Bytes::from_static(b"r_bad"),
                    vector: Some((2, vec![1.0, 2.0])),
                }],
            })
            .await;
        assert!(
            matches!(
                bad_dim,
                CommitOutcome::Rejected(ContextraError::EmbeddingDimensionMismatch {
                    expected: 4,
                    got: 2
                })
            ),
            "{bad_dim:?}"
        );

        // DeleteManifest + re-insert must NOT reset version to 1 (ABA prevention)
        let dk2 = contextra_types::DocKey::try_new(b"d_aba".to_vec()).unwrap();
        assert!(matches!(
            handle
                .submit(CommitRequest::SubmitBatch {
                    ops: vec![StagedOp::PutManifest {
                        tenant: t,
                        col: c,
                        expected_version: None,
                        doc_key: dk2.clone(),
                        manifest_bytes: Bytes::from_static(b"v1"),
                    }],
                })
                .await,
            CommitOutcome::Committed(_)
        ));
        assert!(matches!(
            handle
                .submit(CommitRequest::SubmitBatch {
                    ops: vec![StagedOp::DeleteManifest {
                        tenant: t,
                        col: c,
                        expected_version: 1,
                        doc_key: dk2.clone(),
                    }],
                })
                .await,
            CommitOutcome::Committed(_)
        ));
        assert!(matches!(
            handle
                .submit(CommitRequest::SubmitBatch {
                    ops: vec![StagedOp::PutManifest {
                        tenant: t,
                        col: c,
                        expected_version: None,
                        doc_key: dk2.clone(),
                        manifest_bytes: Bytes::from_static(b"v2"),
                    }],
                })
                .await,
            CommitOutcome::Committed(_)
        ));
        // Now version is 2, so expected_version: Some(1) MUST fail with Conflict!
        let aba_check = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::PutManifest {
                    tenant: t,
                    col: c,
                    expected_version: Some(1),
                    doc_key: dk2,
                    manifest_bytes: Bytes::from_static(b"stale"),
                }],
            })
            .await;
        assert!(
            matches!(
                aba_check,
                CommitOutcome::Rejected(ContextraError::Conflict(_))
            ),
            "{aba_check:?}"
        );

        // I-6 / T-OUT-4: Abbruch der Aufrufer-Future nach Einreihen bricht Commit nicht ab!
        let mut watch = handle.watch_visible();
        let target_before = *watch.borrow();
        let (ticket, completer) = CommitTicket::pair();
        let reservation = handle.budget.try_reserve_write(64, 25).unwrap();
        handle
            .tx
            .send(WriterCmd::Commit {
                reservation,
                req: CommitRequest::SubmitBatch {
                    ops: vec![StagedOp::KvPut {
                        key: Bytes::from_static(b"k_cancel"),
                        value: Bytes::from_static(b"v_cancel"),
                    }],
                },
                completer,
            })
            .await
            .expect("enqueue commit before caller drops handle");
        drop(ticket);

        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            watch.wait_for(|seq| *seq > target_before),
        )
        .await
        .expect("watch must observe I-6 commit")
        .expect("watch channel open");
        assert!(
            *watch.borrow() > target_before,
            "I-6: cancelled caller future must still publish commit via watch"
        );
        assert!(applied_count.load(Ordering::Acquire) >= 4);

        handle.shutdown().await.unwrap();
    }

    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test]
    async fn t_out_2_and_3_poison_and_budget_rejection_boundaries() {
        // Budget boundary test: batch over budget => Rejected, nothing written
        let dir = tempfile::tempdir().unwrap();
        let (mut init, _lifetime) = test_init(dir.path(), Arc::new(NoopCommitApplier));
        init.budget = Arc::new(BudgetLedger::with_write_limit(1000, 128));
        let handle = Mfw5PipelineHandle::spawn(init).unwrap();

        let over = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::KvPut {
                    key: Bytes::from_static(b"big_key"),
                    value: Bytes::from(vec![b'x'; 512]),
                }],
            })
            .await;
        assert!(matches!(
            over,
            CommitOutcome::Rejected(ContextraError::InvalidInput(_))
        ));
        assert!(!dir.path().join("wal_000001.wal").exists());
        handle.shutdown().await.unwrap();
    }

    /// `B-514`: Auch der Fehlerpfad des Writers meldet `shutdown` erst nach dem Drain des Appliers.
    #[cfg(feature = "fault-injection")]
    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_queued_during_failing_sync_waits_for_applier() {
        use std::time::Duration;
        struct GatedApplier {
            entered: parking_lot::Mutex<std::sync::mpsc::Sender<()>>,
            release: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
        }
        impl CommitApplier for GatedApplier {
            fn apply_batch(
                &self,
                _batch: &DurableBatch,
            ) -> std::result::Result<(), ApplyInvariantViolation> {
                let _ = self.entered.lock().send(());
                let _ = self.release.lock().recv_timeout(Duration::from_secs(20));
                Ok(())
            }
            fn restore(&self, _views: &FrozenViews) -> contextra_types::Result<()> {
                Ok(())
            }
            fn freeze_at(&self, seq: CommitSeq) -> Result<FrozenViews> {
                Ok(FrozenViews {
                    seq,
                    collections: Vec::new(),
                })
            }
        }
        let put = |key: &'static [u8]| CommitRequest::SubmitBatch {
            ops: vec![StagedOp::KvPut {
                key: Bytes::from_static(key),
                value: Bytes::from_static(b"v"),
            }],
        };

        let dir = tempfile::tempdir().unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (mut init, _lifetime) = test_init(
            dir.path(),
            Arc::new(GatedApplier {
                entered: parking_lot::Mutex::new(entered_tx),
                release: parking_lot::Mutex::new(release_rx),
            }),
        );
        init.write_deadline = Duration::from_secs(30);
        let faults = init.faults.clone();
        let handle = Arc::new(Mfw5PipelineHandle::spawn(init).unwrap());

        let h = Arc::clone(&handle);
        let first = tokio::spawn(async move { h.submit(put(b"a")).await });
        tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .unwrap();

        let latch = crate::wal::fault::Latch::new();
        let _block = faults.block_next_sync(latch.clone());
        let _fail = faults.fail_next_syncs(1, 5);
        let h = Arc::clone(&handle);
        let second = tokio::spawn(async move { h.submit(put(b"b")).await });
        latch.entered().await;

        let h = Arc::clone(&handle);
        let mut shutdown = tokio::spawn(async move { h.shutdown().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        latch.release();

        let early = tokio::time::timeout(Duration::from_millis(700), &mut shutdown).await;
        release_tx.send(()).unwrap();
        assert!(
            early.is_err(),
            "shutdown vor dem Drain des Appliers beendet"
        );
        shutdown.await.unwrap().unwrap();
        assert!(matches!(first.await.unwrap(), CommitOutcome::Committed(_)));
        assert!(matches!(
            second.await.unwrap(),
            CommitOutcome::DurabilityOutcomeUnknown { .. }
        ));
    }

    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test]
    async fn manifest_slots_match_receipt() {
        use crate::record::{
            ChunkSlotRef, DocumentManifest, ManifestSource, StagedDocumentManifest,
        };
        use contextra_types::DocKey;
        use std::collections::BTreeSet;

        let dir = tempfile::tempdir().unwrap();
        let captured_manifests = Arc::new(parking_lot::Mutex::new(Vec::<Bytes>::new()));
        struct CaptureApplier {
            manifests: Arc<parking_lot::Mutex<Vec<Bytes>>>,
        }
        impl CommitApplier for CaptureApplier {
            fn apply_batch(
                &self,
                batch: &contextra_ports::DurableBatch,
            ) -> std::result::Result<(), contextra_ports::ApplyInvariantViolation> {
                for op in &batch.ops {
                    if let WalOp::PutManifest { manifest_bytes, .. } = op {
                        self.manifests.lock().push(manifest_bytes.clone());
                    }
                }
                Ok(())
            }
            fn restore(
                &self,
                _views: &contextra_ports::FrozenViews,
            ) -> contextra_types::Result<()> {
                // Testapplier ohne Segmentstand: Restore bewusst ohne Wirkung.
                Ok(())
            }

            fn freeze_at(&self, seq: CommitSeq) -> Result<contextra_ports::FrozenViews> {
                Ok(contextra_ports::FrozenViews {
                    seq,
                    collections: Vec::new(),
                })
            }
        }

        let (init, _lifetime) = test_init(
            dir.path(),
            Arc::new(CaptureApplier {
                manifests: Arc::clone(&captured_manifests),
            }),
        );
        let handle = Mfw5PipelineHandle::spawn(init).unwrap();

        let tenant = TenantId::SYSTEM;
        let create = handle
            .submit(CommitRequest::CreateCollection {
                tenant,
                name: contextra_types::CollectionName::try_new("docs").unwrap(),
                expected_dim: None,
                fingerprint_bytes: None,
            })
            .await;
        assert!(matches!(create, CommitOutcome::Committed(_)));
        let col = CatalogColId(1);
        let bind = handle
            .submit(CommitRequest::BindFingerprint {
                tenant,
                col,
                dim: 4,
                fingerprint_bytes: Bytes::from_static(b"fp-v1"),
            })
            .await;
        assert!(matches!(bind, CommitOutcome::Committed(_)));

        let staged = StagedDocumentManifest {
            content_hash: [0xAB; 32],
            chunk_slots: vec![ChunkSlotRef::New(0), ChunkSlotRef::New(1)],
            source: ManifestSource {
                uri: "file:///doc.md".into(),
                mime: "text/markdown".into(),
                pages: 1,
            },
            acl_labels: BTreeSet::from(["team:a".to_string()]),
            embedding_fingerprint: vec![1, 2, 3],
            ingested_at_ms: 42,
            version: 1,
        };
        let doc_key = DocKey::try_new(b"doc-1".to_vec()).unwrap();
        let outcome = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![
                    StagedOp::PutChunk {
                        tenant,
                        col,
                        record_bytes: Bytes::from_static(b"chunk0"),
                        vector: Some((4, vec![1.0, 0.0, 0.0, 0.0])),
                    },
                    StagedOp::PutChunk {
                        tenant,
                        col,
                        record_bytes: Bytes::from_static(b"chunk1"),
                        vector: None,
                    },
                    StagedOp::PutManifest {
                        tenant,
                        col,
                        expected_version: None,
                        doc_key: doc_key.clone(),
                        manifest_bytes: Bytes::from(staged.encode().unwrap()),
                    },
                ],
            })
            .await;
        let receipt = match outcome {
            CommitOutcome::Committed(r) => r,
            other => panic!("expected Committed, got {other:?}"),
        };
        assert_eq!(receipt.slots.len(), 2);

        {
            let captured = captured_manifests.lock();
            assert_eq!(captured.len(), 1);
            let decoded = DocumentManifest::decode(&captured[0]).unwrap();
            assert_eq!(decoded.chunk_slots, receipt.slots);
            assert_eq!(decoded.chunk_count, 2);
        }

        // Negativfall: ChunkSlotRef::New(99) außerhalb des Batches => Rejected(InvalidInput)
        let bad = StagedDocumentManifest {
            content_hash: [0xCD; 32],
            chunk_slots: vec![ChunkSlotRef::New(99)],
            source: ManifestSource {
                uri: "file:///bad.md".into(),
                mime: "text/markdown".into(),
                pages: 1,
            },
            acl_labels: BTreeSet::new(),
            embedding_fingerprint: Vec::new(),
            ingested_at_ms: 43,
            version: 1,
        };
        let bad_outcome = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::PutManifest {
                    tenant,
                    col,
                    expected_version: None,
                    doc_key: DocKey::try_new(b"doc-bad".to_vec()).unwrap(),
                    manifest_bytes: Bytes::from(bad.encode().unwrap()),
                }],
            })
            .await;
        assert!(matches!(
            bad_outcome,
            CommitOutcome::Rejected(ContextraError::InvalidInput(_))
        ));

        handle.shutdown().await.unwrap();
    }

    /// `SB-32`: Die Frist läuft über den `Clock`-Port; freiwerdendes Budget beendet das Warten.
    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test]
    async fn sb32_submit_waits_for_budget_until_write_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let (mut init, _lifetime) = test_init(dir.path(), Arc::new(NoopCommitApplier));
        let clock = Arc::new(contextra_testkit::ManualClock::new(1));
        let budget = Arc::new(BudgetLedger::with_write_limit(1000, 300));
        budget.add_memtable_bytes(250);
        init.clock = clock.clone();
        init.budget = Arc::clone(&budget);
        init.write_deadline = std::time::Duration::from_secs(2);
        let handle = Mfw5PipelineHandle::spawn(init).unwrap();
        let submit = |h: Mfw5PipelineHandle| {
            tokio::spawn(async move {
                h.submit(CommitRequest::SubmitBatch {
                    ops: vec![StagedOp::KvPut {
                        key: Bytes::from_static(b"k"),
                        value: Bytes::from_static(b"v"),
                    }],
                })
                .await
            })
        };
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(50));

        let waiting = submit(handle.clone());
        pause().await;
        assert!(!waiting.is_finished(), "Commit muss warten");
        clock.advance(std::time::Duration::from_secs(3));
        let out = waiting.await.unwrap();
        assert!(
            matches!(
                out,
                CommitOutcome::Rejected(ContextraError::Overloaded { .. })
            ),
            "{out:?}"
        );

        let waiting = submit(handle.clone());
        pause().await;
        budget.release_memtable_bytes(250);
        let out = waiting.await.unwrap();
        assert!(matches!(out, CommitOutcome::Committed(_)), "{out:?}");
        handle.shutdown().await.unwrap();
    }

    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test]
    async fn retire_with_stale_generation_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (init, _lifetime) = test_init(dir.path(), Arc::new(contextra_ports::NoopCommitApplier));
        let handle = Mfw5PipelineHandle::spawn(init).unwrap();
        let t = TenantId::SYSTEM;

        // 1. Collection anlegen und Chunk in Generation 0 schreiben.
        let r_col = handle
            .submit(CommitRequest::CreateCollection {
                tenant: t,
                name: contextra_types::CollectionName::try_new("gen_test").unwrap(),
                expected_dim: None,
                fingerprint_bytes: None,
            })
            .await;
        assert!(matches!(r_col, CommitOutcome::Committed(_)), "{r_col:?}");
        let c = CatalogColId(1);

        let r_put = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::PutChunk {
                    tenant: t,
                    col: c,
                    record_bytes: Bytes::from_static(b"rec_g0"),
                    vector: None,
                }],
            })
            .await;
        let put_seq = match r_put {
            CommitOutcome::Committed(rec) => rec.seq,
            other => panic!("unexpected put outcome: {other:?}"),
        };

        // 2. Cutover in Generation 1 (mit 1 übernommenem Slot).
        let r_cut = handle
            .submit(CommitRequest::CompactCutover {
                tenant: t,
                col: c,
                new_gen: GenerationId(1),
                new_next_slot: 1,
                rewritten_manifests: Vec::new(),
                expected_mutation: put_seq,
            })
            .await;
        assert!(matches!(r_cut, CommitOutcome::Committed(_)), "{r_cut:?}");

        // 3. Retire mit veralteter Generation 0 muss abgewiesen werden.
        let stale = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::Retire {
                    tenant: t,
                    col: c,
                    gen: GenerationId(0),
                    slot: ChunkSlot(0),
                }],
            })
            .await;
        assert!(
            matches!(
                stale,
                CommitOutcome::Rejected(ContextraError::InvalidInput(_))
            ),
            "stale generation retire must be rejected, got {stale:?}"
        );

        // 4. Retire mit aktueller Generation 1 auf gültigen Slot gelingt.
        let fresh = handle
            .submit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::Retire {
                    tenant: t,
                    col: c,
                    gen: GenerationId(1),
                    slot: ChunkSlot(0),
                }],
            })
            .await;
        assert!(matches!(fresh, CommitOutcome::Committed(_)), "{fresh:?}");

        handle.shutdown().await.unwrap();
    }

    #[test]
    fn s05_adaptive_batch_policy_zero_for_p0_and_single_writer() {
        let mut policy =
            AdaptiveBatchPolicy::for_profile(contextra_types::DeploymentProfile::Standard);
        policy.record_sync_us(2_000);
        // Einzelschreiber und P0 bekommen strikt 0 µs Wartezeit (D-208 §4.5).
        assert_eq!(policy.delay_us(1, false), 0);
        assert_eq!(policy.delay_us(4, true), 0);
        // Ab min_siblings = 2 greift die EWMA-gedeckelte Wartezeit (<= 300 µs).
        let delay = policy.delay_us(2, false);
        assert!(delay > 0 && delay <= 300, "unexpected delay: {delay}");

        let mut micro = AdaptiveBatchPolicy::for_profile(contextra_types::DeploymentProfile::Micro);
        micro.record_sync_us(8_000);
        assert_eq!(micro.delay_us(1, false), 0);
        assert_eq!(micro.delay_us(8, true), 0);
        let micro_delay = micro.delay_us(3, false);
        assert!(
            micro_delay > 300 && micro_delay <= 1_500,
            "unexpected micro delay: {micro_delay}"
        );
    }

    #[cfg_attr(miri, ignore = "requires OS fsync")]
    #[tokio::test]
    async fn s05_bg_prezero_and_wa_stats_steady_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = crate::lsm::LsmConfig {
            path: dir.path().to_path_buf(),
            ..crate::lsm::LsmConfig::default()
        };
        let store = crate::lsm::LsmStorage::open(cfg).await.unwrap();

        // Schreibe > 2,2 MiB Nutzlast in 64-KiB-Commits (überschreitet zweimal die 1-MiB-Grenze).
        let payload = bytes::Bytes::from(vec![0x5Au8; 64 * 1024]);
        let mut steady_inline_before = 0u64;
        for i in 0..38u32 {
            let outcome = store
                .submit_commit(CommitRequest::SubmitBatch {
                    ops: vec![StagedOp::KvPut {
                        key: bytes::Bytes::from(format!("wa-k-{i:04}")),
                        value: payload.clone(),
                    }],
                })
                .await;
            assert!(
                matches!(outcome, CommitOutcome::Committed(_)),
                "{outcome:?}"
            );
            if i == 1 {
                // Nach der initialen 1-MiB-Segmentanlage muss der Dauerbetrieb ohne Inline-Prezero laufen.
                steady_inline_before = store.io_write_stats().wal_inline_prezero_total;
            }
            // Kurzer Yield, damit der Hintergrund-Prezero-Task bei 50 % Füllung fertig wird.
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }

        let stats = store.io_write_stats();
        assert_eq!(
            stats.wal_inline_prezero_total, steady_inline_before,
            "S-05: Dauerbetrieb darf keinen Inline-Prezero auf dem Commit-Pfad auslösen (vorher={steady_inline_before}, nachher={})",
            stats.wal_inline_prezero_total
        );
        assert!(stats.wal_bytes > 2 * 1024 * 1024);
        assert!(stats.commit_payload_bytes > 2 * 1024 * 1024);
        assert!(stats.sync_data_total > 0);
        assert!(stats.write_amplification() > 0.0);

        store.close().await.unwrap();
    }

    #[test]
    fn b548_write_buf_shrinks_after_large_commit() {
        let mut buf = Vec::with_capacity(2 * 1024 * 1024);
        buf.extend_from_slice(&[0xABu8; 1024]);
        buf.clear();
        shrink_write_buf(&mut buf);
        assert!(
            buf.capacity() <= WAL_WRITE_BUF_SHRINK_CAP,
            "write_buf capacity {} überschreitet {WAL_WRITE_BUF_SHRINK_CAP}",
            buf.capacity()
        );
    }

    #[test]
    fn b548_bg_prezero_calls_advise_dontneed() {
        struct CountingFile {
            sync_all_calls: AtomicU64,
            sync_data_calls: AtomicU64,
            advise_ranges: parking_lot::Mutex<Vec<(u64, u64)>>,
        }
        impl contextra_ports::VfsFile for CountingFile {
            fn read_at(&self, _buf: &mut [u8], _offset: u64) -> std::io::Result<usize> {
                Ok(0)
            }
            fn write_at(&self, buf: &[u8], _offset: u64) -> std::io::Result<usize> {
                Ok(buf.len())
            }
            fn set_len(&self, _len: u64) -> std::io::Result<()> {
                Ok(())
            }
            fn len(&self) -> std::io::Result<u64> {
                Ok(0)
            }
            fn sync_data(&self) -> std::io::Result<()> {
                self.sync_data_calls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            fn sync_all(&self) -> std::io::Result<()> {
                self.sync_all_calls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            fn advise_dontneed(&self, offset: u64, len: u64) -> std::io::Result<()> {
                self.advise_ranges.lock().push((offset, len));
                Ok(())
            }
        }

        let f = CountingFile {
            sync_all_calls: AtomicU64::new(0),
            sync_data_calls: AtomicU64::new(0),
            advise_ranges: parking_lot::Mutex::new(Vec::new()),
        };
        prezero_sync_and_advise(&f, 4096, 8192).unwrap();
        assert_eq!(f.sync_all_calls.load(Ordering::Relaxed), 1);
        assert_eq!(f.sync_data_calls.load(Ordering::Relaxed), 0);
        assert_eq!(*f.advise_ranges.lock(), vec![(4096, 4096)]);
    }
}
