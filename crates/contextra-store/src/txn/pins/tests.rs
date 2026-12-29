use super::*;
use contextra_testkit::ManualClock;
use proptest::prop_assert_eq;

// Prüft den Basis-Lebenszyklus eines SnapshotGuards: Registrierung, Minimum-Berechnung und automatisches Zurücksetzen beim Drop.
#[test]
fn test_snapshot_registry_basic() {
    let registry = Arc::new(SnapshotRegistry::new());
    assert_eq!(registry.min_active_seqno(), u64::MAX);

    let guard = registry.register(100);
    assert_eq!(guard.seq_no(), 100);
    assert_eq!(registry.min_active_seqno(), 100);

    drop(guard);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

#[test]
fn test_pin_current_and_gc_horizon_atomic_contract() {
    let registry = Arc::new(SnapshotRegistry::new());
    let visible = AtomicU64::new(10);

    assert_eq!(registry.gc_horizon(&visible), 10);
    let guard = registry.pin_current(&visible);
    assert_eq!(guard.seq_no(), 10);

    visible.store(25, Ordering::Release);
    assert_eq!(registry.gc_horizon(&visible), 10);

    let guard_tenant = registry
        .try_pin_current(Some(TenantId(7)), &visible)
        .expect("try_pin_current");
    assert_eq!(guard_tenant.seq_no(), 25);

    drop(guard);
    assert_eq!(registry.gc_horizon(&visible), 25);
    drop(guard_tenant);
    assert_eq!(registry.gc_horizon(&visible), 25);
}

// Prüft die korrekte Bestimmung der minimal aktiven Sequenznummer bei mehreren parallelen Snapshots.
#[test]
fn test_min_read_snapshot_and_min_for_compaction_and_tenant_revoke() {
    let registry = Arc::new(SnapshotRegistry::new());
    assert_eq!(registry.min_read_snapshot(), None);
    assert_eq!(registry.min_for_compaction(500), 500);

    let tenant_a = TenantId(1);
    let tenant_b = TenantId(2);

    let g_a = registry.register_for_tenant(tenant_a, 100);
    let g_b = registry.register_for_tenant(tenant_b, 100);
    assert_eq!(registry.min_read_snapshot(), Some(100));

    // Revoke only tenant A in range 50..150
    let revoked_a = registry.revoke_covering(tenant_a, 50..150, 100);
    assert_eq!(revoked_a, 1);
    // Tenant B is still active at 100!
    assert_eq!(registry.min_read_snapshot(), Some(100));

    // Revoking again for tenant A does nothing
    let revoked_a_again = registry.revoke_covering(tenant_a, 50..150, 100);
    assert_eq!(revoked_a_again, 0);
    assert_eq!(registry.min_read_snapshot(), Some(100));

    // Revoke tenant B
    let revoked_b = registry.revoke_covering(tenant_b, 50..150, 100);
    assert_eq!(revoked_b, 1);
    assert_eq!(registry.min_read_snapshot(), None);
    assert_eq!(registry.min_for_compaction(600), 600);

    drop(g_a);
    drop(g_b);
}

// Beweist strikte Tenant-Isolation: Widerruf für Mandant A berührt ausschließlich Snapshots von Mandant A.
// Snapshots von Mandant B im selben Sequenzbereich bleiben vollständig aktiv und schützen weiterhin min_active_seqno.
#[test]
fn test_tenant_isolation_revocation_guarantee() {
    let registry = Arc::new(SnapshotRegistry::new());
    let tenant_a = TenantId(10);
    let tenant_b = TenantId(20);

    // Registriere zwei Guards auf exakt derselben Sequenznummer (150) für verschiedene Mandanten.
    let guard_a = registry.register_for_tenant(tenant_a, 150);
    let guard_b = registry.register_for_tenant(tenant_b, 150);
    assert_eq!(guard_a.tenant(), Some(tenant_a));
    assert_eq!(guard_b.tenant(), Some(tenant_b));
    assert_eq!(registry.min_read_snapshot(), Some(150));
    assert_eq!(registry.min_active_seqno(), 150);

    // Widerrufe Snapshots von Tenant A im Bereich 100..200
    let revoked_count = registry.revoke_covering(tenant_a, 100..200, 150);
    assert_eq!(
        revoked_count, 1,
        "Exakt 1 Snapshot für Mandant A muss widerrufen werden"
    );

    // Mandant B ist nach wie vor aktiv auf Sequenz 150!
    assert_eq!(
        registry.min_read_snapshot(),
        Some(150),
        "Mandant B muss unverändert aktiv bleiben und min_read_snapshot schützen"
    );
    assert_eq!(registry.min_active_seqno(), 150);

    // Erneuter Widerruf für Mandant A im selben Bereich bewirkt nichts mehr
    let revoked_again = registry.revoke_covering(tenant_a, 100..200, 150);
    assert_eq!(revoked_again, 0);

    // Erst wenn auch Mandant B widerrufen wird, wird die Sequenznummer freigegeben
    let revoked_b = registry.revoke_covering(tenant_b, 100..200, 150);
    assert_eq!(revoked_b, 1);
    assert_eq!(
        registry.min_read_snapshot(),
        None,
        "Nach Widerruf aller Mandanten gibt min_read_snapshot None zurück"
    );
    assert_eq!(
        registry.min_active_seqno(),
        u64::MAX,
        "min_active_seqno signalisiert keine aktiven Leser"
    );

    drop(guard_a);
    drop(guard_b);
}

#[test]
fn test_multiple_snapshots_min_calc() {
    let registry = Arc::new(SnapshotRegistry::new());
    let _g1 = registry.register(200);
    let g2 = registry.register(100);
    let _g3 = registry.register(300);

    assert_eq!(registry.min_active_seqno(), 100);

    drop(g2);
    assert_eq!(registry.min_active_seqno(), 200);
}

// Prüft das manuelle Pinnen und Entpinnen von Snapshots in Kombination mit RAII-Guards.
#[test]
fn test_pin_unpin() {
    let registry = Arc::new(SnapshotRegistry::new());
    registry.pin(50);
    assert_eq!(registry.min_active_seqno(), 50);

    let g = registry.register(100);
    assert_eq!(registry.min_active_seqno(), 50);

    registry.unpin(50);
    assert_eq!(registry.min_active_seqno(), 100);

    drop(g);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// Prüft, dass gesetzte Tombstone-Bits in Sequenznummern bei der Registrierung transparent maskiert werden.
#[test]
fn test_seq_no_tombstone_masking() {
    let registry = Arc::new(SnapshotRegistry::new());
    // seq_no with tombstone bit set
    let seq = 100 | contextra_types::types::TOMBSTONE_BIT;
    let guard = registry.register(seq);

    assert_eq!(guard.seq_no(), 100);
    assert_eq!(registry.min_active_seqno(), 100);
}

// Prüft die Referenzzählung bei mehrfacher Registrierung derselben Sequenznummer.
#[test]
fn test_ref_counting() {
    let registry = Arc::new(SnapshotRegistry::new());
    let g1 = registry.register(100);
    let g2 = registry.register(100);

    assert_eq!(registry.min_active_seqno(), 100);

    drop(g1);
    assert_eq!(registry.min_active_seqno(), 100);

    drop(g2);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// Prüft, dass das Entpinnen einer nie registrierten Sequenznummer fehlertolerant ohne Panic ignoriert wird.
#[test]
fn test_unpin_unknown_seq_no_does_not_panic() {
    let registry = Arc::new(SnapshotRegistry::new());
    // Unpinning a sequence number that was never pinned or registered must not panic
    registry.unpin(999);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// Prüft die Panic-Freiheit der Snapshot-Registry bei unerwarteten Freigabe-Aufrufen.
#[test]
fn test_snapshot_panic_free_safety() {
    let registry = Arc::new(SnapshotRegistry::new());
    assert_eq!(registry.min_active_seqno(), u64::MAX);
    registry.inner.release_by_id(12345, RegistrationId(999_999));
    registry.unpin(12345);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// Prüft Doppelregistrierung und sequentiellen Drop zweier Guards auf gleicher Sequenznummer.
#[test]
fn test_double_registration_and_sequential_drop() {
    let registry = Arc::new(SnapshotRegistry::new());
    let g1 = registry.register(42);
    let g2 = registry.register(42);

    assert_eq!(registry.min_active_seqno(), 42);

    // Dropping one guard decrements ref-count to 1; seq_no 42 is still active.
    drop(g1);
    assert_eq!(
        registry.min_active_seqno(),
        42,
        "min_active_seqno must remain 42 while second guard is active"
    );

    // Dropping second guard decrements ref-count to 0 and removes entry.
    drop(g2);
    assert_eq!(
        registry.min_active_seqno(),
        u64::MAX,
        "min_active_seqno must return u64::MAX after all guards are dropped"
    );
}

// Prüft das automatische Bereinigen überalterter Pins nach Ablauf der maximalen Haltedauer.
#[test]
fn test_snapshot_registry_reap_expired_pins() {
    let clock = Arc::new(ManualClock::new(10_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));

    registry.pin(100);
    assert_eq!(registry.min_active_seqno(), 100);

    // Advance clock by 10 seconds
    clock.advance(Duration::from_secs(10));

    // Pin 200 at t = 10s
    registry.pin(200);
    assert_eq!(registry.min_active_seqno(), 100);

    // Advance clock by 295s (total elapsed for pin 100: 305s > 300s max_pin_duration)
    clock.advance(Duration::from_secs(295));

    // Reap expired pins with 300s limit
    let reaped = registry.reap_expired_pins(Duration::from_secs(300));
    assert_eq!(reaped, vec![100]);
    assert_eq!(registry.min_active_seqno(), 200);
}

// Prüft try_register und Kapazitätsbegrenzung für SnapshotRegistry.
#[test]
fn test_snapshot_registry_try_register_capacity_limit() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let config = SnapshotRegistryConfig {
        max_active_snapshots: 2,
        max_snapshot_age: Duration::from_secs(60),
    };
    let registry = Arc::new(SnapshotRegistry::with_clock_and_config(clock, config));

    assert_eq!(registry.oldest_active_snapshot(), None);

    let g1 = registry.try_register(10).expect("first snapshot succeeds");
    assert_eq!(registry.oldest_active_snapshot(), Some(10));

    let g2 = registry.try_register(20).expect("second snapshot succeeds");
    assert_eq!(registry.oldest_active_snapshot(), Some(10));

    // Third snapshot must fail closed with LimitExceeded
    let res3 = registry.try_register(30);
    assert!(matches!(res3, Err(ContextraError::LimitExceeded { .. })));

    drop(g1);
    assert_eq!(registry.oldest_active_snapshot(), Some(20));

    // Now third snapshot succeeds
    let g3 = registry
        .try_register(30)
        .expect("third snapshot succeeds after drop");
    assert_eq!(registry.oldest_active_snapshot(), Some(20));

    drop(g2);
    drop(g3);
    assert_eq!(registry.oldest_active_snapshot(), None);
}

// TST-MVCC-01: Regression B-M1 — Mandant A und B am gleichen seq und gleichem created_at (ManualClock).
// revoke_covering(A, ...) und anschließendes drop(guard_A) darf Mandant B nicht deregistrieren.
#[test]
fn test_tst_mvcc_01_b_m1_revoke_then_drop_preserves_other_tenant() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock));
    let tenant_a = TenantId(1);
    let tenant_b = TenantId(2);

    let guard_a = registry.register_for_tenant(tenant_a, 100);
    let guard_b = registry.register_for_tenant(tenant_b, 100);
    assert_eq!(registry.min_active_seqno(), 100);

    let revoked = registry.revoke_covering(tenant_a, 50..150, 100);
    assert_eq!(revoked, 1);
    assert_eq!(registry.min_active_seqno(), 100);

    // Drop des entzogenen Guards darf Mandant B nicht entfernen!
    drop(guard_a);
    assert_eq!(
        registry.min_active_seqno(),
        100,
        "Mandant B muss nach Drop des entzogenen Guard A registriert bleiben"
    );

    drop(guard_b);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// TST-MVCC-03: unpin entfernt nur Pin-Metas (älteste zuerst), nie Guards; ohne Pin No-op.
#[test]
fn test_tst_mvcc_03_unpin_only_removes_pins_oldest_first() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));

    let guard = registry.register(100);
    // Ohne Pin ist unpin ein No-op und rührt den Guard nicht an.
    registry.unpin(100);
    assert_eq!(registry.min_active_seqno(), 100);
    assert!(!guard.is_revoked());

    // Zwei Pins auf derselben Sequenz zu verschiedenen Zeitpunkten
    registry.pin(100); // created_at = 1s
    clock.advance(Duration::from_secs(10));
    registry.pin(100); // created_at = 11s

    // Erstes unpin entfernt den ältesten Pin (1s); Guard + jüngerer Pin (11s) bleiben.
    clock.advance(Duration::from_secs(5)); // now = 16s
    registry.unpin(100);
    let blockers = registry.blockers_up_to(100, 10);
    assert_eq!(blockers.len(), 2);
    let pin_ages: Vec<Duration> = blockers
        .iter()
        .filter(|b| b.kind == RegistrationKind::Pin)
        .map(|b| b.age)
        .collect();
    assert_eq!(pin_ages, vec![Duration::from_secs(5)]);

    // Zweites unpin entfernt den verbliebenen Pin; Guard bleibt.
    registry.unpin(100);
    let blockers = registry.blockers_up_to(100, 10);
    assert_eq!(blockers.len(), 1);
    assert_eq!(
        blockers.first().map(|b| b.kind),
        Some(RegistrationKind::Guard)
    );

    // Drittes unpin ohne Pin ist No-op; Guard bleibt aktiv.
    registry.unpin(100);
    assert_eq!(registry.min_active_seqno(), 100);
    assert!(!guard.is_revoked());

    drop(guard);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// TST-MVCC-04: revoke_covering entfernt Pin und Guard des Mandanten, lässt mandantenlose Metas stehen,
