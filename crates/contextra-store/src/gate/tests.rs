use super::*;
use crate::tenant_codec::TenantKeyCodec;
use proptest::prelude::*;

fn make_job(
    id_byte: u8,
    rules: Vec<(KeyPattern, Verdict)>,
    up_to: u64,
    phase: GatePhase,
) -> JobGate {
    JobGate {
        id: ErasureId([id_byte; 16]),
        scope: Arc::new(KeyScope::new(rules).unwrap()),
        docs: Vec::new(),
        up_to: Seq(up_to),
        phase,
        reinsert_after_sealed: false,
        sealed: false,
    }
}

/// TST-STORE-GATE-5: is_active() ohne Gates -> Open, Epoche streng monoton.
#[test]
fn test_gate_5_empty_and_monotonic_epoch() {
    let gate = StoreGate::new();
    assert!(!gate.is_active());
    assert_eq!(gate.epoch(), 0);
    assert_eq!(gate.check(b"t:1:doc"), GateDecision::Open);
    assert_eq!(gate.check_prefix(b"t:1:"), RangeGate::EntirelyOpen);

    let e1 = gate
        .install_snapshot(|s, ep| {
            s.with_upserted_job(
                ep,
                make_job(
                    1,
                    vec![(KeyPattern::Prefix(b"t:1:".to_vec()), Verdict::In)],
                    10,
                    GatePhase::Restricted,
                ),
            )
        })
        .unwrap();
    assert_eq!(e1, 1);
    assert!(gate.is_active());
    assert_eq!(gate.epoch(), 1);
    assert_eq!(gate.check(b"t:1:doc"), GateDecision::Restricted);
    assert_eq!(gate.discard_rule(b"t:1:doc", Seq(5)), DiscardRule::Keep);

    let e2 = gate
        .install_snapshot(|s, ep| s.without_job(ep, ErasureId([1; 16])))
        .unwrap();
    assert_eq!(e2, 2);
    assert!(!gate.is_active());
    assert_eq!(gate.check(b"t:1:doc"), GateDecision::Open);
}

/// TST-STORE-GATE-2: up_to-Semantik nach Sealed + AllowAfterSealed.
#[test]
fn test_gate_2_reinsert_after_sealed_up_to() {
    let gate = StoreGate::new();
    gate.install_snapshot(|s, ep| {
        s.with_upserted_job(
            ep,
            JobGate {
                id: ErasureId([2; 16]),
                scope: Arc::new(
                    KeyScope::new(vec![(KeyPattern::Prefix(b"t:2:".to_vec()), Verdict::In)])
                        .unwrap(),
                ),
                docs: Vec::new(),
                up_to: Seq(100),
                phase: GatePhase::Erased,
                reinsert_after_sealed: true,
                sealed: true,
            },
        )
    })
    .unwrap();

    assert_eq!(gate.check(b"t:2:a"), GateDecision::Open);
    assert_eq!(gate.check_version(b"t:2:a", Seq(100)), GateDecision::Erased);
    assert_eq!(gate.check_version(b"t:2:a", Seq(101)), GateDecision::Open);
    assert_eq!(gate.discard_rule(b"t:2:a", Seq(100)), DiscardRule::MayDrop);
    assert_eq!(gate.discard_rule(b"t:2:a", Seq(101)), DiscardRule::Keep);
}

/// TST-STORE-GATE-3: Fail-Closed-Modus.
#[test]
fn test_gate_3_fail_closed() {
    let gate = StoreGate::new();
    gate.set_fail_closed();
    assert!(gate.is_active());
    assert_eq!(gate.check(b"anything"), GateDecision::Restricted);
    assert_eq!(
        gate.check_version(b"anything", Seq(1)),
        GateDecision::Restricted
    );
    assert_eq!(gate.discard_rule(b"anything", Seq(1)), DiscardRule::Keep);
    assert_eq!(
        gate.check_doc(TenantId::try_new(1).unwrap(), "default", DocId(1)),
        GateDecision::Restricted
    );
}

