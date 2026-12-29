use super::*;
use crate::io_seam::StoreIo;
use contextra_crypto::KeyManager;
use contextra_ports::erasure::{DocScope, KeyPattern, KeyScope, ResolvedScope, Verdict};
use contextra_types::{ErasureError, ReinsertPolicy, TargetKind, TenantId};
use std::sync::Arc;

fn sample_id(b: u8) -> ErasureId {
    ErasureId([b; 16])
}

fn all_sample_records() -> Vec<JournalRecord> {
    let id = sample_id(0x11);
    let scope = ResolvedScope {
        id,
        target_kind: TargetKind::Tenant,
        keys: KeyScope::new(vec![
            (KeyPattern::Prefix(b"t:7:".to_vec()), Verdict::In),
            (KeyPattern::Exact(b"t:7:keep".to_vec()), Verdict::Out),
        ])
        .unwrap(),
        docs: vec![DocScope::Tenant {
            tenant: TenantId::try_new(7).unwrap(),
        }],
        plan_hash: [0x22; 32],
        unprovenanced: 3,
        expected_layers: Vec::new(),
    };
    let plan_blob = encode_resolved_scope(&scope).unwrap();
    vec![
        JournalRecord::Requested {
            id,
            target_hash: [0x33; 32],
            reason: ErasureReason::UserRequest,
            policy: ErasurePolicy {
                reinsert: ReinsertPolicy::AllowAfterSealed,
                sla_secs: 3600,
                allow_g2_unavailable: true,
            },
            ts: 1_000_000,
        },
        JournalRecord::Planned {
            id,
            plan_hash: [0x22; 32],
            expected_layers: vec![
                WitnessLayer::LsmMemtable,
                WitnessLayer::SsTableAllLevels,
                WitnessLayer::WalAllSegments,
                WitnessLayer::Custom("test-layer".to_string()),
            ],
            plan_blob,
            unprovenanced: 3,
        },
        JournalRecord::GateIntent { id, ts: 1_000_001 },
        JournalRecord::Gated {
            id,
            gated_seq: 42,
            epoch: 7,
            ts: 1_000_002,
        },
        JournalRecord::KeysDestroying {
            id,
            vault_generation: 9,
        },
        JournalRecord::PurgeStart { id, ts: 1_000_003 },
        JournalRecord::LayerProgress {
            id,
            layer: WitnessLayer::HnswIndex,
            cursor: vec![1, 2, 3, 4],
            units_done: 100,
            bytes_freed: 4096,
            attempt: 1,
        },
        JournalRecord::StoreProgress {
            id,
            phase: 2,
            cursor: vec![5, 6],
            units_done: 12,
            bytes_freed: 8192,
            attempt: 1,
        },
        JournalRecord::CollapseKeys {
            id,
            entries: vec![(b"i:term1".to_vec(), 99)],
        },
        JournalRecord::TempFile {
            id,
            path: "sst-001.erase.tmp".to_string(),
        },
        JournalRecord::Verified {
            id,
            witness_root: [0x44; 32],
            attempt: 1,
        },
        JournalRecord::Sealed {
            id,
            guarantee: 0b0000_0111,
            exceptions: vec![
                ErasureException::OutOfScopeExternalCopies,
                ErasureException::LegalHold {
                    checkpoint: "cp-1".to_string(),
                },
                ErasureException::Unprovenanced { objects: 3 },
            ],
        },
        JournalRecord::Completed { id, ts: 1_000_010 },
        JournalRecord::Failed {
            id,
            layer: Some(WitnessLayer::WalAllSegments),
            kind: LayerErrorKind::Retryable,
            attempt: 2,
        },
        JournalRecord::Quarantined {
            id,
            layer: WitnessLayer::CsrGraph,
        },
        JournalRecord::Summary {
            id_hmac: [0x55; 32],
            plan_hmac: [0x66; 32],
            guarantee: 0b11,
            completed_at: 1_000_010,
        },
    ]
}

/// TST-STORE-JRN-1: Round-Trip aller 16 Frame-Typen.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_1_roundtrip_all_16_types() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let records = all_sample_records();

    {
        let opened = Journal::open(io.clone(), dir.path().to_path_buf(), 4096, 16 * 1024 * 1024)
            .await
            .unwrap();
        assert!(!opened.corrupt);
        let mut j = opened.journal;
        j.append_batch(&records).await.unwrap();
    }

    let reopened = Journal::open(io, dir.path().to_path_buf(), 4096, 16 * 1024 * 1024)
        .await
        .unwrap();
    assert!(!reopened.corrupt);
    assert!(!reopened.torn_tail_truncated);
    assert_eq!(reopened.records, records);

    if let JournalRecord::Planned { plan_blob, .. } = &reopened.records[1] {
        let decoded = decode_resolved_scope(plan_blob).unwrap();
        assert_eq!(decoded.plan_hash, [0x22; 32]);
        assert!(decoded.keys.contains(b"t:7:doc1"));
        assert!(!decoded.keys.contains(b"t:7:keep"));
    } else {
        panic!("expected Planned record");
    }
}