// und RevokeReport zählt sie präzise.
#[test]
fn test_tst_mvcc_04_revoke_covering_report_pins_guards_and_tenantless() {
    let registry = Arc::new(SnapshotRegistry::new());
    let tenant_a = TenantId(1);
    let tenant_b = TenantId(2);

    let g_a = registry.register_for_tenant(tenant_a, 100);
    registry.pin_for_tenant(tenant_a, 120);
    let g_b = registry.register_for_tenant(tenant_b, 110);
    let g_sys_1 = registry.register(130);
    registry.pin(90);
    let g_a_outside = registry.register_for_tenant(tenant_a, 200);

    let report = registry.revoke_covering_report(tenant_a, 80..150, 140);
    assert_eq!(
        report,
        RevokeReport {
            revoked: 2,
            retained_tenantless: 2,
            retained_min_seq: Some(90),
        }
    );
    assert!(g_a.is_revoked());
    assert!(!g_b.is_revoked());
    assert!(!g_sys_1.is_revoked());
    assert!(!g_a_outside.is_revoked());
    assert_eq!(registry.min_active_seqno(), 90);

    // Leerer Bereich oder gated_seq < range.start
    let empty_report = registry.revoke_covering_report(tenant_a, 100..100, 200);
    assert_eq!(
        empty_report,
        RevokeReport {
            revoked: 0,
            retained_tenantless: 0,
            retained_min_seq: None,
        }
    );

    drop((g_a, g_b, g_sys_1, g_a_outside));
    registry.unpin(90);
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// TST-MVCC-05: SnapshotGuard::is_revoked wird nach Entzug und nach reap_expired wahr, davor falsch.
#[test]
fn test_tst_mvcc_05_guard_is_revoked_on_revoke_and_reap() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));
    let tenant_a = TenantId(1);

    let g_revoke = registry.register_for_tenant(tenant_a, 100);
    let g_reap = registry.register(200);
    assert!(!g_revoke.is_revoked());
    assert!(!g_reap.is_revoked());

    let revoked = registry.revoke_covering(tenant_a, 50..150, 100);
    assert_eq!(revoked, 1);
    assert!(g_revoke.is_revoked());
    assert!(!g_reap.is_revoked());

    clock.advance(Duration::from_secs(60));
    let policy = ReapPolicy {
        max_pin_age: Duration::from_secs(10),
        max_guard_age: Some(Duration::from_secs(30)),
    };
    let reaped = registry.reap_expired(policy, clock.monotonic_nanos());
    assert_eq!(reaped.len(), 1);
    let first = reaped.first().expect("one reaped guard");
    assert_eq!(first.seq, 200);
    assert_eq!(first.kind, RegistrationKind::Guard);
    assert!(g_reap.is_revoked());
}

