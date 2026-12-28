//! Reine, isoliert testbare Zustandsübergänge für den Erasure-Kernel.
//!
//! Bündelt sämtliche Übergangsregeln von [`ErasureState`], damit sie ohne
//! I/O, Journal oder Sperren gegen eine Golden-Tabelle verifiziert werden können.

use contextra_ports::scanner::WitnessLayer;
use contextra_types::{ErasureError, ErasureState, LayerProgress, LayerState};

/// Prüft, ob der Übergang `current -> next` im Zustandsautomaten zulässig ist.
pub(crate) fn check_transition(
    current: &ErasureState,
    next: &ErasureState,
) -> Result<(), ErasureError> {
    if !current.can_transition_to(next) {
        return Err(ErasureError::InvalidTransition);
    }
    Ok(())
}

/// Liefert `true`, wenn ein Auftrag in diesem Zustand mit `begin_purge` fortgesetzt
/// bzw. gestartet werden darf (zusätzlich wird `gated_seq.is_some()` geprüft).
pub(crate) fn is_valid_begin_purge_state(state: &ErasureState) -> bool {
    matches!(
        state,
        ErasureState::Gated
            | ErasureState::KeysDestroying
            | ErasureState::Purging
            | ErasureState::Verifying
            | ErasureState::Failed { .. }
            | ErasureState::Quarantined { .. }
    )
}

/// Liefert `true`, wenn ein Auftrag in diesem Zustand `destroy_keys` ausführen darf.
pub(crate) fn is_valid_destroy_keys_state(state: &ErasureState) -> bool {
    matches!(state, ErasureState::Gated | ErasureState::KeysDestroying)
}

/// Liefert `true`, wenn ein Auftrag in diesem Zustand versiegelt (`seal`) werden darf.
pub(crate) fn is_valid_seal_state(state: &ErasureState) -> bool {
    matches!(state, ErasureState::Purging | ErasureState::Verifying)
}

/// Liefert `true`, wenn für diesen Zustand ein privilegierter Leser geöffnet werden darf.
pub(crate) fn is_valid_privileged_reader_state(state: &ErasureState) -> bool {
    matches!(
        state,
        ErasureState::Gated
            | ErasureState::KeysDestroying
            | ErasureState::Purging
            | ErasureState::Verifying
    )
}

/// Entscheidet bei `publish_gate`, ob zuerst ein `GateIntent`-Satz ins Journal gehört.
///
/// - `Ok(true)`: `GateIntent` erforderlich (`Planned` oder vor dem Gate gescheitert).
/// - `Ok(false)`: `GateIntent` liegt bereits vor (`Gating`).
/// - `Err(InvalidTransition)`: unzulässiger Ausgangszustand.
pub(crate) fn publish_gate_needs_intent(state: &ErasureState) -> Result<bool, ErasureError> {
    match state {
        ErasureState::Planned | ErasureState::Failed { gated: false, .. } => Ok(true),
        ErasureState::Gating => Ok(false),
        _ => Err(ErasureError::InvalidTransition),
    }
}

/// Berechnet bei `fail` das Paar `(failed_state, final_state)`.
///
/// `gated` folgt fail-closed ausschließlich dem Vorzustand, nie dem Aufrufer.
/// Ab dem 10. Fehlversuch mit bekanntem Layer eskaliert `final_state` nach
/// [`ErasureState::Quarantined`].
pub(crate) fn next_state_on_fail(
    current: &ErasureState,
    layer: Option<&WitnessLayer>,
    next_attempt: u32,
) -> Result<(ErasureState, ErasureState), ErasureError> {
    if current.is_terminal() {
        return Err(ErasureError::InvalidTransition);
    }
    let gated = current.reached().gated;
    let failed_state = ErasureState::Failed {
        layer: layer.map(|l| l.as_str().to_string()),
        attempt: next_attempt,
        gated,
    };
    check_transition(current, &failed_state)?;
    let final_state = if next_attempt >= 10 {
        if let Some(l) = layer {
            let quarantined = ErasureState::Quarantined {
                layer: l.as_str().to_string(),
            };
            check_transition(&failed_state, &quarantined)?;
            quarantined
        } else {
            failed_state.clone()
        }
    } else {
        failed_state.clone()
    };
    Ok((failed_state, final_state))
}