/// Ein Kurzschreiben an jeder Schreibstelle (Kopf, Anhang, Verdichtung): Entweder steht am
/// Ende alles in der Datei, oder das Journal meldet den Fehler und ist vergiftet.
#[tokio::test]
async fn kurzschreiben_ist_nie_ein_stiller_erfolg() {
    use contextra_ports::Vfs as _;
    use contextra_testkit::crash_vfs::{CrashPolicy, CrashSeed, CrashVfs};
    use std::path::Path;
    async fn write(io: StoreIo, dir: &Path, records: &[JournalRecord]) -> (Journal, bool) {
        let opened = Journal::open(io, dir.to_path_buf(), 4096, 16 * 1024 * 1024).await;
        let mut j = opened.unwrap().journal;
        let ok = j.append_batch(records).await.is_ok() && j.compact(records).await.is_ok();
        (j, ok)
    }
    let dir = Path::new("/journal");
    let records = all_sample_records();
    for site in 0..3 {
        for keep in [0, 5] {
            let vfs = CrashVfs::new(CrashSeed(1));
            let io = StoreIo::new(Arc::new(vfs.clone()));
            vfs.create_dir_all(dir).unwrap();
            vfs.sync_dir(Path::new("/")).unwrap();
            vfs.short_write(dir, site, keep);
            let (journal, ok) = write(io, dir, &records).await;
            assert_eq!(ok, keep > 0, "Stelle {site}, {keep} Byte");
            assert_eq!(journal.is_poisoned(), !ok, "Stelle {site}, {keep} Byte");
            if ok {
                let after = vfs.restart(CrashPolicy::DropUnsynced);
                let io = StoreIo::new(Arc::new(after));
                let opened = Journal::open(io, dir.to_path_buf(), 4096, 16 * 1024 * 1024);
                assert_eq!(opened.await.unwrap().records, records, "Stelle {site}");
            }
        }
    }
}

/// TST-STORE-JRN-2: Golden-Test für kanonische Frame-Bytes.
#[test]
fn test_jrn_2_golden_layout() {
    let rec = JournalRecord::GateIntent {
        id: ErasureId([0xAA; 16]),
        ts: 0x0102_0304_0506_0708,
    };
    let frame = rec.encode_frame(1024).unwrap();
    // body: [type=3] + [16 x 0xAA] + [ts LE] = 25 bytes
    let body_len = u32::from_le_bytes(frame[0..4].try_into().unwrap());
    assert_eq!(body_len, 25);
    assert_eq!(frame[8], 3);
    assert_eq!(&frame[9..25], &[0xAA; 16]);
    assert_eq!(&frame[25..33], &0x0102_0304_0506_0708u64.to_le_bytes());
    let expected_crc = crc32fast::hash(&frame[8..33]);
    assert_eq!(
        u32::from_le_bytes(frame[4..8].try_into().unwrap()),
        expected_crc
    );
}

/// TST-STORE-JRN-3: CP-13/CP-14 (Torn Tail vs. Korruption in der Mitte).
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_3_torn_tail_vs_mid_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let id = sample_id(0x01);
    let r1 = JournalRecord::GateIntent { id, ts: 10 };
    let r2 = JournalRecord::PurgeStart { id, ts: 20 };

    let end_after_r1;
    {
        let mut j = Journal::open(io.clone(), dir.path().to_path_buf(), 64, 1024 * 1024)
            .await
            .unwrap()
            .journal;
        j.append_batch(std::slice::from_ref(&r1)).await.unwrap();
        end_after_r1 = j.offset();
        j.append_batch(std::slice::from_ref(&r2)).await.unwrap();
    }

    // CP-13: Torn tail am Ende (CRC-Bitflip im letzten Frame) -> wird gekürzt, r1 bleibt erhalten.
    let log_path = dir.path().join(JOURNAL_FILE_NAME);
    let mut data = std::fs::read(&log_path).unwrap();
    let last_non_zero = data.iter().rposition(|b| *b != 0).unwrap();
    data[last_non_zero] ^= 0xFF;
    std::fs::write(&log_path, &data).unwrap();

    let res_torn = Journal::open(io.clone(), dir.path().to_path_buf(), 64, 1024 * 1024)
        .await
        .unwrap();
    assert!(!res_torn.corrupt);
    assert!(res_torn.torn_tail_truncated);
    assert_eq!(res_torn.records, vec![r1.clone()]);
    assert_eq!(res_torn.journal.offset(), end_after_r1);

    // CP-14: Zweites Frame anhängen und erstes Frame beschädigen -> JournalCorrupt!
    let mut j = res_torn.journal;
    j.append_batch(&[r2]).await.unwrap();
    drop(j);

    let mut data2 = std::fs::read(&log_path).unwrap();
    // Flip a byte inside the first frame body (offset 16 + 8 + 1 = 25)
    data2[25] ^= 0xFF;
    std::fs::write(&log_path, &data2).unwrap();

    let res_corrupt = Journal::open(io, dir.path().to_path_buf(), 64, 1024 * 1024)
        .await
        .unwrap();
    assert!(res_corrupt.corrupt);
    assert!(res_corrupt.journal.is_poisoned());
}

