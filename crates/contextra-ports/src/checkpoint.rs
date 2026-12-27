//! Checkpoint and Snapshot subsystem trait definitions.

use super::BoxFuture;
use crate::types::*;
use crate::Result;

/// Abstract contract for generating consistent checkpoints.
pub trait Checkpoint: Send + Sync + 'static {
    /// Takes a deterministic snapshot of the current state.
    fn take_snapshot<'a>(&'a self, tx: TxId) -> BoxFuture<'a, Result<WorkflowState>>;

    /// Rolls the state back to the specified checkpoint.
    fn restore<'a>(&'a self, state: &'a WorkflowState) -> BoxFuture<'a, Result<()>>;
}