/// Rot-Probe (`R-12`, `B-533`): Unter bereits aktivem `LockScope::with_root` weisen
/// `snapshot` und `install_snapshot` den verschachtelten Zugriff ab, `set_fail_closed`
/// schaltet dennoch atomar auf Fail-Closed, und alle 6 `ReadGate`-Methoden antworten
/// streng fail-closed (`Restricted` / `EntirelyBlocked` / `Keep` / `Some(Seq(u64::MAX))`).
#[test]
fn rot_probe_nested_lock_scope_is_strictly_fail_closed() {
    let gate = StoreGate::new();
    gate.install_snapshot(|s, ep| {
        s.with_upserted_job(
            ep,
            make_job(
                42,
                vec![(KeyPattern::Prefix(b"t:1:".to_vec()), Verdict::In)],
                10,
                GatePhase::Erased,
            ),
        )
    })
    .unwrap();
    assert!(gate.is_active());

    LockScope::with_root(|_| {
        assert!(gate.snapshot().is_err());
        assert!(gate
            .install_snapshot(|s, ep| s.without_job(ep, ErasureId([42; 16])))
            .is_err());

        assert_eq!(gate.check(b"t:1:a"), GateDecision::Restricted);
        assert_eq!(
            gate.check_version(b"t:1:a", Seq(1)),
            GateDecision::Restricted
        );
        assert_eq!(gate.check_prefix(b"t:1:"), RangeGate::EntirelyBlocked);
        assert_eq!(gate.discard_rule(b"t:1:a", Seq(1)), DiscardRule::Keep);
        assert_eq!(
            gate.check_doc(TenantId::try_new(1).unwrap(), "default", DocId(1)),
            GateDecision::Restricted
        );
        assert_eq!(gate.gated_seq(b"t:1:a"), Some(Seq(u64::MAX)));

        gate.set_fail_closed();
        assert!(gate.is_fail_closed());
        assert!(gate.is_active());
    })
    .unwrap();
}

/// TST-STORE-GATE-4: > 64 Präfixlängen -> linearer Rückfall liefert identische Ergebnisse.
#[test]
fn test_gate_4_over_64_prefix_lengths_fallback() {
    let gate = StoreGate::new();
    let mut rules = Vec::new();
    for len in 1..=70 {
        let p = vec![b'a'; len];
        rules.push((KeyPattern::Prefix(p), Verdict::In));
    }
    gate.install_snapshot(|s, ep| {
        s.with_upserted_job(ep, make_job(3, rules.clone(), 50, GatePhase::Erased))
    })
    .unwrap();
    assert!(gate.snapshot().unwrap().key_index.fallback_linear);
    assert_eq!(gate.check(b"aaa"), GateDecision::Erased);
    assert_eq!(gate.check(b"bbb"), GateDecision::Open);
}

/// TST-STORE-ISO-1: Mandantenpräfix t:7: berührt t:70: nicht.
#[test]
fn test_iso_1_tenant_prefix_trap() {
    let gate = StoreGate::new();
    let t7 = TenantKeyCodec::new(TenantId::try_new(7).unwrap());
    let t70 = TenantKeyCodec::new(TenantId::try_new(70).unwrap());
    assert_eq!(t7.scan_prefix(), b"t:7:");
    assert_eq!(t70.scan_prefix(), b"t:70:");

    gate.install_snapshot(|s, ep| {
        s.with_upserted_job(
            ep,
            make_job(
                7,
                vec![(KeyPattern::Prefix(t7.scan_prefix().to_vec()), Verdict::In)],
                99,
                GatePhase::Erased,
            ),
        )
    })
    .unwrap();
    assert_eq!(gate.check(b"t:7:k1"), GateDecision::Erased);
    assert_eq!(gate.check(b"t:70:k1"), GateDecision::Open);
}