/// TST-STORE-JRN-4: Ein Einzelbitflip in einem Frame vor dem letzten darf bestätigte
/// Folgeframes weder still verwerfen noch ihre Bytes von der Platte kürzen.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_4_bitflip_vor_dem_letzten_frame_verwirft_nichts_still() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let id = sample_id(0x04);
    let soll = vec![
        JournalRecord::GateIntent { id, ts: 10 },
        JournalRecord::PurgeStart { id, ts: 20 },
        JournalRecord::PurgeStart { id, ts: 30 },
        JournalRecord::PurgeStart { id, ts: 40 },
    ];
    let mut enden = vec![JOURNAL_HEADER_LEN];
    {
        let mut j = Journal::open(io.clone(), dir.path().to_path_buf(), 4096, 1024 * 1024)
            .await
            .unwrap()
            .journal;
        for r in &soll {
            j.append_batch(std::slice::from_ref(r)).await.unwrap();
            enden.push(j.offset() as usize);
        }
    }
    let log_path = dir.path().join(JOURNAL_FILE_NAME);
    let original = std::fs::read(&log_path).unwrap();
    let letzter_start = enden[enden.len() - 2];

    let mut verstoesse = Vec::new();
    for offset in JOURNAL_HEADER_LEN..letzter_start {
        for bit in 0..8 {
            let mut data = original.clone();
            data[offset] ^= 1 << bit;
            std::fs::write(&log_path, &data).unwrap();
            let res = Journal::open(io.clone(), dir.path().to_path_buf(), 4096, 1024 * 1024)
                .await
                .unwrap();
            drop(res.journal);
            if !res.corrupt || std::fs::read(&log_path).unwrap() != data {
                verstoesse.push((offset, bit, res.corrupt, res.records.len()));
            }
        }
    }
    assert!(
        verstoesse.is_empty(),
        "{} Flips nicht als Korruption erkannt (offset, bit, corrupt, records): {:?}",
        verstoesse.len(),
        verstoesse.iter().take(8).collect::<Vec<_>>()
    );
}

/// TST-STORE-JRN-6: Schnitt an jedem Byte des letzten Frames heilt als Torn Tail,
/// mit und ohne vorallokierten Nullbereich dahinter.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_6_schnitt_an_jedem_byte_des_letzten_frames_heilt() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let id = sample_id(0x06);
    let soll = vec![
        JournalRecord::GateIntent { id, ts: 10 },
        JournalRecord::PurgeStart { id, ts: 20 },
        JournalRecord::PurgeStart { id, ts: 30 },
    ];
    let mut enden = Vec::new();
    {
        let mut j = Journal::open(io.clone(), dir.path().to_path_buf(), 512, 1024 * 1024)
            .await
            .unwrap()
            .journal;
        for r in &soll {
            j.append_batch(std::slice::from_ref(r)).await.unwrap();
            enden.push(j.offset() as usize);
        }
    }
    let log_path = dir.path().join(JOURNAL_FILE_NAME);
    let original = std::fs::read(&log_path).unwrap();
    let (start, ende) = (enden[1], enden[2]);

    for schnitt in start..ende {
        let mit_nullen = {
            let mut d = original.clone();
            d[schnitt..].fill(0);
            d
        };
        for data in [original[..schnitt].to_vec(), mit_nullen] {
            std::fs::write(&log_path, &data).unwrap();
            let res = Journal::open(io.clone(), dir.path().to_path_buf(), 512, 1024 * 1024)
                .await
                .unwrap();
            assert!(!res.corrupt, "Schnitt bei {schnitt}");
            // Fehlende Endbytes, die ohnehin 0x00 sind, stellt das Padding wieder her.
            let unveraendert = data.get(start..ende) == original.get(start..ende);
            let erwartet = if unveraendert { &soll[..] } else { &soll[..2] };
            assert_eq!(res.records, erwartet, "Schnitt bei {schnitt}");
        }
    }
}

