//! Legal Hold (`AP4`, `L-8`, `D-231`): Ein gehaltenes Dokument wird `Restricted` statt gelöscht,
//! auch nach Neustart, und nach der Aufhebung wird die Löschung nachgeholt. Jede Prüfung läuft
//! unverschlüsselt und verschlüsselt (`L-1`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::path::Path;
use std::sync::Arc;

use contextra_engine::{
    CollectionHandle, Engine, EngineConfig, EraseOptions, EraseStage, EraseTarget, ErasureEvidence,
    ExpectedVersion, SecretString,
};
use contextra_store::LsmConfig;
use contextra_testkit::crash_vfs::{CrashPolicy, CrashVfs};
use contextra_types::{AwaitLevel, ContextraError, DeploymentProfile, TenantId};
use support::*;

const CANARY: &str = "zzhaltemich4711";

fn cfg(dir: &Path, encrypted: bool) -> EngineConfig {
    EngineConfig::new(LsmConfig {
        path: dir.to_path_buf(),
        encryption_passphrase: encrypted
            .then(|| Arc::new(SecretString::new("legal-hold-passphrase".to_string()))),
        profile: Some(DeploymentProfile::Micro),
        ..LsmConfig::default()
    })
}

fn holds_bytes(dir: &Path, needle: &str) -> bool {
    std::fs::read_dir(dir).unwrap().any(|e| {
        let path = e.unwrap().path();
        if path.is_dir() {
            holds_bytes(&path, needle)
        } else {
            std::fs::read(&path)
                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        }
    })
}

async fn erase(col: &CollectionHandle, doc: &str) -> contextra_types::Result<EraseStage> {
    col.erase(
        EraseTarget::Document { doc_key: key(doc) },
        AwaitLevel::Purged,
    )
    .await
    .map(|o| o.stage)
}

async fn assert_hidden_and_restricted(col: &CollectionHandle, context: &str) {
    assert_eq!(texts(col, "a").await, None, "{context}: get");
    assert!(
        !text_hits(col, CANARY).await.contains(&key("a")),
        "{context}: Textsuche"
    );
    assert!(
        !vector_hits(col).await.contains(&key("a")),
        "{context}: Vektorsuche"
    );
    assert_eq!(
        col.erasure_evidence(&key("a")).await.unwrap(),
        ErasureEvidence::Restricted,
        "{context}: Nachweis"
    );
    assert!(col.erasure_receipt(&key("a")).await.unwrap().is_none());
}

async fn assert_frozen(col: &CollectionHandle) {
    let upsert = col
        .upsert(write("a", "ersetzt", 1, ExpectedVersion::Any))
        .await;
    assert!(
        matches!(upsert, Err(ContextraError::PolicyViolation(_))),
        "{upsert:?}"
    );
}

async fn setup(dir: &Path, encrypted: bool) -> (Engine, CollectionHandle) {
    let (engine, col) = open_with(cfg(dir, encrypted)).await;
    col.insert(write("a", CANARY, 2, ExpectedVersion::Absent))
        .await
        .unwrap();
    col.insert(write("b", "bleibt", 1, ExpectedVersion::Absent))
        .await
        .unwrap();
    (engine, col)
}

