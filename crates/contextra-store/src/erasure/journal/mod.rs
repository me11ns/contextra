//! Durables Auftragsjournal für den Erasure-Kernel (§5).
//!
//! Alle Zugriffe erfolgen ausschließlich über [`StoreIo`] und [`VfsFile`] in `spawn_blocking`.
//! Handgeschriebenes Little-Endian-Binärlayout ohne `serde_json` oder `bincode`.
//!
//! Invarianten: Ein Satz gilt erst nach `append_batch`. Ein unvollständiger letzter Frame wird
//! beim Öffnen abgeschnitten; eine Beschädigung davor macht das Journal korrupt. Der Plan
//! enthält die gelöschten Schlüssel im Klartext, bis die Verdichtung des Journals ihn verwirft.

mod codec;
mod store;

#[cfg(test)]
mod tests;

use contextra_ports::erasure::KeyRevocationTarget;
use contextra_ports::scanner::WitnessLayer;
use contextra_types::{ErasureException, ErasureId, ErasurePolicy, ErasureReason, LayerErrorKind};

pub(crate) use codec::{
    decode_resolved_scope, encode_resolved_scope, is_valid_key_revocation_kind, layer_sort_key,
    MAX_KEY_REVOCATION_TARGETS,
};
#[expect(
    unused_imports,
    reason = "D-194 Schritt 1: synchroner Re-Export für lsm/recovery.rs"
)]
pub(crate) use store::is_legacy_v1_on_disk_sync;
pub(crate) use store::{is_legacy_v1_on_disk, Journal};

#[cfg(test)]
use codec::{JOURNAL_HEADER_LEN, JOURNAL_VERSION_ENC};
#[cfg(test)]
use store::{JOURNAL_FILE_NAME, JOURNAL_NEW_NAME};

/// Alle 16 Journal-Record-Typen (§5.2).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum JournalRecord {
    Requested {
        id: ErasureId,
        target_hash: [u8; 32],
        reason: ErasureReason,
        policy: ErasurePolicy,
        ts: u64,
    },
    Planned {
        id: ErasureId,
        plan_hash: [u8; 32],
        expected_layers: Vec<WitnessLayer>,
        plan_blob: Vec<u8>,
        unprovenanced: u64,
    },
    GateIntent {
        id: ErasureId,
        ts: u64,
    },
    Gated {
        id: ErasureId,
        gated_seq: u64,
        epoch: u64,
        ts: u64,
    },
    KeysDestroying {
        id: ErasureId,
        vault_generation: u64,
    },
    PurgeStart {
        id: ErasureId,
        ts: u64,
    },
    LayerProgress {
        id: ErasureId,
        layer: WitnessLayer,
        cursor: Vec<u8>,
        units_done: u64,
        bytes_freed: u64,
        attempt: u32,
    },
    StoreProgress {
        id: ErasureId,
        phase: u8,
        cursor: Vec<u8>,
        units_done: u64,
        bytes_freed: u64,
        attempt: u32,
    },
    CollapseKeys {
        id: ErasureId,
        entries: Vec<(Vec<u8>, u64)>,
    },
    TempFile {
        id: ErasureId,
        path: String,
    },
    Verified {
        id: ErasureId,
        witness_root: [u8; 32],
        attempt: u32,
    },
    Sealed {
        id: ErasureId,
        guarantee: u8,
        exceptions: Vec<ErasureException>,
    },
    Completed {
        id: ErasureId,
        ts: u64,
    },
    Failed {
        id: ErasureId,
        layer: Option<WitnessLayer>,
        kind: LayerErrorKind,
        attempt: u32,
    },
    Quarantined {
        id: ErasureId,
        layer: WitnessLayer,
    },
    Summary {
        id_hmac: [u8; 32],
        plan_hmac: [u8; 32],
        guarantee: u8,
        completed_at: u64,
    },
    /// Tag 17: Schlüsselwiderruf vollständig abgeschlossen (`revoke_many` + `MANIFEST` + `overwrite_previous`).
    KeysDestroyed {
        id: ErasureId,
        key_epoch: u64,
    },
    /// Tag 18: Geplante Schlüsselwiderrufe ohne Klartext (atomar mit `Requested` + `Planned`).
    KeyPlan {
        id: ErasureId,
        targets: Vec<KeyRevocationTarget>,
    },
    /// Tag 19: Abschluss mit `purged_seq` (ersetzt Tag 13 beim Schreiben; Tag 13 bleibt lesbar).
    CompletedV2 {
        id: ErasureId,
        ts: u64,
        purged_seq: u64,
    },
}