/// TST-STORE-JRN-5: Rollover/Verdichtung entfernt Zielbytes (Plan-Blob) nach Completed.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_5_compaction_removes_target_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let canary = b"CANARY_SECRET_USER_KEY_999";
    let id = sample_id(0x77);
    let scope = ResolvedScope {
        id,
        target_kind: TargetKind::Subject,
        keys: KeyScope::new(vec![(KeyPattern::Prefix(canary.to_vec()), Verdict::In)]).unwrap(),
        docs: vec![],
        plan_hash: [0x88; 32],
        unprovenanced: 0,
        expected_layers: Vec::new(),
    };
    let plan_blob = encode_resolved_scope(&scope).unwrap();

    let mut j = Journal::open(io.clone(), dir.path().to_path_buf(), 64, 1024 * 1024)
        .await
        .unwrap()
        .journal;
    j.append_batch(&[
        JournalRecord::Requested {
            id,
            target_hash: [0x11; 32],
            reason: ErasureReason::UserRequest,
            policy: ErasurePolicy::default(),
            ts: 1,
        },
        JournalRecord::Planned {
            id,
            plan_hash: [0x88; 32],
            expected_layers: vec![WitnessLayer::LsmMemtable],
            plan_blob,
            unprovenanced: 0,
        },
        JournalRecord::Completed { id, ts: 2 },
    ])
    .await
    .unwrap();

    let before = std::fs::read(dir.path().join(JOURNAL_FILE_NAME)).unwrap();
    assert!(before.windows(canary.len()).any(|w| w == canary));

    // Verdichten auf Summary
    j.compact(&[JournalRecord::Summary {
        id_hmac: [0xAA; 32],
        plan_hmac: [0xBB; 32],
        guarantee: 0b11,
        completed_at: 2,
    }])
    .await
    .unwrap();

    let after = std::fs::read(dir.path().join(JOURNAL_FILE_NAME)).unwrap();
    assert!(!after.windows(canary.len()).any(|w| w == canary));
}

/// `AP3-6`: Verschlüsseltes Journal (`v2`) schreibt weder in `journal.log` noch in
/// `journal.new` Klartext-`doc_key`-Bytes; falscher oder fehlender Schlüssel schlägt
/// fail-closed fehl; richtiger Schlüssel rekonstruiert alle Records exakt.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_enc_v2_roundtrip_no_plaintext_and_fail_closed() {
    use contextra_ports::Vfs as _;
    use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs};
    use std::path::Path;

    let km = Arc::new(KeyManager::try_new("journal-passphrase", &[0x5Au8; 32]).unwrap());
    let wrong_km =
        Arc::new(KeyManager::try_new("wrong-journal-passphrase", &[0x5Au8; 32]).unwrap());
    let canary = b"CANARY_SECRET_DOC_KEY_ENC_V2_4711";

    let id = sample_id(0x99);
    let scope = ResolvedScope {
        id,
        target_kind: TargetKind::Document,
        keys: KeyScope::new(vec![(KeyPattern::Exact(canary.to_vec()), Verdict::In)]).unwrap(),
        docs: vec![],
        plan_hash: [0xAB; 32],
        unprovenanced: 0,
        expected_layers: Vec::new(),
    };
    let plan_blob = encode_resolved_scope(&scope).unwrap();
    let mut records = all_sample_records();
    records.push(JournalRecord::Planned {
        id,
        plan_hash: [0xAB; 32],
        expected_layers: vec![WitnessLayer::LsmMemtable],
        plan_blob,
        unprovenanced: 0,
    });

    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;

    // 1. Schreiben im v2-Format: kein Klartext in journal.log.
    {
        let opened = Journal::open_with_key(
            io.clone(),
            dir.path().to_path_buf(),
            4096,
            16 * 1024 * 1024,
            Some(Arc::clone(&km)),
        )
        .await
        .unwrap();
        assert!(!opened.corrupt);
        let mut j = opened.journal;
        j.append_batch(&records).await.unwrap();

        let raw_after_append = std::fs::read(dir.path().join(JOURNAL_FILE_NAME)).unwrap();
        assert_eq!(
            u16::from_le_bytes(raw_after_append[8..10].try_into().unwrap()),
            JOURNAL_VERSION_ENC
        );
        assert!(
            !raw_after_append.windows(canary.len()).any(|w| w == canary),
            "journal.log darf nach append_batch keinen Klartext-doc_key enthalten"
        );

        // Verdichtung mit noch offenem Planned-Record: bleibt v2 und ohne Klartext.
        j.compact(&records).await.unwrap();
        let raw_after_compact = std::fs::read(dir.path().join(JOURNAL_FILE_NAME)).unwrap();
        assert_eq!(
            u16::from_le_bytes(raw_after_compact[8..10].try_into().unwrap()),
            JOURNAL_VERSION_ENC
        );
        assert!(
            !raw_after_compact.windows(canary.len()).any(|w| w == canary),
            "journal.log darf nach compact keinen Klartext-doc_key enthalten"
        );
    }

    // 2. Öffnen ohne Schlüssel (None) -> fail-closed.
    let no_key = Journal::open_with_key(
        io.clone(),
        dir.path().to_path_buf(),
        4096,
        16 * 1024 * 1024,
        None,
    )
    .await
    .unwrap();
    assert!(
        no_key.corrupt,
        "v2 ohne Schlüssel muss fail-closed scheitern"
    );
    assert!(no_key.journal.is_poisoned());

    // 3. Öffnen mit falschem Schlüssel -> fail-closed.
    let wrong = Journal::open_with_key(
        io.clone(),
        dir.path().to_path_buf(),
        4096,
        16 * 1024 * 1024,
        Some(Arc::clone(&wrong_km)),
    )
    .await
    .unwrap();
    assert!(
        wrong.corrupt,
        "v2 mit falschem Schlüssel muss fail-closed scheitern"
    );
    assert!(wrong.journal.is_poisoned());

    // 4. Öffnen mit richtigem Schlüssel -> exakte Rekonstruktion aller Records.
    let reopened = Journal::open_with_key(
        io.clone(),
        dir.path().to_path_buf(),
        4096,
        16 * 1024 * 1024,
        Some(Arc::clone(&km)),
    )
    .await
    .unwrap();
    assert!(!reopened.corrupt);
    assert!(!reopened.torn_tail_truncated);
    assert_eq!(reopened.records, records);

    // 5. Auch journal.new während compact enthält niemals Klartext-doc_key.
    let vfs_dir = Path::new("/enc_journal");
    let mut saw_journal_new = false;
    for at in 1..=10u64 {
        let vfs = CrashVfs::new(CrashSeed(at));
        let vio = StoreIo::new(Arc::new(vfs.clone()));
        vfs.create_dir_all(vfs_dir).unwrap();
        vfs.sync_dir(Path::new("/")).unwrap();
        let mut j = Journal::open_with_key(
            vio,
            vfs_dir.to_path_buf(),
            4096,
            16 * 1024 * 1024,
            Some(Arc::clone(&km)),
        )
        .await
        .unwrap()
        .journal;
        let start = vfs.op_count();
        vfs.crash_after(start + at);
        let _compact_res = j.compact(&records).await;
        let tree = vfs.snapshot_tree();
        for (path, file) in &tree.files {
            if path.ends_with(JOURNAL_NEW_NAME) {
                saw_journal_new = true;
            }
            for bytes in [file.volatile.as_deref(), file.durable.as_deref()]
                .into_iter()
                .flatten()
            {
                assert!(
                    !bytes.windows(canary.len()).any(|w| w == canary),
                    "{path:?} enthält Klartext-doc_key bei Crash-Op {at}"
                );
            }
        }
    }
    assert!(
        saw_journal_new,
        "Positivkontrolle: journal.new muss während compact beobachtet worden sein"
    );
}

