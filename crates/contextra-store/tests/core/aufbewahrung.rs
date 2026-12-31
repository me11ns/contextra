//! `B-599c` (`D-249`): Historie je Sammlung. Versuch Fall B und D
//! (`evidence/2026-12-30-zeitreise-31-10/`) als prüfende Tests.

use contextra_ports::StorageEngine;
use contextra_store::lsm::{LsmConfig, LsmStorage};
use contextra_store::{HistoryPolicy, StoreEnv};
use contextra_testkit::ManualClock;
use contextra_types::{CatalogColId, ContextraError, TenantId, TxId};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const HOUR: Duration = Duration::from_secs(3_600);
const TENANT: TenantId = TenantId(1);
const MIT: CatalogColId = CatalogColId(1);
/// Schlüssel der Sammlung mit Historie und einer ohne.
const K: &[u8] = b"t:1:c:1:x:a";
const FREMD: &[u8] = b"t:1:c:2:x:a";

struct Fixture {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    tx: u64,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            clock: Arc::new(ManualClock::new(1_000_000_000)),
            tx: 0,
        }
    }

    async fn open(&self) -> LsmStorage {
        let mut config = LsmConfig {
            path: self.dir.path().to_path_buf(),
            env: StoreEnv {
                clock: Arc::clone(&self.clock) as _,
                ..StoreEnv::system()
            },
            ..Default::default()
        };
        config.compaction.min_sstables_per_tier = 2;
        config.compaction.check_interval = HOUR * 10_000;
        LsmStorage::open(config).await.unwrap()
    }

    async fn write(&mut self, s: &LsmStorage, key: &[u8], value: &[u8]) -> u64 {
        self.tx += 1;
        s.put(TxId::new(self.tx), key, value).await.unwrap();
        s.commit(TxId::new(self.tx)).await.unwrap();
        s.last_seq_no().await.unwrap()
    }

    async fn delete(&mut self, s: &LsmStorage, key: &[u8]) {
        self.tx += 1;
        s.delete(TxId::new(self.tx), key).await.unwrap();
        s.commit(TxId::new(self.tx)).await.unwrap();
    }

    fn contains(&self, needle: &str) -> bool {
        let mut pending = vec![self.dir.path().to_path_buf()];
        while let Some(next) = pending.pop() {
            for entry in std::fs::read_dir(next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if contextra_testkit::canary::read_file(&path)
                    .unwrap()
                    .windows(needle.len())
                    .any(|w| w == needle.as_bytes())
                {
                    return true;
                }
            }
        }
        false
    }
}

fn policy(window: Duration, max_versions: u32) -> HistoryPolicy {
    HistoryPolicy {
        window,
        max_versions,
    }
}

async fn enable(s: &LsmStorage, window: Duration, max_versions: u32) {
    s.set_history(TENANT, MIT, Some(policy(window, max_versions)))
        .await
        .unwrap();
}

async fn compact(s: &LsmStorage) {
    s.flush().await.unwrap();
    while s.maybe_compact().await.unwrap() {}
}

fn expired<T>(result: &contextra_types::Result<T>) -> bool {
    matches!(result, Err(ContextraError::SnapshotExpired { .. }))
}

async fn assert_reads(s: &LsmStorage, seq: u64, value: &[u8]) {
    assert_eq!(s.get_at_seq(K, seq).await.unwrap().as_deref(), Some(value));
    let many = s.multi_get_at(&[K], seq).await.unwrap();
    assert_eq!(many[0].as_deref(), Some(value));
    let scan = s.scan_prefix_at(b"t:1:c:1:", seq).await.unwrap();
    assert_eq!(scan.len(), 1);
    assert_eq!(&scan[0].1[..], value);
    let mut cursor = s.open_prefix_cursor(b"t:1:c:1:", seq).await.unwrap();
    assert_eq!(cursor.advance().unwrap().map(|(_, v)| v), Some(value));
}