async fn hold_erase_release(encrypted: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = setup(dir.path(), encrypted).await;
    col.set_hold(&key("a"), "az-1", "az").await.unwrap();
    col.set_hold(&key("a"), "az-2", "az").await.unwrap();
    assert_frozen(&col).await;
    let delete = col.delete(&key("a"), ExpectedVersion::Any).await;
    assert!(
        matches!(delete, Err(ContextraError::PolicyViolation(_))),
        "{delete:?}"
    );
    assert_eq!(
        texts(&col, "a").await.unwrap().len(),
        2,
        "Hold sperrt nicht"
    );

    assert_eq!(erase(&col, "a").await.unwrap(), EraseStage::Restricted);
    assert_hidden_and_restricted(&col, "selber Prozess").await;
    // Die Lesesperre hält andere Löschungen nicht auf.
    col.insert(write("c", "fremd", 1, ExpectedVersion::Absent))
        .await
        .unwrap();
    assert_eq!(erase(&col, "c").await.unwrap(), EraseStage::Purged);
    assert_frozen(&col).await;
    engine.resume_erasures().await.unwrap();
    col.purge_retired().await.unwrap();
    col.compact_now().await.unwrap();
    assert_hidden_and_restricted(&col, "nach Wartung").await;
    drop(col);
    engine.close().await.unwrap();

    let (engine, col) = reopen(cfg(dir.path(), encrypted)).await;
    engine.resume_erasures().await.unwrap();
    assert_hidden_and_restricted(&col, "nach Neustart").await;
    assert_eq!(erase(&col, "a").await.unwrap(), EraseStage::Restricted);
    if !encrypted {
        assert!(holds_bytes(dir.path(), CANARY), "gehaltene Daten fehlen");
    }

    let state = col.release_hold(&key("a"), "az-1").await.unwrap();
    assert_eq!(state.holds.len(), 1);
    assert_hidden_and_restricted(&col, "ein Hold bleibt").await;

    let state = col.release_hold(&key("a"), "az-2").await.unwrap();
    assert!(state.holds.is_empty() && !state.restricted, "{state:?}");
    let evidence = col.erasure_evidence(&key("a")).await.unwrap();
    assert!(
        matches!(evidence, ErasureEvidence::Purged { .. }),
        "{evidence:?}"
    );
    assert_eq!(texts(&col, "b").await.unwrap(), ["bleibt 0"]);
    drop(col);
    engine.close().await.unwrap();
    assert!(!holds_bytes(dir.path(), CANARY), "Rest nach der Aufhebung");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gehaltenes_dokument_wird_restricted_und_nachgeholt_klartext() {
    hold_erase_release(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gehaltenes_dokument_wird_restricted_und_nachgeholt_verschluesselt() {
    hold_erase_release(true).await;
}

/// Der Hold übersteht den Neustart auch ohne Löschverlangen, und ein physisch entferntes
/// Dokument lässt sich nicht mehr halten.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_ueberlebt_neustart_und_braucht_ein_lebendes_dokument() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = setup(dir.path(), false).await;
    col.set_hold(&key("a"), "az-1", "az").await.unwrap();
    // Eine fremde Löschung verdichtet das Journal; der Hold muss darin bleiben.
    assert_eq!(erase(&col, "b").await.unwrap(), EraseStage::Purged);
    drop(col);
    engine.close().await.unwrap();

    let (engine, col) = reopen(cfg(dir.path(), false)).await;
    assert_eq!(col.hold_state(&key("a")).await.unwrap().holds.len(), 1);
    assert_frozen(&col).await;
    let state = col.release_hold(&key("a"), "az-1").await.unwrap();
    assert!(!state.restricted);
    assert_eq!(texts(&col, "a").await.unwrap().len(), 2, "nichts verlangt");
    col.delete(&key("a"), ExpectedVersion::Any).await.unwrap();
    col.purge_retired().await.unwrap();
    let late = col.set_hold(&key("a"), "zu-spaet", "az").await;
    assert!(matches!(late, Err(ContextraError::NotFound(_))), "{late:?}");
    drop(col);
    engine.close().await.unwrap();
}

/// `B-781`: Ein nur ausgeblendetes Dokument liegt noch auf der Platte und muss sich halten
/// lassen, sonst entfernt es `purge_retired` trotz Legal Hold.
async fn hold_on_hidden(encrypted: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = setup(dir.path(), encrypted).await;
    col.delete(&key("a"), ExpectedVersion::Any).await.unwrap();
    col.set_hold(&key("a"), "az-1", "az").await.unwrap();
    col.compact_now().await.unwrap();
    // Nach der Verdichtung liegt der Stand nur noch in der abgelösten Generation.
    col.set_hold(&key("a"), "az-2", "az").await.unwrap();
    assert_eq!(
        col.purge_retired().await.unwrap().stage,
        EraseStage::Restricted
    );
    drop(col);
    engine.close().await.unwrap();

    let (engine, col) = reopen(cfg(dir.path(), encrypted)).await;
    assert_eq!(col.hold_state(&key("a")).await.unwrap().holds.len(), 2);
    assert_eq!(
        col.purge_retired().await.unwrap().stage,
        EraseStage::Restricted
    );
    if !encrypted {
        assert!(holds_bytes(dir.path(), CANARY), "gehaltene Daten fehlen");
    }
    col.release_hold(&key("a"), "az-1").await.unwrap();
    col.release_hold(&key("a"), "az-2").await.unwrap();
    assert_eq!(col.purge_retired().await.unwrap().stage, EraseStage::Purged);
    drop(col);
    engine.close().await.unwrap();
    assert!(!holds_bytes(dir.path(), CANARY), "Rest nach der Aufhebung");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ausgeblendetes_dokument_laesst_sich_halten_klartext() {
    hold_on_hidden(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ausgeblendetes_dokument_laesst_sich_halten_verschluesselt() {
    hold_on_hidden(true).await;
}

/// `B-749e`: Ein lebend gehaltenes Dokument mit verlangter Löschung ist nur gesperrt, nie
/// ausgeblendet. `purge_retired` darf trotzdem nie `Purged` melden, auch nicht nach Neustart
/// oder neben anderer, ausführbarer Arbeit.
async fn purge_on_restricted(encrypted: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = setup(dir.path(), encrypted).await;
    col.set_hold(&key("a"), "az-1", "az").await.unwrap();
    assert_eq!(erase(&col, "a").await.unwrap(), EraseStage::Restricted);
    assert_eq!(
        col.purge_retired().await.unwrap().stage,
        EraseStage::Restricted,
        "ohne andere Arbeit"
    );
    col.delete(&key("b"), ExpectedVersion::Any).await.unwrap();
    assert_eq!(
        col.purge_retired().await.unwrap().stage,
        EraseStage::Restricted,
        "neben anderer Arbeit"
    );
    drop(col);
    engine.close().await.unwrap();

    let (engine, col) = reopen(cfg(dir.path(), encrypted)).await;
    assert_eq!(
        col.purge_retired().await.unwrap().stage,
        EraseStage::Restricted,
        "nach Neustart"
    );
    let tenant = engine
        .erase_tenant(TenantId::SYSTEM, &EraseOptions::default())
        .await;
    assert!(tenant.is_err(), "erase_tenant umgeht den Hold: {tenant:?}");
    assert_hidden_and_restricted(&col, "nach abgelehntem erase_tenant").await;
    if !encrypted {
        assert!(holds_bytes(dir.path(), CANARY), "gehaltene Daten fehlen");
    }
    col.release_hold(&key("a"), "az-1").await.unwrap();
    assert_eq!(col.purge_retired().await.unwrap().stage, EraseStage::Purged);
    drop(col);
    engine.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn purge_retired_meldet_gesperrte_loeschung_nie_purged_klartext() {
    purge_on_restricted(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn purge_retired_meldet_gesperrte_loeschung_nie_purged_verschluesselt() {
    purge_on_restricted(true).await;
}

/// Fail-closed: Ist `holds.bin` beschädigt, wird nichts als gelöscht gemeldet und nichts
/// entfernt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unlesbarer_hold_stand_meldet_keine_loeschung() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = setup(dir.path(), false).await;
    col.set_hold(&key("a"), "az-1", "az").await.unwrap();
    col.set_hold(&key("a"), "az-2", "az").await.unwrap();
    drop(col);
    engine.close().await.unwrap();

    let holds = dir.path().join("erasure").join("holds.bin");
    let mut bytes = std::fs::read(&holds).unwrap();
    *bytes.get_mut(20).unwrap() ^= 0xFF;
    std::fs::write(&holds, bytes).unwrap();

    match Engine::open(cfg(dir.path(), false)).await {
        Err(_) => {}
        Ok(engine) => {
            let col = engine
                .collection(contextra_types::TenantId::SYSTEM, &name())
                .await;
            if let Ok(col) = col {
                let outcome = erase(&col, "a").await;
                assert!(outcome.is_err(), "{outcome:?}");
                let evidence = col.erasure_evidence(&key("a")).await;
                assert!(evidence.is_err(), "{evidence:?}");
                assert!(col.purge_retired().await.is_err());
            }
            let _ = engine.close().await;
        }
    }
    assert!(holds_bytes(dir.path(), CANARY), "Daten dürfen nicht fehlen");
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Erase,
    Release,
}

/// Stromausfall nach `at` Operationen während `erase` bzw. `release_hold`. Danach: Der Hold ist
/// da oder die Aufhebung gilt, nie meldet ein gehaltenes Dokument `Purged`, und nach der
/// (wiederholten) Aufhebung endet alles so, wie es quittiert wurde.
async fn crash_sweep(phase: Phase, policy: CrashPolicy) {
    let ops = {
        let (vfs, dir) = fresh_vfs(1);
        let (engine, col) = prepare(&vfs, dir.path(), phase).await;
        let start = vfs.op_count();
        act(&col, phase).await.unwrap();
        let ops = vfs.op_count() - start;
        drop(col);
        engine.close().await.unwrap();
        ops
    };
    assert!(ops >= 3, "Vorbedingung: {ops}");
    // Das Nachholen ist eine ganze Löschung: höchstens rund 40 Abbruchstellen, gleichmäßig.
    for at in (0..=ops).step_by(usize::try_from(ops / 40 + 1).unwrap()) {
        let ctx = format!("{phase:?}, Op {at}/{ops}, {policy:?}");
        let (vfs, dir) = fresh_vfs(at);
        let (engine, col) = prepare(&vfs, dir.path(), phase).await;
        vfs.crash_after(vfs.op_count() + at);
        let done = act(&col, phase).await.is_ok();
        drop(col);
        drop(engine);
        let after = vfs.restart(policy.clone());
        let (engine, col) = reopen(crash_cfg(&after, dir.path())).await;
        engine
            .resume_erasures()
            .await
            .unwrap_or_else(|e| panic!("{ctx}: Fortsetzen: {e}"));
        let held = !col.hold_state(&key("a")).await.unwrap().holds.is_empty();
        let evidence = col.erasure_evidence(&key("a")).await.unwrap();
        match (held, &evidence) {
            (true, ErasureEvidence::Restricted) => {
                assert_eq!(texts(&col, "a").await, None, "{ctx}");
            }
            // Der Abbruch kam vor der Annahme der Löschung.
            (true, ErasureEvidence::Active) => {
                assert!(matches!(phase, Phase::Erase) && !done, "{ctx}");
                assert_eq!(texts(&col, "a").await.unwrap().len(), 2, "{ctx}");
            }
            (false, ErasureEvidence::Purged { .. }) => {
                assert!(matches!(phase, Phase::Release), "{ctx}");
            }
            // Ohne Marken eines lebenden Aufrufers kann der Scan offen bleiben.
            (false, ErasureEvidence::Unscanned) => {
                assert!(matches!(phase, Phase::Release), "{ctx}");
            }
            other => panic!("{ctx}: {other:?}"),
        }
        if held {
            if done && matches!(phase, Phase::Erase) {
                assert_eq!(evidence, ErasureEvidence::Restricted, "{ctx}");
            }
            assert!(
                !(done && matches!(phase, Phase::Release)),
                "{ctx}: Aufhebung verloren"
            );
            col.release_hold(&key("a"), "az-1").await.unwrap();
        }
        let restricted_or_asked = !matches!(evidence, ErasureEvidence::Active);
        if restricted_or_asked {
            assert_eq!(texts(&col, "a").await, None, "{ctx}: nachgeholt");
        }
        assert!(
            !col.hold_state(&key("a")).await.unwrap().restricted,
            "{ctx}"
        );
        assert_eq!(texts(&col, "b").await.unwrap(), ["bleibt 0"], "{ctx}");
        drop(col);
        engine.close().await.unwrap();
    }
}

async fn prepare(vfs: &CrashVfs, dir: &Path, phase: Phase) -> (Engine, CollectionHandle) {
    let (engine, col) = open_with(crash_cfg(vfs, dir)).await;
    col.insert(write("a", CANARY, 2, ExpectedVersion::Absent))
        .await
        .unwrap();
    col.insert(write("b", "bleibt", 1, ExpectedVersion::Absent))
        .await
        .unwrap();
    col.set_hold(&key("a"), "az-1", "az").await.unwrap();
    if matches!(phase, Phase::Release) {
        assert_eq!(erase(&col, "a").await.unwrap(), EraseStage::Restricted);
    }
    (engine, col)
}

async fn act(col: &CollectionHandle, phase: Phase) -> contextra_types::Result<()> {
    match phase {
        Phase::Erase => erase(col, "a").await.map(|_| ()),
        Phase::Release => col.release_hold(&key("a"), "az-1").await.map(|_| ()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absturz_beim_loeschverlangen_bleibt_beim_hold() {
    crash_sweep(Phase::Erase, CrashPolicy::DropUnsynced).await;
    crash_sweep(Phase::Erase, CrashPolicy::KeepAll).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absturz_beim_nachholen_verliert_die_loeschung_nicht() {
    crash_sweep(Phase::Release, CrashPolicy::DropUnsynced).await;
    crash_sweep(Phase::Release, CrashPolicy::KeepAll).await;
}

/// Alte Fassungen eines gehaltenen Dokuments räumt auch `purge_retired` nicht weg.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn purge_retired_laesst_gehaltene_dokumente_aus() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = setup(dir.path(), false).await;
    col.upsert(write("a", "neu", 1, ExpectedVersion::Any))
        .await
        .unwrap();
    col.set_hold(&key("a"), "az-1", "az").await.unwrap();
    let outcome = col.purge_retired().await.unwrap();
    assert_eq!(outcome.stage, EraseStage::Restricted);
    assert!(holds_bytes(dir.path(), CANARY), "alte Fassung entfernt");
    drop(col);
    engine.close().await.unwrap();
}

/// `set_hold` und `erase` desselben Dokuments gleichzeitig: Ein erfolgreich gesetzter Hold und
/// eine als `Purged` gemeldete Löschung schließen sich aus.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gleichzeitiger_hold_und_erase_melden_nie_beide_erfolg() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = open_with(cfg(dir.path(), false)).await;
    for i in 0..24u32 {
        let doc = format!("rennen-{i}");
        col.insert(write(&doc, CANARY, 1, ExpectedVersion::Absent))
            .await
            .unwrap();
        let hold = {
            let (col, doc) = (col.clone(), doc.clone());
            async move { col.set_hold(&key(&doc), "az-1", "az").await }
        };
        let loeschung = {
            let (col, doc) = (col.clone(), doc.clone());
            async move { erase(&col, &doc).await }
        };
        // Abwechselnd zuerst gestartet, damit beide Reihenfolgen vorkommen können.
        let (hold, stufe) = if i % 2 == 0 {
            let a = tokio::spawn(hold);
            let b = tokio::spawn(loeschung);
            (a.await.unwrap(), b.await.unwrap())
        } else {
            let b = tokio::spawn(loeschung);
            let a = tokio::spawn(hold);
            (a.await.unwrap(), b.await.unwrap())
        };
        let beleg = col.erasure_evidence(&key(&doc)).await.unwrap();
        match (hold, stufe.unwrap()) {
            (Ok(()), EraseStage::Restricted) => {
                assert_eq!(beleg, ErasureEvidence::Restricted, "{doc}");
                col.release_hold(&key(&doc), "az-1").await.unwrap();
                let beleg = col.erasure_evidence(&key(&doc)).await.unwrap();
                assert!(
                    matches!(beleg, ErasureEvidence::Purged { .. }),
                    "{doc}: {beleg:?}"
                );
            }
            (
                Err(ContextraError::NotFound(_) | ContextraError::Conflict(_)),
                EraseStage::Purged,
            ) => {
                // Die Engine selbst scannt die Platte nicht: ohne Fassade bleibt der Beleg
                // `Unscanned`; die Reste prüft die Bytesuche am Ende.
                assert!(
                    matches!(
                        beleg,
                        ErasureEvidence::Purged { .. } | ErasureEvidence::Unscanned
                    ),
                    "{doc}: {beleg:?}"
                );
            }
            (hold, stufe) => panic!("{doc}: Hold {hold:?}, Löschung {stufe:?}, {beleg:?}"),
        }
        assert_eq!(texts(&col, &doc).await, None, "{doc}");
    }
    drop(col);
    engine.close().await.unwrap();
    assert!(!holds_bytes(dir.path(), CANARY), "Rest nach den Löschungen");
}

/// Ein Hold, der erst nach Annahme einer noch offenen Löschung kommt, meldet keinen Erfolg.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_waehrend_offener_loeschung_wird_abgewiesen() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, col) = setup(dir.path(), false).await;
    let pin = engine.storage().pin_current();
    assert_eq!(erase(&col, "a").await.unwrap(), EraseStage::Purging);
    let hold = col.set_hold(&key("a"), "zu-spaet", "az").await;
    assert!(
        matches!(
            hold,
            Err(ContextraError::Conflict(_) | ContextraError::NotFound(_))
        ),
        "{hold:?}"
    );
    drop(pin);
    engine.resume_erasures().await.unwrap();
    let beleg = col.erasure_evidence(&key("a")).await.unwrap();
    assert!(
        matches!(
            beleg,
            ErasureEvidence::Purged { .. } | ErasureEvidence::Unscanned
        ),
        "{beleg:?}"
    );
    drop(col);
    engine.close().await.unwrap();
    assert!(!holds_bytes(dir.path(), CANARY), "Rest nach dem Abschluss");
}
