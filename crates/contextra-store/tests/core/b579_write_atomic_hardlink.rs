//! `B-579` Teil 1: Atomares Ersetzen (`write_atomic`) meldet externe Hardlinks (`nlink > 1`).

#![cfg(unix)]

use contextra_store::io_seam::StoreIo;
use contextra_store::RealFs;
use std::sync::Arc;
use tempfile::TempDir;

#[tokio::test]
async fn write_atomic_detects_external_hardlink_without_aborting_replace() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("manifest.bin");
    let extra = dir.path().join("manifest-hardlink.bin");
    let io = StoreIo::new(Arc::new(RealFs));

    // Erstes Schreiben und normales Überschreiben (`nlink <= 1`): Zähler bleibt 0.
    io.write_atomic(&target, b"erststand".to_vec())
        .await
        .unwrap();
    assert_eq!(io.external_hardlinks_on_replace(), 0);

    io.write_atomic(&target, b"zweitstand".to_vec())
        .await
        .unwrap();
    assert_eq!(io.external_hardlinks_on_replace(), 0);

    // Externen Hardlink anlegen und Ziel atomar ersetzen: Zähler muss >= 1 melden.
    std::fs::hard_link(&target, &extra).unwrap();
    io.write_atomic(&target, b"drittstand".to_vec())
        .await
        .unwrap();
    assert!(
        io.external_hardlinks_on_replace() >= 1,
        "Ersetzen eines Ziels mit externem Hardlink muss gezählt werden"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"drittstand");
    assert_eq!(std::fs::read(&extra).unwrap(), b"zweitstand");
}
