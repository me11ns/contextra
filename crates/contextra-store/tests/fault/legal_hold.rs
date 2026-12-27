//! Legal Hold im Store (`AP4`, `L-8`, `D-231`): dauerhaft über Neustart und Stromausfall, vor
//! jedem Löschauftrag, fail-closed bei unlesbarem Journal, ohne Rest nach der Aufhebung.

use crate::fsync_sites::Disk;
use bytes::Bytes;
use contextra_ports::erasure::{
    EraseRequest, EraseTarget, ErasureError, ErasurePolicy, ErasureReason, KeyPattern,
    KeyRevocationTarget, KeyScope, ResolvedScope, TargetKind, Verdict,
};
use contextra_ports::{
    CatalogColId, CommitOutcome, CommitRequest, ErasureId, StagedOp, StorageEngine,
};
use contextra_store::record::manifest_key;
use contextra_store::{LsmConfig, LsmStorage};
use contextra_testkit::crash_vfs::CrashPolicy;
use contextra_types::{ContextraError, DocKey, TenantId, TxId};
use std::sync::Arc;

const DOC: &str = "zzholddockey4711";
const RECORD: &[u8] = b"t:0:c:1:r:hold-record";
const T: TenantId = TenantId::SYSTEM;
const C: CatalogColId = CatalogColId(1);
const T32: u32 = 0;
const C32: u32 = 1;

fn doc() -> DocKey {
    DocKey::try_new(DOC.as_bytes().to_vec()).expect("doc key")
}

fn exact(key: &[u8]) -> KeyScope {
    KeyScope::new(vec![(KeyPattern::Exact(key.to_vec()), Verdict::In)]).expect("scope")
}

async fn hold(store: &LsmStorage, id: &str) -> contextra_types::Result<()> {
    store
        .set_legal_hold(T32, C32, DOC, id, "grund")
        .await
        .map(|_| ())
}

async fn restrict(store: &LsmStorage) -> contextra_types::Result<()> {
    store
        .mark_held_doc_restricted(T32, C32, DOC, exact(RECORD), None)
        .await
        .map(|_| ())
}

async fn release(store: &LsmStorage, id: &str) -> contextra_types::Result<()> {
    store
        .release_legal_hold(T32, C32, DOC, id)
        .await
        .map(|_| ())
}

fn config(disk: &Disk, encrypted: bool) -> LsmConfig {
    LsmConfig {
        encryption_passphrase: encrypted.then(|| {
            Arc::new(contextra_crypto::SecretString::new(
                "hold-passphrase".into(),
            ))
        }),
        ..disk.cfg()
    }
}

async fn open(disk: &Disk, encrypted: bool) -> LsmStorage {
    LsmStorage::open(config(disk, encrypted))
        .await
        .expect("open")
}

fn put(key: &[u8]) -> CommitRequest {
    CommitRequest::SubmitBatch {
        ops: vec![StagedOp::KvPut {
            key: Bytes::copy_from_slice(key),
            value: Bytes::from_static(b"inhalt"),
        }],
    }
}

async fn filled(disk: &Disk, encrypted: bool) -> LsmStorage {
    let store = open(disk, encrypted).await;
    store
        .submit_commit(put(RECORD))
        .await
        .into_result()
        .expect("put");
    store
}

async fn visible(store: &LsmStorage) -> bool {
    store
        .get_tracked(TxId::new(0), RECORD)
        .await
        .expect("get")
        .is_some()
}

fn plan(key: Vec<u8>) -> (EraseRequest, ResolvedScope) {
    let id = ErasureId([0x41; 16]);
    let target = EraseTarget::Document {
        tenant: T,
        collection: "c".into(),
        key: DOC.into(),
    };
    let scope = ResolvedScope::new(
        id,
        TargetKind::Document,
        &target,
        KeyScope::new(vec![(KeyPattern::Exact(key), Verdict::In)]).expect("scope"),
        vec![],
        0,
    );
    let req = EraseRequest {
        id,
        target,
        reason: ErasureReason::UserRequest,
        policy: ErasurePolicy::default(),
    };
    (req, scope)
}

/// Ob der Dokumentschlüssel in einer Datei des Löschkerns steht (flüchtig oder dauerhaft).
fn journal_names_doc(disk: &Disk) -> bool {
    disk.vfs
        .inner
        .snapshot_tree()
        .find(DOC.as_bytes())
        .iter()
        .any(|p| p.starts_with(disk.dir().join("erasure")))
}