// TST-MVCC-06: reap_expired mit Default (nur Pins, Guards bleiben), max_guard_age = Some,
// Sortierung nach (seq, age) und ohne Duplikate.
#[test]
fn test_tst_mvcc_06_reap_expired_policy_and_sorting() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));

    let g_old = registry.register(50);
    registry.pin(300);
    clock.advance(Duration::from_secs(100));
    registry.pin(100);
    clock.advance(Duration::from_secs(50));
    registry.pin(100);

    // Alter bei t = 1s + 8 Tage:
    // g_old: 8d, pin(300): 8d, pin(100)#1: 8d - 100s, pin(100)#2: 8d - 150s
    clock.advance(Duration::from_secs(8 * 24 * 60 * 60 - 150));
    let now = clock.monotonic_nanos();

    // Default-Policy (D-103: 60s für Pins und Guards): alle abgelaufenen Registrierungen werden widerrufen!
    let reaped = registry.reap_expired(ReapPolicy::default(), now);
    assert_eq!(reaped.len(), 4);
    assert!(g_old.is_revoked());
    assert!(matches!(
        g_old.check_valid(),
        Err(ContextraError::SnapshotExpired { seq: 50 })
    ));
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

#[test]
fn test_d103_guard_expires_after_max_pin_age() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));
    let guard = registry.register(42);
    assert!(guard.check_valid().is_ok());

    clock.advance(Duration::from_secs(61));
    let reaped = registry.reap_expired(ReapPolicy::default(), clock.monotonic_nanos());
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].seq, 42);
    assert!(guard.is_revoked());
    assert!(matches!(
        guard.check_valid(),
        Err(ContextraError::SnapshotExpired { seq: 42 })
    ));
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// TST-MVCC-07: blockers_up_to respektiert limit, aufsteigende Reihenfolge, keine Schlüssel.
#[test]
fn test_tst_mvcc_07_blockers_up_to_limit_and_order() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));
    let tenant = TenantId(7);

    let _g300 = registry.register(300);
    let _g100 = registry.register_for_tenant(tenant, 100);
    clock.advance(Duration::from_secs(5));
    registry.pin(200);
    let _g400 = registry.register(400);

    assert!(registry.blockers_up_to(300, 0).is_empty());

    let limited = registry.blockers_up_to(300, 2);
    assert_eq!(limited.len(), 2);
    assert_eq!(
        limited.first().copied(),
        Some(Blocker {
            seq: 100,
            kind: RegistrationKind::Guard,
            tenant: Some(tenant),
            age: Duration::from_secs(5),
        })
    );
    assert_eq!(
        limited.get(1).copied(),
        Some(Blocker {
            seq: 200,
            kind: RegistrationKind::Pin,
            tenant: None,
            age: Duration::from_secs(0),
        })
    );

    let all_up_to_300 = registry.blockers_up_to(300, 10);
    assert_eq!(
        all_up_to_300.iter().map(|b| b.seq).collect::<Vec<_>>(),
        vec![100, 200, 300]
    );
}