/// Leitet den sichtbaren [`LayerState`] eines einzelnen Layers aus dem Auftragszustand
/// und seinem optionalen Fortschritt ab.
pub(crate) fn layer_state_for_job(
    job_state: &ErasureState,
    layer_name: &str,
    progress: Option<&LayerProgress>,
) -> LayerState {
    match job_state {
        ErasureState::Requested | ErasureState::Planned | ErasureState::Gating => {
            LayerState::Pending
        }
        ErasureState::Gated | ErasureState::KeysDestroying => LayerState::Gated,
        ErasureState::Purging => {
            if let Some(p) = progress {
                if p.cursor.is_none() {
                    LayerState::Purged
                } else {
                    LayerState::Purging
                }
            } else {
                LayerState::Gated
            }
        }
        ErasureState::Verifying => LayerState::Purged,
        ErasureState::Sealed | ErasureState::Completed => LayerState::Verified,
        ErasureState::Failed {
            layer: failed_layer,
            ..
        } => {
            if failed_layer.as_deref() == Some(layer_name) {
                LayerState::Failed
            } else {
                LayerState::Purging
            }
        }
        ErasureState::Quarantined { layer: q_layer } => {
            if q_layer == layer_name {
                LayerState::Quarantined
            } else {
                LayerState::Purging
            }
        }
        _ => LayerState::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contextra_types::Cursor;

    fn alle_zustaende() -> Vec<ErasureState> {
        vec![
            ErasureState::Requested,
            ErasureState::Planned,
            ErasureState::Gating,
            ErasureState::Gated,
            ErasureState::KeysDestroying,
            ErasureState::Purging,
            ErasureState::Verifying,
            ErasureState::Sealed,
            ErasureState::Completed,
            ErasureState::Failed {
                layer: Some("lsm_memtable".into()),
                attempt: 1,
                gated: false,
            },
            ErasureState::Failed {
                layer: Some("lsm_memtable".into()),
                attempt: 1,
                gated: true,
            },
            ErasureState::Quarantined {
                layer: "lsm_memtable".into(),
            },
        ]
    }

    fn ist_erlaubt_golden(from: &ErasureState, to: &ErasureState) -> bool {
        use ErasureState::*;
        matches!(
            (from, to),
            (Requested, Planned)
                | (Planned, Gating)
                | (Gating, Gated)
                | (Failed { gated: false, .. }, Gating)
                | (Requested | Planned | Gating, Failed { gated: false, .. })
                | (Gated, KeysDestroying | Purging)
                | (KeysDestroying, Purging)
                | (Purging, Verifying)
                | (Verifying, Purging | Sealed)
                | (Purging | Verifying, Failed { gated: true, .. })
                | (Sealed, Completed)
                | (
                    Failed { gated: true, .. },
                    Purging | Verifying | Quarantined { .. }
                )
                | (Quarantined { .. }, Purging)
        )
    }

    /// Golden-Tabelle für die komplette Kreuzprodukt-Matrix aller `ErasureState`-Übergänge.
    #[test]
    fn golden_tabelle_alle_zustandsuebergaenge() {
        let states = alle_zustaende();
        for from in &states {
            for to in &states {
                let erwartet = ist_erlaubt_golden(from, to);
                let tatsaechlich = check_transition(from, to).is_ok();
                assert_eq!(
                    tatsaechlich, erwartet,
                    "Übergang {from:?} -> {to:?}: erwartet={erwartet}, tatsächlich={tatsaechlich}"
                );
            }
        }
    }

    #[test]
    fn golden_publish_gate_needs_intent() {
        let cases = [
            (ErasureState::Requested, None),
            (ErasureState::Planned, Some(true)),
            (ErasureState::Gating, Some(false)),
            (ErasureState::Gated, None),
            (ErasureState::KeysDestroying, None),
            (ErasureState::Purging, None),
            (ErasureState::Verifying, None),
            (ErasureState::Sealed, None),
            (ErasureState::Completed, None),
            (
                ErasureState::Failed {
                    layer: None,
                    attempt: 1,
                    gated: false,
                },
                Some(true),
            ),
            (
                ErasureState::Failed {
                    layer: None,
                    attempt: 1,
                    gated: true,
                },
                None,
            ),
            (
                ErasureState::Quarantined {
                    layer: "lsm".into(),
                },
                None,
            ),
        ];
        for (state, expected) in cases {
            match (publish_gate_needs_intent(&state), expected) {
                (Ok(got), Some(exp)) => assert_eq!(got, exp, "state={state:?}"),
                (Err(_), None) => {}
                (Ok(got), None) => panic!("expected Err for state={state:?}, got Ok({got})"),
                (Err(err), Some(exp)) => {
                    panic!("expected Ok({exp}) for state={state:?}, got Err({err:?})")
                }
            }
        }
    }

    #[test]
    fn golden_praedikate_begin_destroy_seal_reader() {
        let cases = [
            (ErasureState::Requested, (false, false, false, false)),
            (ErasureState::Planned, (false, false, false, false)),
            (ErasureState::Gating, (false, false, false, false)),
            (ErasureState::Gated, (true, true, false, true)),
            (ErasureState::KeysDestroying, (true, true, false, true)),
            (ErasureState::Purging, (true, false, true, true)),
            (ErasureState::Verifying, (true, false, true, true)),
            (ErasureState::Sealed, (false, false, false, false)),
            (ErasureState::Completed, (false, false, false, false)),
            (
                ErasureState::Failed {
                    layer: None,
                    attempt: 1,
                    gated: false,
                },
                (true, false, false, false),
            ),
            (
                ErasureState::Failed {
                    layer: None,
                    attempt: 1,
                    gated: true,
                },
                (true, false, false, false),
            ),
            (
                ErasureState::Quarantined {
                    layer: "wal".into(),
                },
                (true, false, false, false),
            ),
        ];
        for (state, (begin_ok, destroy_ok, seal_ok, reader_ok)) in cases {
            assert_eq!(
                is_valid_begin_purge_state(&state),
                begin_ok,
                "begin_purge {state:?}"
            );
            assert_eq!(
                is_valid_destroy_keys_state(&state),
                destroy_ok,
                "destroy_keys {state:?}"
            );
            assert_eq!(is_valid_seal_state(&state), seal_ok, "seal {state:?}");
            assert_eq!(
                is_valid_privileged_reader_state(&state),
                reader_ok,
                "privileged_reader {state:?}"
            );
        }
    }

    #[test]
    fn golden_next_state_on_fail() {
        let layer = WitnessLayer::WalAllSegments;

        // Vor dem Gate: `gated` bleibt false.
        let (f, fin) = next_state_on_fail(&ErasureState::Planned, Some(&layer), 1).unwrap();
        assert_eq!(
            f,
            ErasureState::Failed {
                layer: Some(layer.as_str().to_string()),
                attempt: 1,
                gated: false,
            }
        );
        assert_eq!(fin, f);

        // Nach dem Gate < 10: `Failed { gated: true }`.
        let (f, fin) = next_state_on_fail(&ErasureState::Purging, Some(&layer), 9).unwrap();
        assert_eq!(
            f,
            ErasureState::Failed {
                layer: Some(layer.as_str().to_string()),
                attempt: 9,
                gated: true,
            }
        );
        assert_eq!(fin, f);

        // Ab Versuch 10 mit Layer: Eskalation nach `Quarantined`.
        let (f, fin) = next_state_on_fail(&ErasureState::Purging, Some(&layer), 10).unwrap();
        assert!(matches!(
            f,
            ErasureState::Failed {
                attempt: 10,
                gated: true,
                ..
            }
        ));
        assert_eq!(
            fin,
            ErasureState::Quarantined {
                layer: layer.as_str().to_string(),
            }
        );

        // Ab Versuch 10 ohne Layer: bleibt `Failed`.
        let (f, fin) = next_state_on_fail(&ErasureState::Verifying, None, 10).unwrap();
        assert_eq!(
            f,
            ErasureState::Failed {
                layer: None,
                attempt: 10,
                gated: true,
            }
        );
        assert_eq!(fin, f);

        // Terminalzustand wird abgelehnt.
        assert!(matches!(
            next_state_on_fail(&ErasureState::Completed, Some(&layer), 1),
            Err(ErasureError::InvalidTransition)
        ));
    }

    #[test]
    fn golden_layer_state_for_job() {
        let done = LayerProgress {
            cursor: None,
            units_done: 1,
            bytes_freed: 1,
        };
        let running = LayerProgress {
            cursor: Some(Cursor::new(vec![1]).unwrap()),
            units_done: 1,
            bytes_freed: 1,
        };
        assert_eq!(
            layer_state_for_job(&ErasureState::Planned, "wal", None),
            LayerState::Pending
        );
        assert_eq!(
            layer_state_for_job(&ErasureState::Gated, "wal", None),
            LayerState::Gated
        );
        assert_eq!(
            layer_state_for_job(&ErasureState::Purging, "wal", None),
            LayerState::Gated
        );
        assert_eq!(
            layer_state_for_job(&ErasureState::Purging, "wal", Some(&running)),
            LayerState::Purging
        );
        assert_eq!(
            layer_state_for_job(&ErasureState::Purging, "wal", Some(&done)),
            LayerState::Purged
        );
        assert_eq!(
            layer_state_for_job(&ErasureState::Verifying, "wal", None),
            LayerState::Purged
        );
        assert_eq!(
            layer_state_for_job(&ErasureState::Sealed, "wal", None),
            LayerState::Verified
        );
        assert_eq!(
            layer_state_for_job(
                &ErasureState::Failed {
                    layer: Some("wal".into()),
                    attempt: 2,
                    gated: true,
                },
                "wal",
                None
            ),
            LayerState::Failed
        );
        assert_eq!(
            layer_state_for_job(
                &ErasureState::Failed {
                    layer: Some("sst".into()),
                    attempt: 2,
                    gated: true,
                },
                "wal",
                None
            ),
            LayerState::Purging
        );
        assert_eq!(
            layer_state_for_job(
                &ErasureState::Quarantined {
                    layer: "wal".into(),
                },
                "wal",
                None
            ),
            LayerState::Quarantined
        );
    }
}
