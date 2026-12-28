//! Reine Zeugen-Auswertung, Garantieberechnung und Merkle-Wurzel für das Löschsiegel.
//!
//! Sämtliche Sperren, Journal-Writes, Dateisystem-Prüfungen und Quarantäne-Operationen
//! verbleiben in `StoreErasureKernel::seal`, damit Sperr- und `fsync`-Reihenfolge
//! unverändert bleiben.

use super::journal::layer_sort_key;
use super::{layer_map_key, Job};
use contextra_ports::erasure::{KeyRevocationTarget, ResolvedScope};
use contextra_ports::scanner::{LayerWitness, ScanTechnique, WitnessLayer};
use contextra_types::{ErasureError, ErasureException, ErasureState, Guarantee, Seq};
use std::collections::BTreeMap;
use std::sync::Arc;

const WITNESS_ROOT_DOMAIN: &[u8; 19] = b"CTX-WITNESS-ROOT-V4";

/// Sentinel-Wert für fehlende Schicht-Zeugen (`D-94`): kennzeichnet eine nicht
/// gemessene Restmenge, damit sie im Löschsiegel nie mit einer geprüften `0` verwechselt wird.
const REMAINING_NOT_MEASURED: u64 = u64::MAX;

/// Aus `KernelState` kopierte Auftragsdaten für `StoreErasureKernel::seal`,
/// damit die Sperre vor dem I/O-Teil freigegeben werden kann.
pub(crate) struct SealInput {
    pub(crate) expected_layers: Vec<WitnessLayer>,
    pub(crate) unprovenanced: u64,
    pub(crate) gated_seq: Option<Seq>,
    pub(crate) reader_mark: u64,
    pub(crate) keys_destroyed: bool,
    pub(crate) holds: u32,
    pub(crate) attempt: u32,
    pub(crate) current_state: ErasureState,
    pub(crate) plan: Arc<ResolvedScope>,
    pub(crate) revoke_targets: Vec<KeyRevocationTarget>,
}

impl SealInput {
    pub(crate) fn from_job(job: &Job) -> Self {
        Self {
            expected_layers: job.expected_layers.clone(),
            unprovenanced: job.plan.unprovenanced,
            gated_seq: job.gated_seq,
            reader_mark: job.reader_mark,
            keys_destroyed: job.keys_destroyed,
            holds: job.holds,
            attempt: job.attempt,
            current_state: job.state.clone(),
            plan: Arc::clone(&job.plan),
            revoke_targets: job.revoke_targets.clone(),
        }
    }
}

/// Ergebnis der reinen Zeugen-Auswertung über alle erwarteten Schichten.
pub(crate) struct WitnessEvaluation {
    pub(crate) exceptions: Vec<ErasureException>,
    pub(crate) remaining_map: BTreeMap<(u8, String), u64>,
    pub(crate) witness_leaves: Vec<WitnessLeaf>,
    pub(crate) all_zero_remaining: bool,
    pub(crate) missing_or_disabled: bool,
}

/// Einzelner Schicht-Zeuge zur Berechnung der `witness_root` im Löschsiegel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WitnessLeaf {
    pub(crate) layer_tag: u8,
    pub(crate) technique: u8,
    pub(crate) remaining: u64,
    pub(crate) digest: [u8; 32],
}

pub(crate) fn encode_scan_technique(tech: &ScanTechnique) -> u8 {
    match tech {
        ScanTechnique::Structural => 1,
        ScanTechnique::DecryptedView => 2,
        ScanTechnique::IndexIntrospection => 3,
        ScanTechnique::NeedleScan => 4,
        ScanTechnique::NotMeasured(_) => 5,
        ScanTechnique::FeatureDisabled => 6,
    }
}