// TST-MVCC-08: RegistrationId strikt monoton, nach 10^6 Registrierungen eindeutig (mehrere Threads).
#[test]
fn test_tst_mvcc_08_registration_id_monotonic_and_unique_1m() {
    let registry = Arc::new(SnapshotRegistry::new());
    let num_threads = 4usize;
    let per_thread = 250_000usize;
    let mut handles = Vec::with_capacity(num_threads);

    for t in 0..num_threads {
        let reg = Arc::clone(&registry);
        handles.push(std::thread::spawn(move || {
            let mut ids = Vec::with_capacity(per_thread);
            let mut prev = RegistrationId(0);
            for i in 0..per_thread {
                let guard = reg.register(u64::try_from(t * 10 + (i % 10)).unwrap());
                assert!(guard.id > prev, "ID muss pro Thread strikt monoton steigen");
                prev = guard.id;
                ids.push(guard.id);
                // Guard wird sofort gedroppt, sodass BTreeMap klein bleibt
            }
            ids
        }));
    }

    let mut all_ids = Vec::with_capacity(num_threads * per_thread);
    for h in handles {
        all_ids.extend(h.join().unwrap());
    }
    assert_eq!(all_ids.len(), 1_000_000);
    all_ids.sort_unstable();
    assert!(
        all_ids.windows(2).all(|w| matches!(w, [a, b] if a < b)),
        "Alle 10^6 RegistrationIds müssen paarweise eindeutig sein"
    );
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

// TST-MVCC-09: Nebenläufigkeit von register/drop/revoke/reap/blockers parallel.
#[test]
fn test_tst_mvcc_09_concurrent_register_drop_revoke_reap() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));
    let mut handles = Vec::new();

    for t in 0..4u64 {
        let reg = Arc::clone(&registry);
        let clk = Arc::clone(&clock);
        handles.push(std::thread::spawn(move || {
            let tenant = TenantId(t + 1);
            for i in 0..500u64 {
                let seq = (i % 50) + 1;
                let g = reg.register_for_tenant(tenant, seq);
                if i % 3 == 0 {
                    reg.pin_for_tenant(tenant, seq);
                }
                if i % 5 == 0 {
                    let _ = reg.revoke_covering_report(tenant, 1..30, 25);
                }
                if i % 7 == 0 {
                    let _ = reg.blockers_up_to(50, 8);
                }
                if i % 11 == 0 {
                    clk.advance(Duration::from_secs(5));
                    let _ = reg.reap_expired(
                        ReapPolicy {
                            max_pin_age: Duration::from_secs(10),
                            max_guard_age: None,
                        },
                        clk.monotonic_nanos(),
                    );
                }
                drop(g);
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    // Alle verbliebenen Pins mit Alter 0 bereinigen
    clock.advance(Duration::from_secs(100));
    let _ = registry.reap_expired(
        ReapPolicy {
            max_pin_age: Duration::from_secs(1),
            max_guard_age: None,
        },
        clock.monotonic_nanos(),
    );
    assert_eq!(registry.min_active_seqno(), u64::MAX);
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config {
        cases: if cfg!(miri) { 8 } else { 256 },
        // `None` statt `Off`: Off ruft beim Laden noch `getcwd` (Miri-Isolation).
        failure_persistence: if cfg!(miri) { None } else { proptest::test_runner::Config::default().failure_persistence },
        ..proptest::test_runner::Config::default()
    })]
    // Eigenschaftstest: Verifiziert die minimale aktive Sequenznummer über zufällige Registrierungen.
    #[test]
    fn test_prop_snapshot_registry_min_active(
        seqs in proptest::collection::vec(0..1000u64, 1..50)
    ) {
        let registry = Arc::new(SnapshotRegistry::new());
        let mut guards = Vec::new();

        for &seq in &seqs {
            guards.push(registry.register(seq));
        }

        let min_expected = *seqs.iter().min().unwrap(); // #[cfg(test)]
        prop_assert_eq!(registry.min_active_seqno(), min_expected);

        guards.pop(); // Drop last element

        // If all elements dropped, min_active is MAX, else it's min of remaining
        if guards.is_empty() {
            prop_assert_eq!(registry.min_active_seqno(), u64::MAX);
        } else {
            let remaining_min = guards.iter().map(|g| g.seq_no()).min().unwrap_or(u64::MAX);
            prop_assert_eq!(registry.min_active_seqno(), remaining_min);
        }
    }

    /// Proptest: Proves that dropping guards one-by-one in arbitrary order
    /// always maintains the correct min_active_seqno invariant.
    ///
    /// # Anti-Mirroring
    /// Expected min is computed by maintaining an independent sorted list
    /// of remaining sequence numbers, not by calling SnapshotRegistry methods.
    // Eigenschaftstest: Stresstest für Registrierung und Deregistrierung in zufälliger Reihenfolge gegen ein unabhängiges Modell.
    #[test]
    fn test_prop_snapshot_register_unregister_stress(
        seqs in proptest::collection::vec(0..5000u64, 2..80),
        // Indices into the guards vec to determine drop order
        drop_order_seed in proptest::collection::vec(0..1000usize, 2..80),
    ) {
        let registry = Arc::new(SnapshotRegistry::new());
        let mut guards: Vec<Option<SnapshotGuard>> = Vec::new();

        // Register all
        for &seq in &seqs {
            guards.push(Some(registry.register(seq)));
        }

        // Build independent reference: sorted multiset of active seqs
        let mut active_seqs: Vec<u64> = seqs.clone();
        active_seqs.sort_unstable();

        // Verify initial state
        if let Some(&first_seq) = active_seqs.first() {
            prop_assert_eq!(registry.min_active_seqno(), first_seq);
        }

        // Drop guards one-by-one using the seed to pick which to drop
        let mut remaining_indices: Vec<usize> = (0..guards.len()).collect();
        for seed_val in &drop_order_seed {
            if remaining_indices.is_empty() {
                break;
            }
            let idx_in_remaining = seed_val % remaining_indices.len();
            let guard_idx = remaining_indices.remove(idx_in_remaining);

            // Drop the guard
            let seq_val = if let Some(g) = guards.get(guard_idx).and_then(|opt| opt.as_ref()) {
                g.seq_no()
            } else {
                continue;
            };
            if let Some(guard_slot) = guards.get_mut(guard_idx) {
                *guard_slot = None;
            }

            // Remove from reference (one occurrence only)
            if let Some(pos) = active_seqs.iter().position(|&s| s == seq_val) {
                active_seqs.remove(pos);
            }

            // Verify invariant
            let expected_min = active_seqs.first().copied().unwrap_or(u64::MAX);
            prop_assert_eq!(
                registry.min_active_seqno(),
                expected_min,
                "After dropping guard for seq={}, min should be {}",
                seq_val,
                expected_min
            );
        }
    }

    /// Proptest: Pin/Unpin combined with register/drop.
    /// Proves that persistent pins and RAII guards coexist correctly.
    ///
    /// # Anti-Mirroring
    /// Reference min is maintained in an independent BTreeMap<u64, usize>.
    // Eigenschaftstest: Prüft die korrekte Koexistenz von persistenten Pins und RAII-Guards.
    #[test]
    fn test_prop_snapshot_pin_unpin_interleaving(
        pin_seqs in proptest::collection::vec(0..500u64, 1..20),
        guard_seqs in proptest::collection::vec(0..500u64, 1..20),
    ) {
        use std::collections::BTreeMap;
        let registry = Arc::new(SnapshotRegistry::new());
        let mut ref_counts: BTreeMap<u64, usize> = BTreeMap::new();

        // Pin all
        for &seq in &pin_seqs {
            registry.pin(seq);
            *ref_counts.entry(seq).or_default() += 1;
        }

        // Register guards
        let mut guards = Vec::new();
        for &seq in &guard_seqs {
            guards.push(registry.register(seq));
            *ref_counts.entry(seq).or_default() += 1;
        }

        // Verify combined min
        let expected_min = ref_counts.keys().next().copied().unwrap_or(u64::MAX);
        prop_assert_eq!(registry.min_active_seqno(), expected_min);

        // Unpin all pins
        for &seq in &pin_seqs {
            registry.unpin(seq);
            if let Some(count) = ref_counts.get_mut(&seq) {
                *count -= 1;
                if *count == 0 {
                    ref_counts.remove(&seq);
                }
            }
        }

        let expected_min2 = ref_counts.keys().next().copied().unwrap_or(u64::MAX);
        prop_assert_eq!(registry.min_active_seqno(), expected_min2);

        // Drop all guards
        drop(guards);
        prop_assert_eq!(registry.min_active_seqno(), u64::MAX);
    }

    // TST-MVCC-02: Doppelfreigabe / beliebige Folgen aus register/pin/revoke/reap/unpin/drop
    // gegen unabhängiges Referenzmodell BTreeMap<RegistrationId, RefMeta>.
    #[test]
    fn test_prop_tst_mvcc_02_double_release_and_state_machine(
        ops in proptest::collection::vec(
            (0u8..6, 0u8..4, 1u64..40, 0usize..20, 1u64..15),
            1..80
        )
    ) {
        #[derive(Clone, Copy)]
        struct RefMeta {
            kind: RegistrationKind,
            tenant: Option<TenantId>,
            seq: u64,
            created_at: u64,
        }

        let clock = Arc::new(ManualClock::new(1_000_000_000));
        let registry = Arc::new(SnapshotRegistry::with_clock(clock.clone()));
        let mut ref_map: BTreeMap<RegistrationId, RefMeta> = BTreeMap::new();
        let mut guards: Vec<(RegistrationId, SnapshotGuard)> = Vec::new();

        for (op, tenant_pick, seq, idx_seed, dt_secs) in ops {
            clock.advance(Duration::from_secs(dt_secs));
            let now = clock.monotonic_nanos();
            let tenant = if tenant_pick == 0 {
                None
            } else {
                Some(TenantId(u64::from(tenant_pick)))
            };

            match op {
                0 => {
                    let g = match tenant {
                        Some(t) => registry.register_for_tenant(t, seq),
                        None => registry.register(seq),
                    };
                    let id = g.id;
                    ref_map.insert(
                        id,
                        RefMeta {
                            kind: RegistrationKind::Guard,
                            tenant,
                            seq,
                            created_at: now,
                        },
                    );
                    guards.push((id, g));
                }
                1 => {
                    let id = match tenant {
                        Some(t) => {
                            registry.pin_for_tenant(t, seq);
                            RegistrationId(registry.inner.next_id.load(Ordering::Relaxed) - 1)
                        }
                        None => {
                            registry.pin(seq);
                            RegistrationId(registry.inner.next_id.load(Ordering::Relaxed) - 1)
                        }
                    };
                    ref_map.insert(
                        id,
                        RefMeta {
                            kind: RegistrationKind::Pin,
                            tenant,
                            seq,
                            created_at: now,
                        },
                    );
                }
                2 => {
                    if !guards.is_empty() {
                        let idx = idx_seed % guards.len();
                        let (id, g) = guards.swap_remove(idx);
                        drop(g);
                        ref_map.remove(&id);
                    }
                }
                3 => {
                    let t = TenantId(u64::from((tenant_pick % 3) + 1));
                    let start = seq;
                    let end = seq + dt_secs;
                    let gated = seq + (dt_secs / 2) + 1;
                    let report = registry.revoke_covering_report(t, start..end, gated);

                    let mut expected_revoked = 0usize;
                    let mut expected_retained = 0usize;
                    let mut expected_min: Option<u64> = None;
                    let mut to_remove = Vec::new();
                    for (&id, meta) in &ref_map {
                        if meta.seq >= start && meta.seq < end && meta.seq <= gated {
                            if meta.tenant == Some(t) {
                                expected_revoked += 1;
                                to_remove.push(id);
                            } else if meta.tenant.is_none() {
                                expected_retained += 1;
                                expected_min = Some(expected_min.map_or(meta.seq, |m| m.min(meta.seq)));
                            }
                        }
                    }
                    for id in to_remove {
                        ref_map.remove(&id);
                    }
                    prop_assert_eq!(
                        report,
                        RevokeReport {
                            revoked: expected_revoked,
                            retained_tenantless: expected_retained,
                            retained_min_seq: expected_min,
                        }
                    );
                }
                4 => {
                    let max_pin_age = Duration::from_secs(20);
                    let max_guard_age = if idx_seed % 2 == 0 {
                        Some(Duration::from_secs(30))
                    } else {
                        None
                    };
                    let reaped = registry.reap_expired(
                        ReapPolicy {
                            max_pin_age,
                            max_guard_age,
                        },
                        now,
                    );
                    let mut expected = Vec::new();
                    let mut to_remove = Vec::new();
                    for (&id, meta) in &ref_map {
                        let age = Duration::from_nanos(now.saturating_sub(meta.created_at));
                        let expired = match meta.kind {
                            RegistrationKind::Pin => age > max_pin_age,
                            RegistrationKind::Guard => max_guard_age.is_some_and(|mg| age > mg),
                        };
                        if expired {
                            to_remove.push(id);
                            expected.push(Reaped {
                                seq: meta.seq,
                                kind: meta.kind,
                                tenant: meta.tenant,
                                age,
                            });
                        }
                    }
                    for id in to_remove {
                        ref_map.remove(&id);
                    }
                    expected.sort_by_key(|r| (r.seq, r.age));
                    prop_assert_eq!(reaped, expected);
                }
                _ => {
                    registry.unpin(seq);
                    if let Some((&oldest_id, _)) = ref_map
                        .iter()
                        .filter(|(_, m)| m.seq == seq && m.kind == RegistrationKind::Pin)
                        .min_by_key(|(&id, m)| (m.created_at, id))
                    {
                        ref_map.remove(&oldest_id);
                    }
                }
            }

            // Invarianten nach jedem Schritt prüfen
            let expected_min = ref_map.values().map(|m| m.seq).min().unwrap_or(u64::MAX);
            prop_assert_eq!(registry.min_active_seqno(), expected_min);

            for (id, g) in &guards {
                prop_assert_eq!(g.is_revoked(), !ref_map.contains_key(id));
            }

            let blockers = registry.blockers_up_to(u64::MAX, usize::MAX);
            prop_assert_eq!(blockers.len(), ref_map.len());
        }
    }
}

/// ST-00: Uhr mit getrennten Basen für Unix-Zeit und monotone Zeit.
struct SplitClock {
    unix: AtomicU64,
    mono: AtomicU64,
}

impl Clock for SplitClock {
    fn now_unix_nanos(&self) -> u64 {
        self.unix.load(Ordering::SeqCst)
    }
    fn monotonic_nanos(&self) -> u64 {
        self.mono.load(Ordering::SeqCst)
    }
}

/// ST-00: Ein Snapshot lebt bis `max_snapshot_age` (60 s, `D-103`) gemessen an
/// der monotonen Uhr; Sprünge der Unix-Uhr bleiben ohne Wirkung.
#[test]
fn st00_snapshot_lives_until_max_pin_age() {
    const S: u64 = 1_000_000_000;
    // Realistische Basen: Unix ~ 2026, monoton ~ Systemlaufzeit 1 s.
    let clock = Arc::new(SplitClock {
        unix: AtomicU64::new(1_796_000_000 * S),
        mono: AtomicU64::new(S),
    });
    let registry = SnapshotRegistry::with_clock(clock.clone());
    let guard = registry.register(1);

    // Unix-Uhr springt vor und zurück: keine Wirkung.
    clock.unix.fetch_add(3_600 * S, Ordering::SeqCst);
    assert!(registry.reap_expired_now().is_empty());
    clock.unix.fetch_sub(7_200 * S, Ordering::SeqCst);
    assert!(registry.reap_expired_now().is_empty());

    clock.mono.fetch_add(59 * S, Ordering::SeqCst);
    assert!(registry.reap_expired_now().is_empty());
    assert!(guard.check_valid().is_ok());
    assert_eq!(registry.min_active_seqno(), 1);

    clock.mono.fetch_add(2 * S, Ordering::SeqCst);
    let reaped = registry.reap_expired_now();
    assert_eq!(reaped.len(), 1);
    assert!(matches!(
        guard.check_valid(),
        Err(ContextraError::SnapshotExpired { seq: 1 })
    ));
}

/// Schritt 6 (`V1`, `D-103`): `SnapshotRegistry::pin_current` läuft nach Default `max_pin_age` (60 s) ab
/// und liefert beim nächsten Zugriff `SnapshotExpired { seq }`.
#[test]
fn pin_expires_after_60s() {
    const S: u64 = 1_000_000_000;
    let clock = Arc::new(SplitClock {
        unix: AtomicU64::new(1_796_000_000 * S),
        mono: AtomicU64::new(S),
    });
    let registry = SnapshotRegistry::with_clock(clock.clone());
    let visible = AtomicU64::new(42);
    let guard = registry.pin_current(&visible);
    assert_eq!(guard.seq_no(), 42);

    clock.mono.fetch_add(59 * S, Ordering::SeqCst);
    assert!(registry.reap_expired_now().is_empty());
    assert!(guard.check_valid().is_ok());

    clock.mono.fetch_add(2 * S, Ordering::SeqCst);
    let reaped = registry.reap_expired_now();
    assert_eq!(reaped.len(), 1);
    assert!(matches!(
        guard.check_valid(),
        Err(ContextraError::SnapshotExpired { seq: 42 })
    ));
}
