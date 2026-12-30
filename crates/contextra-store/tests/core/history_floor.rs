//! `B-599b` (`D-246`): Der Historien-Horizont übersteht den Neustart.
//!
//! Eine verworfene Fassung darf nach dem Öffnen nie als „nicht vorhanden“ erscheinen.

use contextra_ports::StorageEngine;
use contextra_store::lsm::{LsmConfig, LsmStorage};
use contextra_types::{ContextraError, TxId};
use std::path::Path;

fn cfg(path: &Path) -> LsmConfig {
    let mut config = LsmConfig {
        path: path.to_path_buf(),
        ..Default::default()
    };
    config.compaction.min_sstables_per_tier = 2;
    config
}

async fn open(path: &Path) -> LsmStorage {
    LsmStorage::open(cfg(path)).await.unwrap()
}

async fn write(s: &LsmStorage, tx: u64, key: &[u8], value: &[u8]) -> u64 {
    s.put(TxId::new(tx), key, value).await.unwrap();
    s.commit(TxId::new(tx)).await.unwrap();
    s.last_seq_no().await.unwrap()
}

fn expired<T>(r: &contextra_types::Result<T>) -> bool {
    matches!(r, Err(ContextraError::SnapshotExpired { .. }))
}

/// Jeder historische Leseweg muss den Verlust melden, der aktuelle Stand bleibt lesbar.
async fn assert_expired(s: &LsmStorage, old: u64) {
    let got = s.get_at_seq(b"p:k", old).await;
    assert!(expired(&got), "get_at_seq: {got:?}");
    let many = s.multi_get_at(&[&b"p:k"[..]], old).await;
    assert!(expired(&many), "multi_get_at: {many:?}");
    let scan = s.scan_prefix_at(b"p:", old).await;
    assert!(expired(&scan), "scan_prefix_at: {scan:?}");
    let cursor = s.open_prefix_cursor(b"p:", old).await.map(|_| ());
    assert!(expired(&cursor), "open_prefix_cursor: {cursor:?}");
    assert_eq!(
        s.get(b"p:k").await.unwrap().as_deref(),
        Some(&b"neu"[..]),
        "aktueller Stand"
    );
}

#[tokio::test]
async fn history_floor_ueberlebt_neustart_nach_verdichtung() {
    let dir = tempfile::tempdir().unwrap();
    let old = {
        let s = open(dir.path()).await;
        let old = write(&s, 1, b"p:k", b"alt").await;
        s.flush().await.unwrap();
        write(&s, 2, b"p:k", b"neu").await;
        s.flush().await.unwrap();
        // Zwei Tabellen ohne Verlust: Erst die Verdichtung verwirft „alt“.
        assert_eq!(
            s.get_at_seq(b"p:k", old).await.unwrap().as_deref(),
            Some(&b"alt"[..])
        );
        while s.maybe_compact().await.unwrap() {}
        assert_expired(&s, old).await;
        old
    };
    assert_expired(&open(dir.path()).await, old).await;
}

#[tokio::test]
async fn history_floor_ueberlebt_neustart_nach_flush() {
    let dir = tempfile::tempdir().unwrap();
    let old = {
        let s = open(dir.path()).await;
        let old = write(&s, 1, b"p:k", b"alt").await;
        write(&s, 2, b"p:k", b"neu").await;
        s.flush().await.unwrap();
        old
    };
    assert_expired(&open(dir.path()).await, old).await;
    // Ein zweites Öffnen liest denselben Stand.
    assert_expired(&open(dir.path()).await, old).await;
}

#[tokio::test]
async fn history_floor_ohne_verwurf_bleibt_historie_lesbar() {
    let dir = tempfile::tempdir().unwrap();
    let old = {
        let s = open(dir.path()).await;
        let old = write(&s, 1, b"p:k", b"alt").await;
        s.flush().await.unwrap();
        write(&s, 2, b"p:andere", b"x").await;
        s.flush().await.unwrap();
        old
    };
    let s = open(dir.path()).await;
    assert_eq!(
        s.get_at_seq(b"p:k", old).await.unwrap().as_deref(),
        Some(&b"alt"[..])
    );
}

/// Schreibt das unverschlüsselte `MANIFEST` wie vor `D-246`: ohne die Erweiterung `0x0002`.
fn strip_history_floor(dir: &Path) {
    let path = dir.join("MANIFEST");
    let bytes = std::fs::read(&path).unwrap();
    let body = &bytes[..bytes.len() - 64];
    let u32_at = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().unwrap()) as usize;
    let mut at = 136 + 56 * u32_at(128);
    let mut out = body[..at].to_vec();
    let mut kept = 0u32;
    for _ in 0..u32_at(132) {
        let tag = u16::from_le_bytes(body[at..at + 2].try_into().unwrap());
        let end = at + 8 + u32_at(at + 4);
        if tag != 0x0002 {
            out.extend_from_slice(&body[at..end]);
            kept += 1;
        }
        at = end;
    }
    out[132..136].copy_from_slice(&kept.to_le_bytes());
    let total = (out.len() + 64) as u64;
    out[16..24].copy_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&[0; 32]);
    let hash = blake3::hash(&out);
    out.extend_from_slice(hash.as_bytes());
    std::fs::write(&path, out).unwrap();
}

/// Ein Altbestand sagt nicht, was er verworfen hat: Er öffnet, und alles vor dem Stand beim
/// ersten Öffnen gilt dauerhaft als abgelaufen.
#[tokio::test]
async fn history_floor_altbestand_oeffnet_und_meldet_abgelaufen() {
    let dir = tempfile::tempdir().unwrap();
    let old = {
        let s = open(dir.path()).await;
        let old = write(&s, 1, b"p:k", b"alt").await;
        write(&s, 2, b"p:k", b"neu").await;
        s.flush().await.unwrap();
        old
    };
    strip_history_floor(dir.path());
    let later = {
        let s = open(dir.path()).await;
        assert_expired(&s, old).await;
        write(&s, 3, b"p:andere", b"x").await
    };
    let s = open(dir.path()).await;
    assert_expired(&s, old).await;
    assert!(s.get_at_seq(b"p:andere", later).await.unwrap().is_some());
}