/// `AP3-6`: Ein v1-Altbestand öffnet im verschlüsselten Store lesbar und wird beim nächsten
/// `compact` atomar auf verschlüsseltes v2 umgeschrieben.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_v1_legacy_migrates_to_v2_on_compact() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let km = Arc::new(KeyManager::try_new("migrate-passphrase", &[0x3Cu8; 32]).unwrap());
    let canary = b"CANARY_LEGACY_V1_MIGRATION_KEY";
    let id = sample_id(0x42);
    let scope = ResolvedScope {
        id,
        target_kind: TargetKind::Document,
        keys: KeyScope::new(vec![(KeyPattern::Exact(canary.to_vec()), Verdict::In)]).unwrap(),
        docs: vec![],
        plan_hash: [0x44; 32],
        unprovenanced: 0,
        expected_layers: Vec::new(),
    };
    let rec = JournalRecord::Planned {
        id,
        plan_hash: [0x44; 32],
        expected_layers: vec![WitnessLayer::LsmMemtable],
        plan_blob: encode_resolved_scope(&scope).unwrap(),
        unprovenanced: 0,
    };

    // Altbestand in v1 schreiben.
    {
        let mut j = Journal::open(io.clone(), dir.path().to_path_buf(), 512, 1024 * 1024)
            .await
            .unwrap()
            .journal;
        j.append_batch(std::slice::from_ref(&rec)).await.unwrap();
    }
    let plain_bytes = std::fs::read(dir.path().join(JOURNAL_FILE_NAME)).unwrap();
    assert!(plain_bytes.windows(canary.len()).any(|w| w == canary));

    // Mit Schlüssel öffnen -> liest v1 fehlerfrei, compact schreibt v2 ohne Klartext.
    let opened = Journal::open_with_key(
        io.clone(),
        dir.path().to_path_buf(),
        512,
        1024 * 1024,
        Some(Arc::clone(&km)),
    )
    .await
    .unwrap();
    assert!(!opened.corrupt);
    assert_eq!(opened.records, vec![rec.clone()]);
    let mut j = opened.journal;
    j.compact(std::slice::from_ref(&rec)).await.unwrap();
    drop(j);

    let enc_bytes = std::fs::read(dir.path().join(JOURNAL_FILE_NAME)).unwrap();
    assert_eq!(
        u16::from_le_bytes(enc_bytes[8..10].try_into().unwrap()),
        JOURNAL_VERSION_ENC
    );
    assert!(!enc_bytes.windows(canary.len()).any(|w| w == canary));

    // Erneut öffnen mit Schlüssel -> identische Daten.
    let reopened = Journal::open_with_key(io, dir.path().to_path_buf(), 512, 1024 * 1024, Some(km))
        .await
        .unwrap();
    assert!(!reopened.corrupt);
    assert_eq!(reopened.records, vec![rec]);
}