/// `B-545`: Ein Auftrag, der nur Datensätze nennt, sperrt und verwirft deren Vektoren,
/// auch in Tabellen, die ausschließlich Vektoren tragen.
#[test]
fn record_scope_covers_the_vector_of_the_same_slot() {
    use crate::record::{record_key, record_prefix, vector_key};
    use contextra_types::{CatalogColId, ChunkSlot, GenerationId};
    let (t, c) = (TenantId::try_new(1).unwrap(), CatalogColId(2));
    let (g, other_gen) = (GenerationId(3), GenerationId(4));
    let v = |gen, slot| vector_key(t, c, gen, ChunkSlot(slot));
    let prefix = record_prefix(t, c, g).to_vec();
    let vector_prefix = b"t:1:c:2:g:3:v:".as_slice();
    for (pattern, neighbor_hit) in [
        (
            KeyPattern::Exact(record_key(t, c, g, ChunkSlot(5)).to_vec()),
            false,
        ),
        (KeyPattern::Prefix(prefix), true),
    ] {
        let gate = StoreGate::new();
        let job = make_job(1, vec![(pattern, Verdict::In)], 10, GatePhase::Erased);
        let scope = Arc::clone(&job.scope);
        gate.install_snapshot(|s, ep| s.with_upserted_job(ep, job.clone()))
            .unwrap();

        assert_eq!(gate.check(&v(g, 5)), GateDecision::Erased);
        assert_eq!(gate.discard_rule(&v(g, 5), Seq(9)), DiscardRule::MayDrop);
        assert!(scope_contains(&scope, &v(g, 5)));
        assert_eq!(scope_contains(&scope, &v(g, 6)), neighbor_hit);
        assert!(!scope_contains(&scope, &v(other_gen, 5)));
        assert!(scope_overlaps_range(&scope, &v(g, 4), &v(g, 6)));
        assert!(!scope_overlaps_range(
            &scope,
            &v(other_gen, 4),
            &v(other_gen, 6)
        ));
        assert_ne!(gate.check_prefix(vector_prefix), RangeGate::EntirelyOpen);
        assert_eq!(
            gate.check_prefix(b"t:1:c:2:g:4:v:"),
            RangeGate::EntirelyOpen
        );
    }
}

/// `AP6`: Ein Collection- oder Mandanten-Löschauftrag erfasst auch die Katalogzeilen
/// `0x02` (Collection samt Klartextname), `0x03` (Quelle) und `0x06` (Retired), ohne
/// benachbarte Collections oder Mandanten zu treffen.
#[test]
fn collection_and_tenant_scope_cover_catalog_rows_0x02_0x03_0x06() {
    use crate::catalog_key::{catalog_sibling_prefixes, CatalogKey};
    use contextra_types::{CatalogColId, ChunkSlot, DocKey, GenerationId};

    let t1 = TenantId::try_new(1).unwrap();
    let t2 = TenantId::try_new(2).unwrap();
    let c1 = CatalogColId(1);
    let c2 = CatalogColId(2);
    let dk = DocKey::try_new(b"secret-doc".to_vec()).unwrap();

    let col_row_1 = CatalogKey::Collection((t1, c1)).encode();
    let src_row_1 = CatalogKey::Source((t1, c1), dk.clone()).encode();
    let ret_row_1 = CatalogKey::Retired((t1, c1), GenerationId(0), ChunkSlot(3)).encode();
    let col_row_other_col = CatalogKey::Collection((t1, c2)).encode();
    let col_row_other_tenant = CatalogKey::Collection((t2, c1)).encode();

    let col_pat = KeyPattern::Prefix(b"t:1:c:1:".to_vec());
    let col_scope = KeyScope::new(vec![(col_pat.clone(), Verdict::In)]).unwrap();
    assert!(scope_contains(&col_scope, &col_row_1));
    assert!(scope_contains(&col_scope, &src_row_1));
    assert!(scope_contains(&col_scope, &ret_row_1));
    assert!(!scope_contains(&col_scope, &col_row_other_col));
    assert!(!scope_contains(&col_scope, &col_row_other_tenant));

    let prefixes = catalog_sibling_prefixes(&col_pat);
    assert!(prefixes.iter().any(|p| col_row_1.starts_with(p)));
    assert!(prefixes.iter().any(|p| src_row_1.starts_with(p)));
    assert!(prefixes.iter().any(|p| ret_row_1.starts_with(p)));
    assert!(!prefixes.iter().any(|p| col_row_other_col.starts_with(p)));

    // Dokumentlöschung darf die 0x02-Collection-Zeile niemals erfassen.
    let doc_scope = KeyScope::new(vec![(
        KeyPattern::Exact(b"t:1:c:1:dm:secret-doc".to_vec()),
        Verdict::In,
    )])
    .unwrap();
    assert!(!scope_contains(&doc_scope, &col_row_1));
    assert!(scope_contains(&doc_scope, &src_row_1));

    // Mandanten-Löschung erfasst alle Katalogzeilen von t1, nie t2.
    let tenant_pat = KeyPattern::Prefix(b"t:1:".to_vec());
    let tenant_scope = KeyScope::new(vec![(tenant_pat.clone(), Verdict::In)]).unwrap();
    assert!(scope_contains(&tenant_scope, &col_row_1));
    assert!(scope_contains(&tenant_scope, &col_row_other_col));
    assert!(scope_contains(&tenant_scope, &src_row_1));
    assert!(scope_contains(&tenant_scope, &ret_row_1));
    assert!(!scope_contains(&tenant_scope, &col_row_other_tenant));
}