/// Fall B: Im Fenster übersteht die alte Fassung Flush, Verdichtung und Neustart. Eine
/// Überschreibung in einer Sammlung ohne Historie lässt sie nicht ablaufen.
#[tokio::test]
async fn aufbewahrung_fenster_uebersteht_verdichtung_und_neustart() {
    let mut f = Fixture::new();
    let s = f.open().await;
    enable(&s, HOUR, 16).await;
    let old = f.write(&s, K, b"erste").await;
    f.write(&s, FREMD, b"fremd-alt").await;
    s.flush().await.unwrap();
    for i in 0..6 {
        f.write(&s, K, format!("fassung-{i}").as_bytes()).await;
        f.write(&s, FREMD, b"fremd-neu").await;
        s.flush().await.unwrap();
    }
    compact(&s).await;
    assert_reads(&s, old, b"erste").await;
    assert!(expired(&s.get_at_seq(FREMD, old).await), "ohne Historie");
    s.close().await.unwrap();
    drop(s);

    let s = f.open().await;
    assert_eq!(s.history_policy(TENANT, MIT), Some(policy(HOUR, 16)));
    assert_reads(&s, old, b"erste").await;
    f.write(&s, K, b"nach-neustart").await;
    compact(&s).await;
    assert_reads(&s, old, b"erste").await;
    let usage = s.history_usage(TENANT, MIT).await.unwrap();
    assert_eq!(usage.superseded_versions, 7);
    assert!(usage.superseded_bytes > 7 * K.len() as u64);
    s.close().await.unwrap();
}

/// Fall D: Ein Checkpoint-Pin hält die Fassung in der Sammlung mit Historie über Fenster,
/// Löschfrist, Neustart und Verdichtung.
#[tokio::test]
async fn aufbewahrung_pin_uebersteht_frist_neustart_und_verdichtung() {
    let mut f = Fixture::new();
    let s = f.open().await;
    enable(&s, HOUR, 1).await;
    let old = f.write(&s, K, b"gepinnt").await;
    s.pin_checkpoint(old).await.unwrap();
    for i in 0..4 {
        f.write(&s, K, format!("fassung-{i}").as_bytes()).await;
    }
    s.flush().await.unwrap();
    s.close().await.unwrap();
    drop(s);

    let s = f.open().await;
    f.write(&s, K, b"juengste").await;
    compact(&s).await;
    f.clock.advance(HOUR * 24 * 30);
    s.run_deadline_maintenance().await.unwrap();
    compact(&s).await;
    assert_reads(&s, old, b"gepinnt").await;
    s.close().await.unwrap();
}

/// Außerhalb von Fenster und Pin gilt die Löschfrist wieder (`L-4`); vorher schreibt sie die
/// Tabelle nicht in jedem Lauf neu.
#[tokio::test]
async fn aufbewahrung_ausserhalb_des_fensters_gilt_die_frist() {
    let mut f = Fixture::new();
    let s = f.open().await;
    enable(&s, HOUR, 16).await;
    let old = f.write(&s, K, b"kanarie-fenster").await;
    s.flush().await.unwrap();
    f.write(&s, K, b"neu").await;
    compact(&s).await;
    assert_reads(&s, old, b"kanarie-fenster").await;

    // Im Fenster: Die Frist läuft ab, die Tabelle wird einmal neu gestempelt, dann ist Ruhe.
    f.clock.advance(Duration::from_secs(60));
    let written = s.io_write_stats();
    s.run_deadline_maintenance().await.unwrap();
    s.run_deadline_maintenance().await.unwrap();
    assert_eq!(s.io_write_stats(), written, "ohne Ablauf kein Neuschreiben");

    for _ in 0..2 {
        f.clock.advance(HOUR * 24 * 8);
        s.run_deadline_maintenance().await.unwrap();
    }
    assert!(expired(&s.get_at_seq(K, old).await));
    assert!(!f.contains("kanarie-fenster"), "Altfassung nach der Frist");
    s.close().await.unwrap();
    drop(s);
    assert!(expired(&f.open().await.get_at_seq(K, old).await));
}

