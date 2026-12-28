//! Übergangs-Shim (`W1-C`): Die Implementierung liegt in [`crate::catalog::state`].
pub(crate) use crate::catalog::state::{
    catalog_put, fingerprint_key, generation_key, generation_value, is_generation_key,
    is_system_key, manifest_delete, sync_active_generations, ActiveGenerations, CatalogTxn,
    ColMeta, GenerationSnapshot,
};
pub use crate::catalog::state::{CatalogState, DocState, SourceRecord, SourceState};