/// `AP3-8`: `reject_legacy_v1 == true` lehnt ein v1-Klartextjournal im verschlüsselten Store
/// fail-closed ab; `is_legacy_v1_on_disk` meldet `true` für v1 und `false` nach v2-Migration.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_strict_rejects_legacy_v1() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let km = Arc::new(KeyManager::try_new("strict-passphrase", &[0x5Au8; 32]).unwrap());
    let rec = JournalRecord::GateIntent {
        id: sample_id(0x99),
        ts: 123,
    };

    assert!(!is_legacy_v1_on_disk_sync(&io, dir.path()).unwrap());
    {
        let mut j = Journal::open(io.clone(), dir.path().to_path_buf(), 512, 1024 * 1024)
            .await
            .unwrap()
            .journal;
        j.append_batch(std::slice::from_ref(&rec)).await.unwrap();
    }
    assert!(is_legacy_v1_on_disk_sync(&io, dir.path()).unwrap());

    let strict = Journal::open_with_key_options(
        io.clone(),
        dir.path().to_path_buf(),
        512,
        1024 * 1024,
        Some(Arc::clone(&km)),
        true,
    )
    .await
    .unwrap();
    assert!(strict.corrupt);
    assert!(strict.journal.is_poisoned());

    let compat = Journal::open_with_key(
        io.clone(),
        dir.path().to_path_buf(),
        512,
        1024 * 1024,
        Some(Arc::clone(&km)),
    )
    .await
    .unwrap();
    assert!(!compat.corrupt);
    assert!(compat.journal.was_legacy_v1());
    let mut j = compat.journal;
    j.compact(std::slice::from_ref(&rec)).await.unwrap();
    drop(j);

    assert!(!is_legacy_v1_on_disk_sync(&io, dir.path()).unwrap());
    let strict_ok = Journal::open_with_key_options(
        io,
        dir.path().to_path_buf(),
        512,
        1024 * 1024,
        Some(km),
        true,
    )
    .await
    .unwrap();
    assert!(!strict_ok.corrupt);
    assert!(!strict_ok.journal.was_legacy_v1());
    assert_eq!(strict_ok.records, vec![rec]);
}

