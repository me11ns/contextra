//! Indexing subsystem port contracts (SyncTextIndex, VectorIndexStats).

pub use crate::text_index::{SegmentSynthesizer, SyncTextIndex, TextIndexStats};
pub use crate::vector_index::VectorIndexStats;

/// Prelude for indexing ports.
pub mod prelude {
    pub use super::SyncTextIndex;
}
