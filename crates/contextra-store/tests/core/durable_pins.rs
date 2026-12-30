//! Checkpoint-Pins überleben Neustarts (`PINS`), damit der Start-Flush keine gepinnte
//! Historie verwirft.

use contextra_ports::StorageEngine;
use contextra_store::io_seam::StoreEnv;
use contextra_store::lsm::{LsmConfig, LsmStorage};
use contextra_testkit::ManualClock;
use contextra_types::TxId;
use std::sync::Arc;
use std::time::Duration;
use tempfile::{tempdir, TempDir};

async fn open(dir: &TempDir) -> LsmStorage {
    LsmStorage::new(LsmConfig {
        path: dir.path().to_path_buf(),
        ..Default::default()
    })
    .await
    .expect("open")
}

async fn put(storage: &LsmStorage, tx: u64, value: &[u8]) {
    storage.put(TxId::new(tx), b"k", value).await.expect("put");
    storage.commit(TxId::new(tx)).await.expect("commit");
}

/// Schreibt `old`, pinnt dessen Stand `pins`-mal und liefert die gepinnte Sequenz.
async fn write_and_pin(storage: &LsmStorage, pins: usize) -> u64 {
    put(storage, 1, b"old").await;
    let seq = storage.last_seq_no().await.expect("seq");
    for _ in 0..pins {
        storage.pin_checkpoint(seq).await.expect("pin");
    }
    seq
}

async fn value_at(storage: &LsmStorage, seq: u64) -> Option<Vec<u8>> {
    storage
        .get_at_seq(b"k", seq)
        .await
        .expect("get_at_seq")
        .map(|v| v.to_vec())
}

#[tokio::test]
async fn pinned_history_survives_restart_and_startup_flush() {
    let dir = tempdir().unwrap();
    let storage = open(&dir).await;
    let seq = write_and_pin(&storage, 1).await;
    put(&storage, 2, b"new").await;
    // Ohne `close`: Das WAL bleibt liegen, der Start-Flush verarbeitet beide Versionen.
    drop(storage);

    for _ in 0..2 {
        let storage = open(&dir).await;
        storage.flush().await.expect("flush");
        assert_eq!(value_at(&storage, seq).await.as_deref(), Some(&b"old"[..]));
        storage.close().await.expect("close");
    }
}

#[tokio::test]
async fn pin_count_and_unpin_are_durable() {
    let dir = tempdir().unwrap();
    let storage = open(&dir).await;
    let seq = write_and_pin(&storage, 2).await;
    storage.unpin_checkpoint(seq).await.expect("unpin");
    put(&storage, 2, b"new").await;
    drop(storage);

    let storage = open(&dir).await;
    assert_eq!(value_at(&storage, seq).await.as_deref(), Some(&b"old"[..]));
    storage.unpin_checkpoint(seq).await.expect("unpin");
    storage.close().await.expect("close");
    drop(storage);

    // Ohne Pin darf ein weiterer Flush die alte Version verwerfen.
    let storage = open(&dir).await;
    put(&storage, 3, b"newest").await;
    storage.flush().await.expect("flush");
    storage.maybe_compact().await.expect("compact");
    let pins = std::fs::read(dir.path().join("PINS")).expect("PINS");
    assert_eq!(
        pins.get(5..9),
        Some(&0u32.to_le_bytes()[..]),
        "Pin-Anzahl 0"
    );
}

#[tokio::test]
async fn corrupt_pin_file_fails_open() {
    let dir = tempdir().unwrap();
    let storage = open(&dir).await;
    write_and_pin(&storage, 1).await;
    storage.close().await.expect("close");
    drop(storage);

    let path = dir.path().join("PINS");
    let mut bytes = std::fs::read(&path).expect("PINS");
    *bytes.get_mut(9).expect("Eintrag") ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
    let result = LsmStorage::new(LsmConfig {
        path: dir.path().to_path_buf(),
        ..Default::default()
    })
    .await;
    let error = result.err().expect("Open trotz beschädigter PINS");
    assert!(error.to_string().contains("PINS"), "{error}");
}

#[tokio::test]
async fn pin_after_close_is_rejected() {
    let dir = tempdir().unwrap();
    let storage = open(&dir).await;
    storage.close().await.expect("close");
    assert!(storage.pin_checkpoint(1).await.is_err());
}