/// `AP5`: Roundtrip der neuen Tags 17 (`KeysDestroyed`), 18 (`KeyPlan`) und 19 (`CompletedV2`)
/// im Klartextjournal (v1) sowie im verschlüsselten Journal (v2), samt Grenzen.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_ap5_roundtrip_tags_17_18_19_v1_and_v2() {
    let io = crate::io_seam::StoreEnv::system().io;
    let id = sample_id(0xA5);
    let records = vec![
        JournalRecord::KeyPlan {
            id,
            targets: vec![
                KeyRevocationTarget {
                    kind: KeyRevocationTarget::KIND_DOCUMENT,
                    id_hash: [0x11; 16],
                },
                KeyRevocationTarget {
                    kind: KeyRevocationTarget::KIND_SUBJECT,
                    id_hash: [0x22; 16],
                },
                KeyRevocationTarget {
                    kind: KeyRevocationTarget::KIND_HOLD,
                    id_hash: [0x33; 16],
                },
            ],
        },
        JournalRecord::KeyPlan {
            id,
            targets: Vec::new(),
        },
        JournalRecord::KeysDestroyed { id, key_epoch: 42 },
        JournalRecord::CompletedV2 {
            id,
            ts: 1_700_000_123_456,
            purged_seq: 9_876,
        },
    ];

    // 1. Klartext-Journal (v1)
    let dir_v1 = tempfile::tempdir().unwrap();
    {
        let mut j = Journal::open(
            io.clone(),
            dir_v1.path().to_path_buf(),
            4096,
            16 * 1024 * 1024,
        )
        .await
        .unwrap()
        .journal;
        j.append_batch(&records).await.unwrap();
    }
    let reopened_v1 = Journal::open(
        io.clone(),
        dir_v1.path().to_path_buf(),
        4096,
        16 * 1024 * 1024,
    )
    .await
    .unwrap();
    assert!(!reopened_v1.corrupt);
    assert!(!reopened_v1.torn_tail_truncated);
    assert_eq!(reopened_v1.records, records);

    // 2. Verschlüsseltes Journal (v2) inkl. compact
    let dir_v2 = tempfile::tempdir().unwrap();
    let km = Arc::new(KeyManager::try_new("ap5-journal-pass", &[0xA5u8; 32]).unwrap());
    {
        let mut j = Journal::open_with_key(
            io.clone(),
            dir_v2.path().to_path_buf(),
            4096,
            16 * 1024 * 1024,
            Some(Arc::clone(&km)),
        )
        .await
        .unwrap()
        .journal;
        j.append_batch(&records).await.unwrap();
        j.compact(&records).await.unwrap();
    }
    let reopened_v2 = Journal::open_with_key(
        io,
        dir_v2.path().to_path_buf(),
        4096,
        16 * 1024 * 1024,
        Some(km),
    )
    .await
    .unwrap();
    assert!(!reopened_v2.corrupt);
    assert!(!reopened_v2.torn_tail_truncated);
    assert_eq!(reopened_v2.records, records);

    // 3. Fail-Closed-Grenzen für Tag 18
    let bad_kind = JournalRecord::KeyPlan {
        id,
        targets: vec![KeyRevocationTarget {
            kind: 99,
            id_hash: [0x44; 16],
        }],
    };
    assert!(matches!(
        bad_kind.encode_frame(16 * 1024 * 1024),
        Err(ErasureError::InvalidTarget(_))
    ));

    let too_many = JournalRecord::KeyPlan {
        id,
        targets: vec![
            KeyRevocationTarget {
                kind: KeyRevocationTarget::KIND_DOCUMENT,
                id_hash: [0x55; 16],
            };
            MAX_KEY_REVOCATION_TARGETS + 1
        ],
    };
    assert!(matches!(
        too_many.encode_frame(16 * 1024 * 1024),
        Err(ErasureError::InvalidTarget(_))
    ));
}

/// Abgeschnittener Journal-Header (1..16 Bytes) muss fail-closed als korrupt gelten;
/// leere Datei (0 Bytes) öffnet sauber zur späteren Initialisierung.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_truncated_header_fail_closed_and_empty_ok() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let log_path = dir.path().join(JOURNAL_FILE_NAME);

    // 0 Bytes -> sauber, nicht korrupt.
    std::fs::write(&log_path, []).unwrap();
    let empty = Journal::open(io.clone(), dir.path().to_path_buf(), 512, 1024 * 1024)
        .await
        .unwrap();
    assert!(!empty.corrupt);
    assert!(!empty.torn_tail_truncated);
    assert!(empty.records.is_empty());

    // 1..16 Bytes -> fail-closed.
    let valid_hdr = codec::encode_journal_header_v1();
    for len in 1..JOURNAL_HEADER_LEN {
        std::fs::write(&log_path, &valid_hdr[..len]).unwrap();
        let res = Journal::open(io.clone(), dir.path().to_path_buf(), 512, 1024 * 1024)
            .await
            .unwrap();
        assert!(res.corrupt, "Header mit Länge {len} muss korrupt sein");
        assert!(res.journal.is_poisoned());
    }
}

