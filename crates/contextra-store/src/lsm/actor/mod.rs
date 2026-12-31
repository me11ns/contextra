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

    /// Geteilter Zeitindex, für das Aufbewahrungsfenster des `MANIFEST`.
    pub(crate) fn time_index(&self) -> Arc<parking_lot::RwLock<TimeIndex>> {
        Arc::clone(&self.time_index)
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

mod estimate;
use estimate::*;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests;
