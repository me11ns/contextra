//! Übergangs-Shim (`W1-C`): Die Implementierung liegt in [`crate::catalog::kv`].
pub(crate) use crate::catalog::kv::*;

#[cfg(test)]
use crate::catalog::key::{is_reserved, malformed, CatalogKey, ColRef};
#[cfg(test)]
use crate::catalog::state::{ColMeta, DocState, SourceState};
#[cfg(test)]
use contextra_types::{ChunkSlot, CollectionName, CommitSeq, DocKey, GenerationId};
#[cfg(test)]
mod tests;
