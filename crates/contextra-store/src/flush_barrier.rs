//! Zyklenfreie Schnittstelle auf die Commit-Pipeline für `StoreDeps`.
//!
//! Entkoppelt `erasure/` von `lsm::actor::Mfw5PipelineHandle`, sodass keine Aufwärtskante
//! von `erasure` nach `lsm` verbleibt (0 neue Traits, nur konkrete Struktur + Closures).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

use contextra_ports::erasure::KeyScope;
use contextra_ports::{BoxFuture, CommitOutcome, CommitRequest, FrozenViews};
use contextra_types::{
    CatalogColId, CommitSeq, ContextraError, DocKey, GenerationId, Result, TenantId,
};

use crate::budget::BudgetLedger;
use crate::catalog::state::DocState;
use crate::manifest::WalCheckpoint;
use crate::memtable::MemTable;
use crate::segments::ViewFreeze;
use crate::txn::{SnapshotGuard, SnapshotRegistry};

/// Stand einer Collection für das Staging eines Generationswechsels.
#[derive(Debug, Clone)]
pub(crate) struct StageInfo {
    /// Letzte zugelassene Mutation der Collection; nach einem Neustart höchstens die
    /// Start-Seq des Aktors.
    pub last_mutation: CommitSeq,
    /// Aktive Generation.
    pub generation: GenerationId,
    /// Vorhandene Dokumente mit ihrer Version.
    pub docs: Vec<(DocKey, u64)>,
}

/// Ergebnis einer `FlushBarrier` durch die Pipeline (`D-80`, `V4`).
#[derive(Debug)]
pub struct FlushBarrierSnapshot {
    /// Bis einschließlich dieser Sequenz sind alle Commits eingefroren.
    pub cut_seq: CommitSeq,
    /// Eingefrorene MemTable (sofern Mutationen vorlagen).
    pub memtable: Option<Arc<MemTable>>,
    /// Eingefrorene Engine-Sichten über [`contextra_ports::CommitApplier::freeze_at`].
    pub frozen_views: FrozenViews,
    /// Neuer WAL-Checkpoint auf das frisch rotierte Segment (`I-12`).
    pub wal_checkpoint: WalCheckpoint,
    /// Rotierte, versiegelte Vorgänger-WAL-Dateien zur späteren Bereinigung.
    pub sealed_wal_path: Option<PathBuf>,
}

type FlushBarrierFn = Arc<
    dyn Fn(ViewFreeze, Option<KeyScope>) -> BoxFuture<'static, Result<FlushBarrierSnapshot>>
        + Send
        + Sync,
>;
type SourceInfoFn = Arc<
    dyn Fn(TenantId, CatalogColId, DocKey) -> BoxFuture<'static, Result<Option<DocState>>>
        + Send
        + Sync,
>;
type StageInfoFn =
    Arc<dyn Fn(TenantId, CatalogColId) -> BoxFuture<'static, Result<StageInfo>> + Send + Sync>;
type SubmitFn = Arc<dyn Fn(CommitRequest) -> BoxFuture<'static, CommitOutcome> + Send + Sync>;
type SetDegradedFn = Arc<dyn Fn(bool) -> BoxFuture<'static, ()> + Send + Sync>;

/// Alle Callbacks zur Konstruktion eines [`FlushBarrierHandle`].
pub(crate) struct FlushBarrierCallbacks {
    pub send_barrier: FlushBarrierFn,
    pub source_info: SourceInfoFn,
    pub stage_info: StageInfoFn,
    pub submit: SubmitFn,
    pub set_read_only_degraded: SetDegradedFn,
    pub decode_poison: fn(u8) -> ContextraError,
}

/// Schlankes Handle für `StoreDeps`, ohne `Mfw5PipelineHandle` aus `lsm::actor` zu importieren.
#[derive(Clone)]
pub(crate) struct FlushBarrierHandle {
    visible_seq: Arc<AtomicU64>,
    poisoned_code: Arc<AtomicU8>,
    read_only_degraded: Arc<AtomicBool>,
    budget: Arc<BudgetLedger>,
    snapshots: Arc<SnapshotRegistry>,
    cb: FlushBarrierCallbacks,
}

impl Clone for FlushBarrierCallbacks {
    fn clone(&self) -> Self {
        Self {
            send_barrier: Arc::clone(&self.send_barrier),
            source_info: Arc::clone(&self.source_info),
            stage_info: Arc::clone(&self.stage_info),
            submit: Arc::clone(&self.submit),
            set_read_only_degraded: Arc::clone(&self.set_read_only_degraded),
            decode_poison: self.decode_poison,
        }
    }
}

impl FlushBarrierHandle {
    pub(crate) fn new(
        visible_seq: Arc<AtomicU64>,
        poisoned_code: Arc<AtomicU8>,
        read_only_degraded: Arc<AtomicBool>,
        budget: Arc<BudgetLedger>,
        snapshots: Arc<SnapshotRegistry>,
        cb: FlushBarrierCallbacks,
    ) -> Self {
        Self {
            visible_seq,
            poisoned_code,
            read_only_degraded,
            budget,
            snapshots,
            cb,
        }
    }

    pub(crate) fn visible_seq_u64(&self) -> u64 {
        self.visible_seq.load(Ordering::Acquire)
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.poisoned_code.load(Ordering::Acquire) != 0
    }

    pub(crate) fn ensure_unpoisoned(&self) -> Result<()> {
        let code = self.poisoned_code.load(Ordering::Acquire);
        if code != 0 {
            return Err((self.cb.decode_poison)(code));
        }
        Ok(())
    }

    pub(crate) fn budget(&self) -> &Arc<BudgetLedger> {
        &self.budget
    }

    pub(crate) fn pin_current(&self) -> SnapshotGuard {
        self.snapshots.pin_current(&self.visible_seq)
    }

    pub(crate) async fn set_read_only_degraded(&self, val: bool) {
        self.read_only_degraded.store(val, Ordering::Release);
        (self.cb.set_read_only_degraded)(val).await;
    }

    pub(crate) async fn flush_barrier(&self, views: ViewFreeze) -> Result<FlushBarrierSnapshot> {
        (self.cb.send_barrier)(views, None).await
    }

    pub(crate) async fn flush_barrier_erasing(
        &self,
        views: ViewFreeze,
        erased: KeyScope,
    ) -> Result<FlushBarrierSnapshot> {
        (self.cb.send_barrier)(views, Some(erased)).await
    }

    pub(crate) async fn source_info(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: DocKey,
    ) -> Result<Option<DocState>> {
        (self.cb.source_info)(tenant, col, doc_key).await
    }

    pub(crate) async fn stage_info(
        &self,
        tenant: TenantId,
        col: CatalogColId,
    ) -> Result<StageInfo> {
        (self.cb.stage_info)(tenant, col).await
    }

    pub(crate) async fn submit(&self, req: CommitRequest) -> CommitOutcome {
        (self.cb.submit)(req).await
    }
}