/// Verschlüsseltes Journal (`v2`): Schnitt an jedem Byte des letzten Frames heilt als
/// Torn Tail (mit und ohne Nullpadding); ein Bitflip vor dem letzten Frame bleibt fail-closed.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_v2_truncated_tail_heals_and_mid_bitflip_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let km = Arc::new(KeyManager::try_new("v2-edge-pass", &[0x77u8; 32]).unwrap());
    let id = sample_id(0xE2);
    let soll = vec![
        JournalRecord::GateIntent { id, ts: 100 },
        JournalRecord::KeysDestroyed { id, key_epoch: 7 },
        JournalRecord::CompletedV2 {
            id,
            ts: 200,
            purged_seq: 99,
        },
    ];
    let mut enden = Vec::new();
    {
        let mut j = Journal::open_with_key(
            io.clone(),
            dir.path().to_path_buf(),
            512,
            1024 * 1024,
            Some(Arc::clone(&km)),
        )
        .await
        .unwrap()
        .journal;
        for r in &soll {
            j.append_batch(std::slice::from_ref(r)).await.unwrap();
            enden.push(j.offset() as usize);
        }
    }

    let log_path = dir.path().join(JOURNAL_FILE_NAME);
    let original = std::fs::read(&log_path).unwrap();
    let (start_last, end_last) = (enden[1], enden[2]);

    // 1. Schnitt an jeder Byte-Grenze des letzten v2-Frames.
    for schnitt in start_last..end_last {
        let mit_nullen = {
            let mut d = original.clone();
            d[schnitt..].fill(0);
            d
        };
        for data in [original[..schnitt].to_vec(), mit_nullen] {
            std::fs::write(&log_path, &data).unwrap();
            let res = Journal::open_with_key(
                io.clone(),
                dir.path().to_path_buf(),
                512,
                1024 * 1024,
                Some(Arc::clone(&km)),
            )
            .await
            .unwrap();
            assert!(!res.corrupt, "v2-Schnitt bei {schnitt}");
            let unveraendert = data.get(start_last..end_last) == original.get(start_last..end_last);
            let erwartet = if unveraendert { &soll[..] } else { &soll[..2] };
            assert_eq!(res.records, erwartet, "v2-Schnitt bei {schnitt}");
        }
    }

    // 2. Bitflip im ersten Frame (vor dem letzten) -> fail-closed ohne Kürzung.
    let mut mid_corrupt = original.clone();
    mid_corrupt[JOURNAL_HEADER_LEN + 4] ^= 0x01; // erstes Nonce-Byte
    std::fs::write(&log_path, &mid_corrupt).unwrap();
    let res = Journal::open_with_key(io, dir.path().to_path_buf(), 512, 1024 * 1024, Some(km))
        .await
        .unwrap();
    assert!(res.corrupt, "v2-Mid-Bitflip muss fail-closed sein");
    assert!(res.journal.is_poisoned());
    assert_eq!(std::fs::read(&log_path).unwrap(), mid_corrupt);
}

/// `decode_body` lehnt unbekannte Record-Tags und nachlaufende Bytes fail-closed ab;
/// ein `len == 0`-Feld gefolgt von Nicht-Null-Bytes wird im Replay als Korruption erkannt.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_jrn_codec_trailing_bytes_and_nonzero_after_zero_len() {
    let rec = JournalRecord::CompletedV2 {
        id: sample_id(0xC2),
        ts: 1234,
        purged_seq: 5678,
    };
    let mut body = rec.encode_body(1024).unwrap();
    assert_eq!(JournalRecord::decode_body(&body).unwrap(), rec);

    // Nachlaufendes Byte im Frame-Body.
    body.push(0x00);
    assert!(JournalRecord::decode_body(&body).is_err());

    // Unbekannte Record-Tags.
    for tag in [0u8, 20u8, 255u8] {
        assert!(JournalRecord::decode_body(&[tag]).is_err());
    }

    // Nicht-Null-Byte im vorallokierten Nullbereich nach len == 0 -> fail-closed.
    let dir = tempfile::tempdir().unwrap();
    let io = crate::io_seam::StoreEnv::system().io;
    let end_after_r1;
    {
        let mut j = Journal::open(io.clone(), dir.path().to_path_buf(), 512, 1024 * 1024)
            .await
            .unwrap()
            .journal;
        j.append_batch(std::slice::from_ref(&rec)).await.unwrap();
        end_after_r1 = j.offset() as usize;
    }
    let log_path = dir.path().join(JOURNAL_FILE_NAME);
    let mut data = std::fs::read(&log_path).unwrap();
    assert!(end_after_r1 + 8 < data.len());
    data[end_after_r1 + 5] = 0xAA;
    std::fs::write(&log_path, &data).unwrap();

    let res = Journal::open(io, dir.path().to_path_buf(), 512, 1024 * 1024)
        .await
        .unwrap();
    assert!(res.corrupt);
    assert!(res.journal.is_poisoned());
}

/// `B-589`-Umfeld: Die eingebettete Bibliothek arbeitet unter `TenantId::SYSTEM`. Ein Plan,
/// den der Decoder ablehnt, sperrt beim nächsten Öffnen den ganzen Store (fail-closed).
#[test]
fn plan_fuer_system_mandanten_ist_wieder_lesbar() {
    let tenant = TenantId::SYSTEM;
    let collection = "akte".to_string();
    for doc in [
        DocScope::Set {
            tenant,
            collection: collection.clone(),
            docs: std::collections::BTreeSet::new(),
        },
        DocScope::Collection { tenant, collection },
        DocScope::Tenant { tenant },
    ] {
        let scope = ResolvedScope {
            id: sample_id(0x44),
            target_kind: TargetKind::Tenant,
            keys: KeyScope::default(),
            docs: vec![doc],
            plan_hash: [0x55; 32],
            unprovenanced: 0,
            expected_layers: Vec::new(),
        };
        let blob = encode_resolved_scope(&scope).unwrap();
        assert_eq!(decode_resolved_scope(&blob).unwrap().docs, scope.docs);
    }
}