/// Unter Miri: wenige Fälle, keine Datei-Persistenz (kein `getcwd`).
fn miri_safe_proptest_config() -> ProptestConfig {
    if cfg!(miri) {
        ProptestConfig {
            cases: 8,
            // `None` statt `FileFailurePersistence::Off`: Off ruft beim Laden noch `getcwd`.
            failure_persistence: None,
            ..ProptestConfig::default()
        }
    } else {
        ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(miri_safe_proptest_config())]
    /// TST-STORE-GATE-1: Vergleich gegen Brute-Force-Modell.
    #[test]
    fn prop_gate_matches_bruteforce(
        rules in prop::collection::vec(
            (prop::collection::vec(any::<u8>(), 1..12), any::<bool>(), any::<bool>()),
            1..8
        ),
        query in prop::collection::vec(any::<u8>(), 0..16),
        seq in 0u64..200,
    ) {
        let mut parsed_rules = Vec::new();
        for (bytes, is_exact, is_in) in rules {
            let pat = if is_exact { KeyPattern::Exact(bytes) } else { KeyPattern::Prefix(bytes) };
            let v = if is_in { Verdict::In } else { Verdict::Out };
            parsed_rules.push((pat, v));
        }
        if let Ok(scope) = KeyScope::new(parsed_rules) {
            let gate = StoreGate::new();
            let scope_arc = Arc::new(scope.clone());
            gate.install_snapshot(|s, ep| {
                s.with_upserted_job(ep, JobGate {
                    id: ErasureId([9; 16]),
                    scope: Arc::clone(&scope_arc),
                    docs: Vec::new(),
                    up_to: Seq(100),
                    phase: GatePhase::Erased,
                    reinsert_after_sealed: false,
                    sealed: false,
                })
            }).unwrap();
            let expected_in = scope.contains(&query);
            let expected_dec = if expected_in { GateDecision::Erased } else { GateDecision::Open };
            prop_assert_eq!(gate.check(&query), expected_dec);
            prop_assert_eq!(gate.check_version(&query, Seq(seq)), expected_dec);
            let expected_discard = if expected_in && seq <= 100 {
                DiscardRule::MayDrop
            } else {
                DiscardRule::Keep
            };
            prop_assert_eq!(gate.discard_rule(&query, Seq(seq)), expected_discard);
        }
    }
}
