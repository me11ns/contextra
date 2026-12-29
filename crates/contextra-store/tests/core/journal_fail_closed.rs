//! Fail-closed darf nicht wie leer aussehen (`SPEC §9.2`, `L-5`): Ist das Löschjournal
//! unlesbar, meldet jeder Lesezugriff einen Fehler statt „nicht vorhanden“.

use contextra_ports::StorageEngine;
use contextra_store::{LsmConfig, LsmStorage};
use contextra_types::TxId;
use std::ops::Bound;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn beschaedigtes_journal_macht_jeden_lesezugriff_zum_fehler() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = || LsmConfig {
        path: dir.path().to_path_buf(),
        ..Default::default()
    };
    let store = LsmStorage::open(config()).await.expect("open");
    store
        .put(TxId(1), b"schluessel", b"wert")
        .await
        .expect("put");
    store.commit(TxId(1)).await.expect("commit");
    store.close().await.expect("close");
    drop(store);
    std::fs::create_dir_all(dir.path().join("erasure")).expect("erasure/");
    std::fs::write(dir.path().join("erasure/journal.log"), [0xA5_u8; 4096]).expect("journal");

    let store = LsmStorage::open(config()).await.expect("open");
    assert!(store.erasure_boot_report().fail_closed, "Vorbedingung");

    let all = (Bound::Unbounded, Bound::Unbounded);
    assert!(store.get(b"schluessel").await.is_err(), "get");
    assert!(store.get_at_seq(b"schluessel", u64::MAX).await.is_err());
    assert!(store.scan_prefix(b"s").await.is_err(), "scan_prefix");
    assert!(store.scan_bytes(all.0, all.1, None).await.is_err(), "scan");
    assert!(store.open_prefix_cursor(b"s", u64::MAX).await.is_err());
    assert!(store
        .open_batch_reader_sync(u64::MAX)
        .get_many(&[b"schluessel"])
        .is_err());
    drop(store);
}