async fn hold_blocks(encrypted: bool) {
    let disk = Disk::new();
    let store = filled(&disk, encrypted).await;
    hold(&store, "az-1").await.expect("hold");

    let manifest = manifest_key(T, C, &doc()).to_vec();
    let intent = format!("erase-intent:0:1:{DOC}").into_bytes();
    for key in [manifest.clone(), intent] {
        let (req, scope) = plan(key);
        let accepted = store.erasure_kernel().accept(&req, &scope).await;
        assert!(
            matches!(accepted, Err(ErasureError::InvalidTransition)),
            "{accepted:?}"
        );
    }
    assert!(store.erasure_kernel().open_jobs().is_empty());
    let write = store.submit_commit(put(&manifest)).await;
    assert!(
        matches!(
            write,
            CommitOutcome::Rejected(ContextraError::PolicyViolation(_))
        ),
        "{write:?}"
    );
    let direct = store.put(TxId::new(7), &manifest, b"neu").await;
    let direct = match direct {
        Ok(()) => store.commit(TxId::new(7)).await,
        Err(e) => Err(e),
    };
    assert!(
        matches!(direct, Err(ContextraError::PolicyViolation(_))),
        "{direct:?}"
    );
    let dropped = store
        .submit_commit(CommitRequest::DropCollection {
            tenant: T,
            name: contextra_ports::CollectionName::try_new("c").expect("name"),
            intent_key: Bytes::from_static(b"erase-col-intent:0:1"),
            intent_value: Bytes::from_static(b"x"),
        })
        .await;
    assert!(
        matches!(
            dropped,
            CommitOutcome::Rejected(ContextraError::PolicyViolation(_))
        ),
        "{dropped:?}"
    );
    store.close().await.expect("close");
}

/// Der Widerruf des Dokument-DEK ist für ein gehaltenes Dokument gesperrt, auch wenn der
/// Löschbereich das Dokument nicht nennt (`D-231` „Offen“).
#[tokio::test]
async fn dek_widerruf_eines_gehaltenen_dokuments_wird_abgelehnt() {
    let disk = Disk::new();
    let store = filled(&disk, true).await;
    hold(&store, "az-1").await.expect("hold");
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"CTX-DOC-DEK-V1");
    hasher.update(&store.store_id());
    hasher.update(&0u64.to_le_bytes());
    hasher.update(&C32.to_le_bytes());
    hasher.update(DOC.as_bytes());
    let id_hash = *hasher
        .finalize()
        .as_bytes()
        .first_chunk::<16>()
        .expect("16 Byte");
    let target = KeyRevocationTarget {
        kind: KeyRevocationTarget::KIND_DOCUMENT,
        id_hash,
    };
    let (req, scope) = plan(b"t:0:c:1:r:fremd".to_vec());
    let refused = store
        .erasure_kernel()
        .accept_with_keys(&req, &scope, &[target])
        .await;
    assert!(
        matches!(refused, Err(ErasureError::InvalidTransition)),
        "{refused:?}"
    );
    release(&store, "az-1").await.expect("release");
    store
        .erasure_kernel()
        .accept_with_keys(&req, &scope, &[target])
        .await
        .expect("Positivkontrolle ohne Hold");
    store.close().await.expect("close");
}

#[tokio::test]
async fn hold_lehnt_loeschauftrag_und_manifestschreiber_ab() {
    hold_blocks(false).await;
    hold_blocks(true).await;
}

/// Ablauf mit Quittungen: welche Schritte vor dem Abbruch gelungen sind.
async fn script(store: &LsmStorage) -> [bool; 4] {
    let mut done = [false; 4];
    if hold(store, "az-1").await.is_err() {
        return done;
    }
    done[0] = true;
    if restrict(store).await.is_err() {
        return done;
    }
    done[1] = true;
    if release(store, "az-1").await.is_err() {
        return done;
    }
    done[2] = true;
    if store.end_restriction(T32, C32, DOC).await.is_err() {
        return done;
    }
    done[3] = true;
    done
}

/// Nach jedem Abbruch gilt der quittierte Stand; der nicht quittierte Schritt gilt ganz oder
/// gar nicht, und gehaltene Daten sind nie regulär gesperrt und ungehalten zugleich verloren.
async fn assert_state(store: &LsmStorage, done: [bool; 4], case: &str) {
    let state = store
        .hold_state(T32, C32, DOC)
        .await
        .unwrap_or_else(|e| panic!("{case}: Hold-Stand: {e}"));
    let held = !state.holds.is_empty();
    if done[0] && !done[1] {
        assert!(held, "{case}: quittierter Hold fehlt");
    }
    if done[1] && !done[2] {
        assert!(state.restricted, "{case}: quittierte Sperre fehlt");
    }
    if done[1] && !done[3] && held {
        assert!(state.restricted, "{case}: {state:?}");
    }
    if done[2] {
        assert!(!held, "{case}: aufgehobener Hold ist zurück");
    }
    if done[2] && !done[3] {
        // Ob die Sperre schon entfernt ist, hängt am nicht quittierten letzten Schritt.
    } else if done[3] {
        assert!(!state.restricted, "{case}: beendete Sperre ist zurück");
    }
    assert_eq!(
        visible(store).await,
        !state.restricted,
        "{case}: Lesesperre"
    );
}