/// Zurückgezogenes behält seine Löschfrist auch mit Fenster und Pin.
#[tokio::test]
async fn aufbewahrung_zurueckgezogenes_verfaellt_trotz_fenster_und_pin() {
    let mut f = Fixture::new();
    let s = f.open().await;
    enable(&s, HOUR * 24 * 365, 16).await;
    let old = f.write(&s, K, b"kanarie-zurueck").await;
    s.pin_checkpoint(old).await.unwrap();
    s.flush().await.unwrap();
    f.delete(&s, K).await;
    s.flush().await.unwrap();

    f.clock.advance(HOUR * 24 * 8);
    s.run_deadline_maintenance().await.unwrap();
    assert!(!f.contains("kanarie-zurueck"));
    let got = s.get_at_seq(K, old).await;
    assert!(!matches!(got, Ok(Some(_))), "{got:?}");
    s.close().await.unwrap();
}

/// Die Obergrenze begrenzt das Wachstum je Schlüssel.
#[tokio::test]
async fn aufbewahrung_obergrenze_begrenzt_die_fassungen() {
    let mut f = Fixture::new();
    let s = f.open().await;
    enable(&s, HOUR, 2).await;
    let mut seqs = Vec::new();
    for i in 0..6 {
        seqs.push(f.write(&s, K, format!("fassung-{i}").as_bytes()).await);
    }
    compact(&s).await;
    let usage = s.history_usage(TENANT, MIT).await.unwrap();
    assert_eq!(usage.superseded_versions, 2);
    assert_reads(&s, seqs[3], b"fassung-3").await;
    assert!(expired(&s.get_at_seq(K, seqs[2]).await));
    s.close().await.unwrap();
}

/// Viele Fassungen eines Schlüssels über mehrere Blöcke und Tabellen bleiben einzeln lesbar.
#[tokio::test]
async fn aufbewahrung_viele_fassungen_ueber_blockgrenzen() {
    let mut f = Fixture::new();
    let s = f.open().await;
    enable(&s, HOUR, 1_024).await;
    let mut seqs = Vec::new();
    for i in 0..60u8 {
        seqs.push(f.write(&s, K, &[i; 1_500]).await);
        if i % 20 == 19 {
            s.flush().await.unwrap();
        }
    }
    for round in 0..2 {
        for (i, &seq) in seqs.iter().enumerate() {
            let got = s.get_at_seq(K, seq).await.unwrap();
            assert_eq!(got.as_deref(), Some(&[i as u8; 1_500][..]), "{round}: {i}");
        }
        compact(&s).await;
    }
    s.close().await.unwrap();
}

/// Ausschalten stellt die Löschfrist wieder her; unzulässige Werte werden abgelehnt.
#[tokio::test]
async fn aufbewahrung_ausschalten_und_grenzen() {
    let mut f = Fixture::new();
    let s = f.open().await;
    for bad in [
        policy(Duration::ZERO, 1),
        policy(HOUR, 0),
        policy(HOUR, 1_025),
        policy(HOUR * 24 * 4_000, 1),
    ] {
        let got = s.set_history(TENANT, MIT, Some(bad)).await;
        assert!(
            matches!(got, Err(ContextraError::InvalidInput(_))),
            "{got:?}"
        );
    }
    assert_eq!(s.history_policy(TENANT, MIT), None);

    enable(&s, HOUR * 24 * 365, 16).await;
    let old = f.write(&s, K, b"kanarie-aus").await;
    f.write(&s, K, b"neu").await;
    compact(&s).await;
    assert!(f.contains("kanarie-aus"));
    s.set_history(TENANT, MIT, None).await.unwrap();
    f.clock.advance(HOUR * 24 * 8);
    s.run_deadline_maintenance().await.unwrap();
    assert!(!f.contains("kanarie-aus"));
    assert!(expired(&s.get_at_seq(K, old).await));
    s.close().await.unwrap();
    drop(s);
    assert_eq!(f.open().await.history_policy(TENANT, MIT), None);
}

/// Einschalten schützt nicht rückwirkend, was schon überschrieben war.
#[tokio::test]
async fn aufbewahrung_einschalten_wirkt_nicht_rueckwirkend() {
    let mut f = Fixture::new();
    let s = f.open().await;
    let old = f.write(&s, K, b"kanarie-vorher").await;
    f.write(&s, K, b"neu").await;
    enable(&s, HOUR, 16).await;
    compact(&s).await;
    assert!(!f.contains("kanarie-vorher"));
    assert!(expired(&s.get_at_seq(K, old).await));
    s.close().await.unwrap();
}