/// Wertet alle übergebenen Schicht-Zeugen gegen die erwarteten Schichten des Auftrags aus.
pub(crate) fn evaluate_witnesses(
    input: &SealInput,
    witnesses: &[LayerWitness],
    active_hold_ids: &[String],
) -> WitnessEvaluation {
    let mut witness_by_layer: BTreeMap<(u8, String), &LayerWitness> = BTreeMap::new();
    for wit in witnesses {
        let (tag, name) = layer_sort_key(wit.witness_layer());
        witness_by_layer.insert((tag, name.to_string()), wit);
    }

    let mut exceptions = vec![ErasureException::OutOfScopeExternalCopies];
    if input.unprovenanced > 0 {
        exceptions.push(ErasureException::Unprovenanced {
            objects: input.unprovenanced,
        });
    }
    for hold_id in active_hold_ids {
        exceptions.push(ErasureException::LegalHold {
            checkpoint: hold_id.clone(),
        });
    }
    if input.holds > 0 && active_hold_ids.is_empty() {
        exceptions.push(ErasureException::LegalHold {
            checkpoint: "active".to_string(),
        });
    }

    let mut all_zero_remaining = true;
    let mut missing_or_disabled = false;
    let mut remaining_map: BTreeMap<(u8, String), u64> = BTreeMap::new();

    let mut sorted_expected = input.expected_layers.clone();
    sorted_expected.sort_by(|a, b| layer_sort_key(a).cmp(&layer_sort_key(b)));

    let mut witness_leaves: Vec<WitnessLeaf> = Vec::with_capacity(sorted_expected.len());

    for layer in &sorted_expected {
        let (tag, name) = layer_sort_key(layer);
        if let Some(wit) = witness_by_layer.get(&(tag, name.to_string())) {
            witness_leaves.push(WitnessLeaf {
                layer_tag: tag,
                technique: encode_scan_technique(wit.technique()),
                remaining: wit.remaining(),
                digest: *wit.digest(),
            });
            remaining_map.insert(layer_map_key(layer), wit.remaining());
            if wit.remaining() > 0 {
                all_zero_remaining = false;
            }
            match wit.technique() {
                ScanTechnique::NotMeasured(_) => {
                    missing_or_disabled = true;
                    exceptions.push(ErasureException::NotMeasured {
                        layer: layer.as_str().to_string(),
                    });
                }
                ScanTechnique::FeatureDisabled => {
                    missing_or_disabled = true;
                    exceptions.push(ErasureException::FeatureDisabled {
                        layer: layer.as_str().to_string(),
                    });
                }
                _ => {}
            }
        } else {
            missing_or_disabled = true;
            all_zero_remaining = false;
            witness_leaves.push(WitnessLeaf {
                layer_tag: tag,
                technique: encode_scan_technique(&ScanTechnique::NotMeasured(String::new())),
                remaining: REMAINING_NOT_MEASURED,
                digest: [0u8; 32],
            });
            exceptions.push(ErasureException::NotMeasured {
                layer: layer.as_str().to_string(),
            });
        }
    }

    WitnessEvaluation {
        exceptions,
        remaining_map,
        witness_leaves,
        all_zero_remaining,
        missing_or_disabled,
    }
}

/// Berechnet die erreichte [`Guarantee`] samt Journal-Bitmaske.
///
/// - `D-222` Nr. 12: Ein aktiver Legal Hold verhindert `purged = true`.
/// - Ein Leser von vor dem Gate (`OverlappingSnapshotPinned`) verhindert `purged = true`.
/// - Altstores ohne `INCOMPAT_SEALED_SINCE_GENESIS` melden niemals `crypto_erased = true`.
pub(crate) fn compute_guarantee(
    gated: bool,
    keys_destroyed: bool,
    sealed_since_genesis: bool,
    all_zero_remaining: bool,
    missing_or_disabled: bool,
    has_active_holds: bool,
    has_overlapping_snapshot: bool,
) -> Result<(Guarantee, u8), ErasureError> {
    let purged = gated
        && all_zero_remaining
        && !missing_or_disabled
        && !has_active_holds
        && !has_overlapping_snapshot;
    let crypto_erased = gated && keys_destroyed && sealed_since_genesis;
    let guarantee = Guarantee::new(gated, purged, crypto_erased)?;

    let mut g_byte = 0u8;
    if guarantee.gated {
        g_byte |= 1;
    }
    if guarantee.purged {
        g_byte |= 2;
    }
    if guarantee.crypto_erased {
        g_byte |= 4;
    }
    Ok((guarantee, g_byte))
}

/// Berechnet die kanonische Wurzel über alle Schicht-Zeugen (`BLAKE3`, kanonisch sortiert).
pub(crate) fn compute_witness_merkle_root(leaves: &[WitnessLeaf]) -> [u8; 32] {
    let mut sorted = leaves.to_vec();
    sorted.sort_unstable();
    let count = u32::try_from(sorted.len()).unwrap_or(u32::MAX);
    let mut hasher = blake3::Hasher::new();
    hasher.update(WITNESS_ROOT_DOMAIN);
    hasher.update(&count.to_le_bytes());
    for leaf in &sorted {
        hasher.update(&[leaf.layer_tag, leaf.technique]);
        hasher.update(&leaf.remaining.to_le_bytes());
        hasher.update(&leaf.digest);
    }
    *hasher.finalize().as_bytes()
}