async fn sweep(encrypted: bool) {
    let disk = Disk::new();
    let store = filled(&disk, encrypted).await;
    let start = disk.vfs.inner.op_count();
    assert_eq!(script(&store).await, [true; 4]);
    let ops = disk.vfs.inner.op_count() - start;
    store.close().await.expect("close");
    assert!(ops >= 4, "Vorbedingung: {ops} Operationen");

    let mut interrupted = 0u64;
    for at in 0..=ops {
        for policy in [
            CrashPolicy::DropUnsynced,
            CrashPolicy::PartialNamespace,
            CrashPolicy::KeepAll,
        ] {
            let case = format!("verschlüsselt {encrypted}, Op {at}/{ops}, {policy:?}");
            let mut disk = Disk::seeded(at);
            let store = filled(&disk, encrypted).await;
            disk.vfs.inner.crash_after(disk.vfs.inner.op_count() + at);
            let done = script(&store).await;
            interrupted += u64::from(!done[3]);
            let after = disk.vfs.inner.restart(policy);
            disk.vfs.inner.crash_after(0);
            drop(store);
            disk.vfs.inner = after;
            let store = open(&disk, encrypted).await;
            assert_state(&store, done, &case).await;
            store.close().await.expect("close");
        }
    }
    assert!(interrupted > ops, "Absturz traf zu selten: {interrupted}");
}

#[tokio::test]
async fn absturz_an_jeder_stelle_haelt_den_quittierten_hold() {
    sweep(false).await;
}

#[tokio::test]
async fn absturz_an_jeder_stelle_haelt_den_quittierten_hold_verschluesselt() {
    sweep(true).await;
}

#[tokio::test]
async fn aufgehobener_hold_hinterlaesst_keinen_dokumentschluessel_im_loeschkern() {
    let disk = Disk::new();
    let store = filled(&disk, false).await;
    hold(&store, "az-1").await.expect("hold");
    restrict(&store).await.expect("restrict");
    assert!(!journal_names_doc(&disk), "holds.bin ist PII-frei");
    release(&store, "az-1").await.expect("release");
    store.lift_restriction(T32, C32, DOC).await.expect("lift");
    assert!(visible(&store).await, "vorläufig offen zum Nachholen");
    store.end_restriction(T32, C32, DOC).await.expect("end");
    assert!(visible(&store).await);
    assert_eq!(
        store.hold_state(T32, C32, DOC).await.expect("state"),
        Default::default()
    );
    store.close().await.expect("close");
}

/// Die Lesesperre der Datensätze übersteht den Neustart.
#[tokio::test]
async fn lesesperre_der_datensaetze_uebersteht_neustart() {
    for encrypted in [false, true] {
        let disk = Disk::new();
        let store = filled(&disk, encrypted).await;
        hold(&store, "az-1").await.expect("hold");
        restrict(&store).await.expect("restrict");
        assert!(!visible(&store).await);
        assert!(store.lift_restriction(T32, C32, DOC).await.is_err());
        store.close().await.expect("close");
        drop(store);
        let store = open(&disk, encrypted).await;
        assert!(!visible(&store).await, "nach Neustart gesperrt");
        let manifest = manifest_key(T, C, &doc()).to_vec();
        let write = store.submit_commit(put(&manifest)).await;
        assert!(matches!(write, CommitOutcome::Rejected(_)), "{write:?}");
        assert!(store.has_restricted_documents(T32, C32).await.expect("has"));
        store.close().await.expect("close");
    }
}

#[tokio::test]
async fn unlesbares_register_gibt_keinen_hold_stand() {
    let disk = Disk::new();
    let store = filled(&disk, false).await;
    hold(&store, "az-1").await.expect("hold");
    store.close().await.expect("close");
    drop(store);
    corrupt_holds(&disk);
    let store = open(&disk, false).await;
    assert!(store.hold_state(T32, C32, DOC).await.is_err());
    assert!(hold(&store, "az-3").await.is_err());
    let manifest = manifest_key(T, C, &doc()).to_vec();
    let write = store.submit_commit(put(&manifest)).await;
    assert!(matches!(write, CommitOutcome::Rejected(_)), "{write:?}");
    let (req, scope) = plan(manifest);
    assert!(store.erasure_kernel().accept(&req, &scope).await.is_err());
}

/// Kippt ein Byte der Nutzlast in `holds.bin`.
fn corrupt_holds(disk: &Disk) {
    let path = disk.dir().join("erasure/holds.bin");
    let opts = contextra_ports::vfs::VfsOpenOptions {
        read: true,
        write: true,
        ..Default::default()
    };
    let file = contextra_ports::Vfs::open(&disk.vfs.inner, &path, &opts).expect("holds.bin");
    let mut byte = [0u8; 1];
    file.read_at(&mut byte, 20).expect("read");
    byte[0] ^= 0xFF;
    file.write_at(&byte, 20).expect("write");
    file.sync_all().expect("sync");
}
