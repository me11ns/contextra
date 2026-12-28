//! Replay des Erasure-Journals in die In-Memory-[`Job`]-Tabelle (§5.4.3).
//!
//! Ausgelagert aus `erasure/mod.rs`, damit jeder Record-Typ einzeln lesbar bleibt
//! und die Replay-Logik streng dieselben Zustandsübergänge erzwingt wie der Live-Pfad.

use super::journal::{decode_resolved_scope, JournalRecord};
use super::{layer_map_key, Job};
use contextra_ports::erasure::{KeyRevocationTarget, ResolvedScope};
use contextra_ports::scanner::WitnessLayer;
use contextra_types::{
    Cursor, ErasureError, ErasureException, ErasureId, ErasurePolicy, ErasureState, Guarantee,
    LayerProgress, Seq, TargetKind,
};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Wendet einen einzelnen Journal-Satz auf die laufende Job-Tabelle an.
///
/// Bei unzulässigem Zustandsübergang liefert die Funktion [`ErasureError::InvalidTransition`];
/// der Aufrufer schaltet den Kernel daraufhin fail-closed.
pub(crate) fn apply_record_to_jobs(
    jobs: &mut BTreeMap<ErasureId, Job>,
    rec: &JournalRecord,
) -> Result<(), ErasureError> {
    let record_job_id: Option<ErasureId> = match rec {
        JournalRecord::Requested { id, policy, ts, .. } => apply_requested(jobs, *id, policy, *ts)?,
        JournalRecord::Planned {
            id,
            expected_layers,
            plan_blob,
            ..
        } => apply_planned(jobs, *id, expected_layers, plan_blob)?,
        JournalRecord::KeyPlan { id, targets } => apply_key_plan(jobs, *id, targets)?,
        JournalRecord::GateIntent { id, .. } => apply_gate_intent(jobs, *id)?,
        JournalRecord::Gated {
            id, gated_seq, ts, ..
        } => apply_gated(jobs, *id, *gated_seq, *ts)?,
        JournalRecord::KeysDestroying {
            id,
            vault_generation,
        } => apply_keys_destroying(jobs, *id, *vault_generation)?,
        JournalRecord::KeysDestroyed { id, key_epoch } => {
            apply_keys_destroyed(jobs, *id, *key_epoch)?
        }
        JournalRecord::PurgeStart { id, .. } => apply_purge_start(jobs, *id)?,
        JournalRecord::LayerProgress {
            id,
            layer,
            cursor,
            units_done,
            bytes_freed,
            attempt,
        } => apply_layer_progress(
            jobs,
            *id,
            layer,
            cursor,
            *units_done,
            *bytes_freed,
            *attempt,
        )?,
        JournalRecord::StoreProgress { id, .. } | JournalRecord::TempFile { id, .. } => Some(*id),
        JournalRecord::CollapseKeys { id, entries } => apply_collapse_keys(jobs, *id, entries),
        JournalRecord::Verified {
            id, witness_root, ..
        } => apply_verified(jobs, *id, *witness_root)?,
        JournalRecord::Sealed {
            id,
            guarantee,
            exceptions,
        } => apply_sealed(jobs, *id, *guarantee, exceptions)?,
        JournalRecord::Completed { id, ts } => apply_completed(jobs, *id, *ts)?,
        JournalRecord::CompletedV2 { id, ts, purged_seq } => {
            apply_completed_v2(jobs, *id, *ts, *purged_seq)?
        }
        JournalRecord::Failed {
            id, layer, attempt, ..
        } => apply_failed(jobs, *id, layer.as_ref(), *attempt)?,
        JournalRecord::Quarantined { id, layer } => apply_quarantined(jobs, *id, layer)?,
        // Ältere Journale: ohne Auftragsbezug, die nächste Verdichtung verwirft den Satz.
        JournalRecord::Summary { .. } => None,
    };
    if let Some(id) = record_job_id {
        if let Some(job) = jobs.get_mut(&id) {
            job.raw_records.push(rec.clone());
        }
    }
    Ok(())
}

fn apply_requested(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    policy: &ErasurePolicy,
    ts: u64,
) -> Result<Option<ErasureId>, ErasureError> {
    // `Requested` ohne `Planned` ist ein abgerissener, nie bestätigter Auftrag; eine
    // Wiederholung mit derselben ID beginnt ihn neu.
    if jobs
        .get(&id)
        .is_some_and(|j| !matches!(j.state, ErasureState::Requested))
    {
        return Err(ErasureError::InvalidTransition);
    }
    let placeholder = Arc::new(ResolvedScope {
        id,
        target_kind: TargetKind::Subject,
        keys: contextra_ports::erasure::KeyScope::default(),
        docs: Vec::new(),
        plan_hash: [0u8; 32],
        unprovenanced: 0,
        expected_layers: Vec::new(),
    });
    let job = Job::new_requested(
        id,
        placeholder,
        policy.clone(),
        Vec::new(),
        ts,
        Vec::new(),
        Vec::new(),
    );
    jobs.insert(id, job);
    Ok(Some(id))
}

fn apply_planned(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    expected_layers: &[WitnessLayer],
    plan_blob: &[u8],
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    let scope = decode_resolved_scope(plan_blob)?;
    job.transition_to(ErasureState::Planned)?;
    job.plan = Arc::new(scope);
    job.expected_layers = expected_layers.to_vec();
    Ok(Some(id))
}

fn apply_key_plan(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    targets: &[KeyRevocationTarget],
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    if !matches!(job.state, ErasureState::Planned) {
        return Err(ErasureError::InvalidTransition);
    }
    job.revoke_targets = targets.to_vec();
    Ok(Some(id))
}