/// Öffnet mit simulierter Uhr; der Fristtakt ist für die Testdauer abgeschaltet.
async fn open_with_clock(dir: &TempDir, clock: &Arc<ManualClock>) -> LsmStorage {
    let mut config = LsmConfig {
        path: dir.path().to_path_buf(),
        env: StoreEnv {
            clock: Arc::clone(clock) as _,
            ..StoreEnv::system()
        },
        ..Default::default()
    };
    config.compaction.check_interval = Duration::from_secs(3_600);
    config.compaction.min_sstables_per_tier = 2;
    config.compaction.tombstone_deadline = Duration::from_secs(24 * 3_600);
    LsmStorage::open(config).await.expect("open")
}

/// Ein Checkpoint-Pin ist kein Lese-Snapshot: Das Höchstalter aus `D-103` gilt für ihn nicht,
/// auch nicht nach einem Neustart.
#[tokio::test]
async fn checkpoint_pin_outlives_snapshot_age() {
    let dir = tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let mut storage = open_with_clock(&dir, &clock).await;
    let seq = write_and_pin(&storage, 1).await;
    storage.flush().await.expect("flush");

    for tx in [2u64, 3] {
        clock.advance(Duration::from_secs(61));
        storage.snapshot_registry.reap_expired_now();
        put(&storage, tx, b"new").await;
        storage.flush().await.expect("flush");
        storage.maybe_compact().await.expect("compact");
        assert_eq!(value_at(&storage, seq).await.as_deref(), Some(&b"old"[..]));

        storage.close().await.expect("close");
        drop(storage);
        storage = open_with_clock(&dir, &clock).await;
    }
    storage.close().await.expect("close");
}

/// Die Löschfrist (`L-4`) geht vor: Ein dauerhafter Pin hält überschriebene Fassungen nicht über
/// sie hinaus fest, und die Wartung meldet keinen Aufschub.
#[tokio::test]
async fn checkpoint_pin_does_not_block_deletion_deadline() {
    let dir = tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let storage = open_with_clock(&dir, &clock).await;
    put(&storage, 1, b"kanarie-pin-frist").await;
    let seq = storage.last_seq_no().await.expect("seq");
    storage.pin_checkpoint(seq).await.expect("pin");
    storage.flush().await.expect("flush");
    put(&storage, 2, b"new").await;
    storage.flush().await.expect("flush");

    clock.advance(Duration::from_secs(25 * 3_600));
    storage.snapshot_registry.reap_expired_now();
    storage
        .run_deadline_maintenance()
        .await
        .expect("maintenance");

    for entry in std::fs::read_dir(dir.path()).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_file() {
            let bytes = contextra_testkit::canary::read_file(&path).expect("read");
            assert!(
                !bytes.windows(17).any(|w| w == b"kanarie-pin-frist"),
                "{}",
                path.display()
            );
        }
    }
    // Die Historie ist fort: Das wird gemeldet, nicht als „nie da gewesen“ ausgegeben.
    assert!(storage.get_at_seq(b"k", seq).await.is_err());
    storage.close().await.expect("close");
}

/// Wie oben, aber beide Fassungen liegen in derselben Tabelle: Nur ihre Neufassung entfernt die
/// alte, es gibt keine zweite Tabelle zum Verdichten.
#[tokio::test]
async fn deletion_deadline_rewrites_single_pinned_table() {
    let dir = tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let storage = open_with_clock(&dir, &clock).await;
    put(&storage, 1, b"kanarie-pin-frist").await;
    let seq = storage.last_seq_no().await.expect("seq");
    storage.pin_checkpoint(seq).await.expect("pin");
    put(&storage, 2, b"new").await;
    storage.flush().await.expect("flush");

    clock.advance(Duration::from_secs(25 * 3_600));
    storage
        .run_deadline_maintenance()
        .await
        .expect("maintenance");

    for entry in std::fs::read_dir(dir.path()).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_file() {
            let bytes = contextra_testkit::canary::read_file(&path).expect("read");
            assert!(
                !bytes.windows(17).any(|w| w == b"kanarie-pin-frist"),
                "{}",
                path.display()
            );
        }
    }
    storage.close().await.expect("close");
}