fn apply_gate_intent(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    job.transition_to(ErasureState::Gating)?;
    Ok(Some(id))
}

fn apply_gated(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    gated_seq: u64,
    ts: u64,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    job.transition_to(ErasureState::Gated)?;
    job.gated_seq = Some(Seq(gated_seq));
    job.gated_at = Some(ts);
    job.guarantee_reached = Guarantee {
        gated: true,
        purged: false,
        crypto_erased: false,
    };
    Ok(Some(id))
}

fn apply_keys_destroying(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    vault_generation: u64,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    job.transition_to(ErasureState::KeysDestroying)?;
    job.keys_base_epoch = Some(vault_generation);
    // `D-222` Nr. 11: `keys_destroyed` bleibt `false`, bis `KeysDestroyed`
    // nach `revoke_many` + `MANIFEST` + `overwrite_previous` im Journal steht.
    Ok(Some(id))
}

fn apply_keys_destroyed(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    key_epoch: u64,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    if !matches!(job.state, ErasureState::KeysDestroying) {
        return Err(ErasureError::InvalidTransition);
    }
    job.keys_destroyed = true;
    job.key_epoch = Some(key_epoch);
    Ok(Some(id))
}

fn apply_purge_start(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    job.transition_to(ErasureState::Purging)?;
    job.purge_started = true;
    Ok(Some(id))
}

fn apply_layer_progress(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    layer: &WitnessLayer,
    cursor: &[u8],
    units_done: u64,
    bytes_freed: u64,
    attempt: u32,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Ok(None);
    };
    let c = if cursor.is_empty() {
        None
    } else {
        Some(Cursor::new(cursor.to_vec())?)
    };
    job.layer_cursor.insert(
        layer_map_key(layer),
        LayerProgress {
            cursor: c,
            units_done,
            bytes_freed,
        },
    );
    job.layer_attempts.insert(layer_map_key(layer), attempt);
    Ok(Some(id))
}

fn apply_collapse_keys(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    entries: &[(Vec<u8>, u64)],
) -> Option<ErasureId> {
    let job = jobs.get_mut(&id)?;
    for (k, keep_from) in entries {
        job.collapse
            .entry(k.clone())
            .and_modify(|s| {
                if Seq(*keep_from) > *s {
                    *s = Seq(*keep_from);
                }
            })
            .or_insert(Seq(*keep_from));
    }
    Some(id)
}

fn apply_verified(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    witness_root: [u8; 32],
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    if !matches!(job.state, ErasureState::Verifying) {
        job.transition_to(ErasureState::Verifying)?;
    }
    job.witness_root = Some(witness_root);
    Ok(Some(id))
}

fn apply_sealed(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    guarantee: u8,
    exceptions: &[ErasureException],
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    // Ältere Fassungen versiegelten auch ohne `purged`; `complete` lehnte das für
    // immer ab. Ohne Beleg bleibt der Auftrag in der Prüfung und läuft weiter.
    if (guarantee & 2) == 0 {
        if !matches!(job.state, ErasureState::Verifying) {
            return Err(ErasureError::InvalidTransition);
        }
        job.exceptions = exceptions.to_vec();
    } else {
        job.transition_to(ErasureState::Sealed)?;
        job.sealed_flag.store(true, Ordering::Release);
        job.guarantee_reached = Guarantee::new(
            (guarantee & 1) != 0,
            (guarantee & 2) != 0,
            (guarantee & 4) != 0,
        )
        .unwrap_or(Guarantee::NONE);
        // Live/Replay-Parität (WP-E0, Crash nach `Sealed`): `seal()` setzt `purged`
        // nur, wenn für *jeden* erwarteten Layer ein Zeuge mit `remaining == 0`
        // vorlag. Diese Belegung ist damit aus dem Record exakt ableitbar und wird
        // rekonstruiert, sonst lehnt `complete()` nach Neustart dauerhaft ab.
        // Ohne `purged` bleibt `layer_remaining` leer ⇒ `complete()` fail-closed.
        if job.guarantee_reached.purged {
            let keys: Vec<_> = job.expected_layers.iter().map(layer_map_key).collect();
            for key in keys {
                job.layer_remaining.insert(key, 0);
            }
        }
        job.exceptions = exceptions.to_vec();
    }
    Ok(Some(id))
}

fn apply_completed(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    ts: u64,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    job.transition_to(ErasureState::Completed)?;
    job.completed_at_ns = Some(ts);
    job.sealed_flag.store(true, Ordering::Release);
    Ok(Some(id))
}

fn apply_completed_v2(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    ts: u64,
    purged_seq: u64,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    job.transition_to(ErasureState::Completed)?;
    job.completed_at_ns = Some(ts);
    job.purged_seq = Some(purged_seq);
    job.sealed_flag.store(true, Ordering::Release);
    Ok(Some(id))
}

fn apply_failed(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    layer: Option<&WitnessLayer>,
    attempt: u32,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    let gated = job.state.reached().gated;
    job.transition_to(ErasureState::Failed {
        layer: layer.map(|l| l.as_str().to_string()),
        attempt,
        gated,
    })?;
    job.attempt = attempt;
    Ok(Some(id))
}

fn apply_quarantined(
    jobs: &mut BTreeMap<ErasureId, Job>,
    id: ErasureId,
    layer: &WitnessLayer,
) -> Result<Option<ErasureId>, ErasureError> {
    let Some(job) = jobs.get_mut(&id) else {
        return Err(ErasureError::InvalidTransition);
    };
    job.transition_to(ErasureState::Quarantined {
        layer: layer.as_str().to_string(),
    })?;
    Ok(Some(id))
}
