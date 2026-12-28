#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use std::io::Write;

fn sample_batch(seq: u64, ts_ms: u64) -> DurableBatch {
    DurableBatch {
        commit_seq: CommitSeq::from_wire(seq),
        commit_unix_ms: ts_ms,
        ops: vec![
            WalOp::PutRecord {
                tenant: TenantId::try_new(1).unwrap(),
                col: CatalogColId(2),
                gen: GenerationId(seq),
                slot: ChunkSlot(seq as u32),
                record_bytes: Bytes::from_static(b"rec-bytes"),
            },
            WalOp::PutManifest {
                tenant: TenantId::try_new(1).unwrap(),
                col: CatalogColId(2),
                expected_version: Some(seq - 1),
                doc_key: DocKey::try_new(b"doc-1".to_vec()).unwrap(),
                manifest_bytes: Bytes::from_static(b"man-bytes"),
            },
        ],
        applied_bytes: 128,
    }
}

/// `D-183`: Nur ein abgerissener `MFW5`-Header ohne Inhalt dahinter gilt als unbegonnen.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn unstarted_segment_bleibt_bei_fremdem_inhalt_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let seg = dir.path().join("wal_000001.wal");
    let io = crate::io_seam::StoreEnv::system().io;
    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(7),
        seg_id: 1,
    }
    .encode();
    let classify = |head: &[u8], tail: &[u8]| {
        let mut bytes = head.to_vec();
        bytes.resize(4096, 0);
        bytes.extend_from_slice(tail);
        std::fs::write(&seg, bytes).unwrap();
        unstarted_segment(&io, &seg, 1).unwrap()
    };
    assert_eq!(classify(&[], &[]), Some(UnstartedSegment::Blank));
    for cut in 1..=20 {
        assert_eq!(
            classify(&hdr[..cut], &[]),
            Some(UnstartedSegment::TornHeader),
            "Schnitt bei {cut}"
        );
    }
    assert_eq!(classify(&hdr, &[]), None, "gültiger Header");
    assert_eq!(classify(&hdr[..10], &[1]), None, "Inhalt hinter dem Header");
    assert_eq!(classify(b"MFW4", &[]), None, "älteres Format");
    assert_eq!(
        classify(&[], &[1]),
        Some(UnstartedSegment::HeaderLost),
        "Rest ohne Header und ohne Frame"
    );
    for durable_to in [0, 24] {
        let site = FrameSite {
            seg_id: 1,
            offset: 4096,
            durable_to,
            prev_tag: &[0; 16],
        };
        let (frame, _) = encode_frame(&sample_batch(1, 1), site, &[0; 8], 0, None).unwrap();
        assert_eq!(classify(&[], &frame), None, "Frame ohne Header");
    }
    let mut fremde_version = hdr;
    fremde_version[4] = MFW5_FORMAT_VERSION + 1;
    assert_eq!(classify(&fremde_version, &[]), None, "fremde Version");
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn mfw5_plaintext_and_aead_roundtrip_and_three_way_tail() {
    let dir = tempfile::tempdir().unwrap();
    let seg = dir.path().join("000001.wal");
    let qdir = dir.path().join("wal.quarantine");

    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    let b1 = sample_batch(1, 1000);
    let b2 = sample_batch(2, 1005);
    let (f1, _) = encode_frame(
        &b1,
        FrameSite::after_confirmed(1, 24, &[0u8; 16]),
        &[0u8; 8],
        0,
        None,
    )
    .unwrap();
    let off2 = 24 + f1.len() as u64;
    let (f2, _) = encode_frame(
        &b2,
        FrameSite::after_confirmed(1, off2, &[0u8; 16]),
        &[0u8; 8],
        1,
        None,
    )
    .unwrap();

    {
        let mut f = std::fs::File::create(&seg).unwrap();
        f.write_all(&hdr.encode()).unwrap();
        f.write_all(&f1).unwrap();
        f.write_all(&f2).unwrap();
        // Torn-Rest: unvollständiger Frame-Präfix (Nicht-Nullbytes; Nullen bis EOF wären CleanEof nach SPEC-HO B4)
        f.write_all(&[0xAAu8; 5]).unwrap();
    }

    let mut replayed = Vec::new();
    let (_, rep) = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Quarantine,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |b| {
            replayed.push(b);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(replayed.len(), 2);
    assert_eq!(rep.wal_torn_tail_total, 1);
    assert!(rep.wal_tail_loss.is_none());

    // Jetzt einen Ambiguous-Frame anhängen (sync + len + !len gültig, CRC defekt).
    let valid_len = std::fs::metadata(&seg).unwrap().len();
    let (mut bad_last, _) = encode_frame(
        &sample_batch(3, 1010),
        FrameSite::after_confirmed(1, valid_len, &[0u8; 16]),
        &[0u8; 8],
        2,
        None,
    )
    .unwrap();
    bad_last[FRAME_HEAD_LEN + 4] ^= 0xFF; // Korrupt Payload -> CRC mismatch
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&seg).unwrap();
        f.write_all(&bad_last).unwrap();
    }

    // Fail policy bricht fail-stop mit WalTailAmbiguous ab und tastet Datei nicht an:
    let err = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Fail,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(err, ContextraError::WalTailAmbiguous(_)),
        "{err:?}"
    );

    // Quarantine policy sichert Rohbytes nach wal.quarantine/ und setzt OpenReport-Feld:
    let (_, rep_q) = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Quarantine,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| Ok(()),
    )
    .unwrap();
    let loss = rep_q.wal_tail_loss.expect("wal_tail_loss must be set");
    assert!(loss.quarantine_path.exists());
    assert_eq!(std::fs::metadata(&seg).unwrap().len(), valid_len);

    // Corrupt middle frame: defekter Frame gefolgt von gültigem Frame => IMMER fail-stop!
    let (f3_corrupt, _) = encode_frame(
        &sample_batch(3, 1010),
        FrameSite::after_confirmed(1, valid_len, &[0u8; 16]),
        &[0u8; 8],
        2,
        None,
    )
    .unwrap();
    let mut mid_bad = f3_corrupt.clone();
    mid_bad[FRAME_HEAD_LEN + 4] ^= 0xAA;
    let off4 = valid_len + mid_bad.len() as u64;
    let (f4_valid, _) = encode_frame(
        &sample_batch(4, 1020),
        FrameSite::after_confirmed(1, off4, &[0u8; 16]),
        &[0u8; 8],
        3,
        None,
    )
    .unwrap();
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&seg).unwrap();
        f.write_all(&mid_bad).unwrap();
        f.write_all(&f4_valid).unwrap();
    }
    let corrupt_err = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Quarantine,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(corrupt_err, ContextraError::WalCorruption { .. }),
        "{corrupt_err:?}"
    );
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn mfw5_aead_chained_roundtrip_and_downgrade_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let seg = dir.path().join("000001_enc.wal");
    let qdir = dir.path().join("wal.quarantine");
    let km = Arc::new(KeyManager::try_new("top-secret", b"salt-v3-aead").unwrap());
    let boot_random = [0x42u8; 8];

    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: MFW5_FLAG_ENCRYPTED,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    let (f1, tag1) = encode_frame(
        &sample_batch(1, 10),
        FrameSite::after_confirmed(1, 24, &[0u8; 16]),
        &boot_random,
        0,
        Some(&km),
    )
    .unwrap();
    let off2 = 24 + f1.len() as u64;
    let (f2, tag2) = encode_frame(
        &sample_batch(2, 20),
        FrameSite::after_confirmed(1, off2, &tag1),
        &boot_random,
        1,
        Some(&km),
    )
    .unwrap();

    {
        let mut f = std::fs::File::create(&seg).unwrap();
        f.write_all(&hdr.encode()).unwrap();
        f.write_all(&f1).unwrap();
        f.write_all(&f2).unwrap();
    }

    let mut out = Vec::new();
    let (_, rep) = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        Some(&km),
        WalTailPolicy::Fail,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |b| {
            out.push(b);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(rep.last_tag, tag2);

    // Downgrade-Schutz I-11: Klartext-Segment bei aktivem KeyManager abgelehnt.
    let plain_seg = dir.path().join("plain.wal");
    let plain_hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    std::fs::write(&plain_seg, plain_hdr.encode()).unwrap();
    let err = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &plain_seg,
        &qdir,
        Some(&km),
        WalTailPolicy::Fail,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(err, ContextraError::UnsupportedStoreVersion { .. }),
        "{err:?}"
    );
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn mfw5_rejects_legacy_headers_and_i_wal_1_seq_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let qdir = dir.path().join("wal.quarantine");
    for magic in [b"MFW2", b"MFW3", b"MFW4"] {
        let mut bytes = [0u8; 24];
        bytes[0..4].copy_from_slice(magic);
        let p = dir
            .path()
            .join(format!("{}.wal", std::str::from_utf8(magic).unwrap()));
        std::fs::write(&p, bytes).unwrap();
        let err = replay_segment_streaming(
            &crate::io_seam::StoreEnv::system(),
            &p,
            &qdir,
            None,
            WalTailPolicy::Fail,
            DurabilityMode::Synced,
            CommitSeq::from_wire(1),
            [0u8; 16],
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ContextraError::UnsupportedStoreVersion { .. }
        ));
    }

    // Sequenzlücke 1 -> 3 bricht I-WAL-1
    let seg = dir.path().join("gap.wal");
    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    let (f1, _) = encode_frame(
        &sample_batch(1, 10),
        FrameSite::after_confirmed(1, 24, &[0u8; 16]),
        &[0u8; 8],
        0,
        None,
    )
    .unwrap();
    let off2 = 24 + f1.len() as u64;
    let (f3, _) = encode_frame(
        &sample_batch(3, 20),
        FrameSite::after_confirmed(1, off2, &[0u8; 16]),
        &[0u8; 8],
        1,
        None,
    )
    .unwrap();
    {
        let mut f = std::fs::File::create(&seg).unwrap();
        f.write_all(&hdr.encode()).unwrap();
        f.write_all(&f1).unwrap();
        f.write_all(&f3).unwrap();
    }
    let err = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Quarantine,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(err, ContextraError::WalCorruption { .. }),
        "{err:?}"
    );
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn f14_wal_inspect_and_repair_handles_torn_tail() {
    let dir = tempfile::tempdir().unwrap();
    let seg = dir.path().join("wal_00000001.wal");
    let qdir = dir.path().join("wal.quarantine");
    let io = crate::io_seam::StoreEnv::system().io;

    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    let b1 = sample_batch(1, 1_000);
    let b2 = sample_batch(2, 2_000);
    let (f1, _) = encode_frame(
        &b1,
        FrameSite::after_confirmed(1, MFW5_HEADER_LEN as u64, &[0u8; 16]),
        &[0u8; 8],
        1,
        None,
    )
    .unwrap();
    let (f2, _) = encode_frame(
        &b2,
        FrameSite::after_confirmed(1, (MFW5_HEADER_LEN + f1.len()) as u64, &[0u8; 16]),
        &[0u8; 8],
        2,
        None,
    )
    .unwrap();

    let mut raw = hdr.encode().to_vec();
    raw.extend_from_slice(&f1);
    // Zweiten Frame abschneiden (Torn Tail):
    raw.extend_from_slice(&f2[..f2.len() / 2]);
    std::fs::write(&seg, &raw).unwrap();

    // 1. `inspect_wal_dir` ist rein lesend und verändert keine Bytes:
    let inspected = inspect_wal_dir(&io, dir.path(), None).unwrap();
    assert_eq!(inspected.len(), 1);
    assert_eq!(inspected[0].frames_ok, 1);
    assert!(inspected[0].tail_issue);
    assert_eq!(std::fs::read(&seg).unwrap(), raw);

    // 2. `repair_wal_dir` kürzt den abgerissenen Tail sauber:
    let reports = repair_wal_dir(
        &crate::io_seam::StoreEnv::system(),
        dir.path(),
        &qdir,
        None,
        WalTailPolicy::Quarantine,
    )
    .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].frames_replayed, 1);
    assert!(reports[0].wal_torn_tail_total > 0);

    // 3. Danach ist das Segment sauber:
    let after = inspect_wal_dir(&io, dir.path(), None).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].frames_ok, 1);
    assert!(!after[0].tail_issue);
    assert!(after[0].error.is_none());
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn zero_tail_is_clean_eof() {
    let dir = tempfile::tempdir().unwrap();
    let qdir = dir.path().join("wal.quarantine");
    let seg = dir.path().join("wal_000001.wal");
    let io = crate::io_seam::StoreEnv::system().io;

    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    let b1 = sample_batch(1, 1_000);
    let (f1, _) = encode_frame(
        &b1,
        FrameSite::after_confirmed(1, MFW5_HEADER_LEN as u64, &[0u8; 16]),
        &[0u8; 8],
        1,
        None,
    )
    .unwrap();

    let mut raw = hdr.encode().to_vec();
    raw.extend_from_slice(&f1);
    let logical_end = raw.len() as u64;
    // Vorab genullter Tail über mehr als einen 1-MiB-Leseblock hinaus:
    raw.resize(raw.len() + STREAM_READ_CHUNK_BYTES + 4096, 0u8);
    std::fs::write(&seg, &raw).unwrap();

    // 1. `inspect_frame_slice` wertet Nullen als `CleanEof`:
    assert!(matches!(
        inspect_frame_slice(&[0u8; 64], hdr, logical_end, &[0u8; 16], None),
        FrameCheck::CleanEof
    ));
    assert!(matches!(
        inspect_frame_slice(&[0u8; 3], hdr, logical_end, &[0u8; 16], None),
        FrameCheck::CleanEof
    ));

    // 2. `inspect_wal_dir` meldet kein `tail_issue` bei Nullen bis EOF:
    let inspected = inspect_wal_dir(&io, dir.path(), None).unwrap();
    assert_eq!(inspected.len(), 1);
    assert_eq!(inspected[0].frames_ok, 1);
    assert!(!inspected[0].tail_issue);
    assert!(inspected[0].error.is_none());

    // 3. `replay_segment_streaming` zählt keinen Torn-Tail und kürzt die Vorabfüllung nicht:
    let mut replayed = Vec::new();
    let (_h, rep) = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Fail,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |b| {
            replayed.push(b);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(replayed.len(), 1);
    assert_eq!(rep.wal_torn_tail_total, 0);
    assert_eq!(rep.valid_end_offset, logical_end);
    assert!(!rep.recovered_with_loss);
}

/// Segment mit `n` Frames; liefert Rohbytes und die Startoffsets aller Frames plus Dateiende.
fn segment_mit_frames(n: u64, km: Option<&KeyManager>) -> (Vec<u8>, Vec<usize>) {
    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: if km.is_some() { MFW5_FLAG_ENCRYPTED } else { 0 },
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    let mut raw = hdr.encode().to_vec();
    let mut grenzen = vec![raw.len()];
    let mut tag = [0u8; 16];
    for seq in 1..=n {
        let (f, t) = encode_frame(
            &sample_batch(seq, 1_000 + seq),
            FrameSite::after_confirmed(1, raw.len() as u64, &tag),
            &[0x42u8; 8],
            seq as u32,
            km,
        )
        .unwrap();
        if km.is_some() {
            tag = t;
        }
        raw.extend_from_slice(&f);
        grenzen.push(raw.len());
    }
    (raw, grenzen)
}

fn replay_fail(seg: &Path, km: Option<&Arc<KeyManager>>) -> Result<u64> {
    let mut n = 0u64;
    replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        seg,
        &seg.with_extension("quarantine"),
        km,
        WalTailPolicy::Fail,
        DurabilityMode::Buffered,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| {
            n += 1;
            Ok(())
        },
    )?;
    Ok(n)
}

fn scan_readonly(seg: &Path, km: Option<&Arc<KeyManager>>) -> Result<u64> {
    let mut n = 0u64;
    scan_segment_readonly(
        &crate::io_seam::StoreEnv::system().io,
        seg,
        km,
        [0u8; 16],
        |_| {
            n += 1;
            Ok(true)
        },
    )?;
    Ok(n)
}

/// Jedes Bit jedes Frames, dem noch ein gültiger Frame folgt, einzeln gekippt.
fn bitflips_vor_dem_letzten_frame(
    km: Option<&Arc<KeyManager>>,
    pruefe: impl Fn(&Path, &[u8]) -> Option<String>,
) {
    let dir = tempfile::tempdir().unwrap();
    let seg = dir.path().join("flip.wal");
    let (raw, grenzen) = segment_mit_frames(3, km.map(Arc::as_ref));
    let mut verstoesse = Vec::new();
    for byte in grenzen[0]..grenzen[2] {
        for bit in 0..8 {
            let mut defekt = raw.clone();
            defekt[byte] ^= 1 << bit;
            std::fs::write(&seg, &defekt).unwrap();
            if let Some(v) = pruefe(&seg, &defekt) {
                verstoesse.push(format!("Byte {byte} Bit {bit}: {v}"));
            }
        }
    }
    assert!(
        verstoesse.is_empty(),
        "{} Verstöße, erste: {:#?}",
        verstoesse.len(),
        verstoesse.iter().take(8).collect::<Vec<_>>()
    );
}

fn pruefe_replay(km: Option<&Arc<KeyManager>>) {
    bitflips_vor_dem_letzten_frame(km, |seg, defekt| match replay_fail(seg, km) {
        Ok(n) => Some(format!("Replay meldet Ok mit {n} Frames")),
        Err(_) if std::fs::read(seg).unwrap() != defekt => {
            Some("Replay hat das beschädigte Segment verändert".into())
        }
        Err(_) => None,
    });
}

fn pruefe_scan(km: Option<&Arc<KeyManager>>) {
    bitflips_vor_dem_letzten_frame(km, |seg, _| match scan_readonly(seg, km) {
        Ok(n) => Some(format!("Scan meldet Ok mit {n} von 3 Frames")),
        Err(_) => None,
    });
}

fn test_km() -> Arc<KeyManager> {
    Arc::new(KeyManager::try_new("top-secret", b"salt-bitflip-matrix").unwrap())
}

/// `I-10`: Schaden vor einem gültigen Frame ist nie ein Torn Tail.
#[test]
#[cfg_attr(miri, ignore = "requires OS fsync (D-09)")]
fn bitflip_vor_dem_letzten_frame_stoppt_replay_klartext() {
    pruefe_replay(None);
}

#[test]
#[cfg_attr(miri, ignore = "requires OS fsync (D-09)")]
fn bitflip_vor_dem_letzten_frame_stoppt_replay_aead() {
    pruefe_replay(Some(&test_km()));
}

/// Gate A-7: `verify-erased` liest das WAL über diesen Scan. `Ok` nach einem
/// vorzeitigen Halt würde ungelesene Frames als gelöscht bezeugen.
#[test]
#[cfg_attr(miri, ignore = "requires OS fsync (D-09)")]
fn bitflip_vor_dem_letzten_frame_stoppt_readonly_scan_klartext() {
    pruefe_scan(None);
}

#[test]
#[cfg_attr(miri, ignore = "requires OS fsync (D-09)")]
fn bitflip_vor_dem_letzten_frame_stoppt_readonly_scan_aead() {
    pruefe_scan(Some(&test_km()));
}

/// Gate A-1 / `D-183`: Abbruch an jedem Byte liefert genau die vollständigen Frames.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn schnitt_an_jedem_byte_liefert_genau_die_vollstaendigen_frames() {
    let km = test_km();
    for km in [None, Some(&km)] {
        let dir = tempfile::tempdir().unwrap();
        let seg = dir.path().join("cut.wal");
        let (raw, grenzen) = segment_mit_frames(3, km.map(Arc::as_ref));
        for cut in grenzen[0]..=raw.len() {
            let ganz = grenzen.iter().skip(1).filter(|&&ende| ende <= cut).count();
            std::fs::write(&seg, &raw[..cut]).unwrap();
            assert_eq!(
                scan_readonly(&seg, km).unwrap(),
                ganz as u64,
                "Scan, Schnitt {cut}"
            );
            assert_eq!(std::fs::metadata(&seg).unwrap().len(), cut as u64);
            assert_eq!(
                replay_fail(&seg, km).unwrap(),
                ganz as u64,
                "Replay, Schnitt {cut}"
            );
            assert_eq!(
                std::fs::metadata(&seg).unwrap().len(),
                grenzen[ganz] as u64,
                "Tail nach Schnitt {cut} muss exakt bis zur Framegrenze gekürzt sein"
            );
        }
    }
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn zero_hole_followed_by_valid_frame_is_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let qdir = dir.path().join("wal.quarantine");
    let seg = dir.path().join("wal_000001.wal");

    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    let b1 = sample_batch(1, 1_000);
    let b2 = sample_batch(2, 2_000);
    let (f1, _) = encode_frame(
        &b1,
        FrameSite::after_confirmed(1, MFW5_HEADER_LEN as u64, &[0u8; 16]),
        &[0u8; 8],
        1,
        None,
    )
    .unwrap();
    let zero_hole = 64usize;
    let off2 = (MFW5_HEADER_LEN + f1.len() + zero_hole) as u64;
    let (f2, _) = encode_frame(
        &b2,
        FrameSite::after_confirmed(1, off2, &[0u8; 16]),
        &[0u8; 8],
        2,
        None,
    )
    .unwrap();

    let mut raw = hdr.encode().to_vec();
    raw.extend_from_slice(&f1);
    raw.resize(raw.len() + zero_hole, 0u8);
    raw.extend_from_slice(&f2);
    std::fs::write(&seg, &raw).unwrap();

    let err = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Quarantine,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, ContextraError::WalCorruption { .. }));
}
/// `B-584`: Frames an Seitengrenzen werden gelesen, neu geschrieben bleibt jeder Offset
/// erhalten, und eine zerrissene Füllung ist ein Tail, keine Korruption.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn ausgerichtete_frames_werden_gelesen_und_offsets_bleiben_erhalten() {
    let km = test_km();
    for km in [None, Some(&km)] {
        let dir = tempfile::tempdir().unwrap();
        let seg = dir.path().join("wal_000001.wal");
        let hdr = Mfw5Header {
            version: MFW5_FORMAT_VERSION,
            flags: if km.is_some() { MFW5_FLAG_ENCRYPTED } else { 0 },
            first_seq: CommitSeq::from_wire(1),
            seg_id: 1,
        };
        let mut raw = hdr.encode().to_vec();
        let mut tag = [0u8; 16];
        for seq in 1..=3u64 {
            let durable_to = if seq > 1 { raw.len() as u64 } else { 0 };
            if seq > 1 {
                raw.resize(raw.len().next_multiple_of(4096), 0);
            }
            let (frame, next) = encode_frame(
                &sample_batch(seq, 1_000 + seq),
                FrameSite {
                    seg_id: 1,
                    offset: raw.len() as u64,
                    durable_to,
                    prev_tag: &tag,
                },
                &[0x42u8; 8],
                seq as u32,
                km.map(Arc::as_ref),
            )
            .unwrap();
            tag = next;
            raw.extend_from_slice(&frame);
        }
        std::fs::write(&seg, &raw).unwrap();
        assert_eq!(scan_readonly(&seg, km).unwrap(), 3);
        let inspected =
            inspect_wal_dir(&crate::io_seam::StoreEnv::system().io, dir.path(), km).unwrap();
        assert!(!inspected[0].tail_issue, "{inspected:?}");

        let env = crate::io_seam::StoreEnv::system();
        let reader = Mfw5SegmentReader::open(
            &env,
            &seg,
            &dir.path().join("q"),
            km,
            WalTailPolicy::Fail,
            DurabilityMode::Synced,
            CommitSeq::from_wire(1),
            [0u8; 16],
        )
        .unwrap();
        let (res, _) = reader.rewrite_durable(RewriteTarget::NewFile(dir.path().join("neu.tmp")));
        res.unwrap();
        assert_eq!(std::fs::read(&seg).unwrap(), raw);

        // Dritter Frame zerrissen: nur sein Anfang steht hinter der Füllung.
        raw.truncate(8192 + 10);
        std::fs::write(&seg, &raw).unwrap();
        assert_eq!(replay_fail(&seg, km).unwrap(), 2);
    }
}

/// `B-547`: 10 000 Frames werden vollständig gelesen, in Stapel gezählt und die
/// Dekodierzeit wird gemessen. Die Zeitgrenze von 500 ms gilt nur im Release-Profil.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn crash_open_10k_frames_unter_500ms() {
    let dir = tempfile::tempdir().unwrap();
    let seg = dir.path().join("wal_00000001.wal");
    let qdir = dir.path().join("wal.quarantine");
    let hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: 0,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    const FRAMES: u64 = 10_000;
    let mut raw = hdr.encode().to_vec();
    for seq in 1..=FRAMES {
        let b = sample_batch(seq, seq);
        let (f, _) = encode_frame(
            &b,
            FrameSite::after_confirmed(1, raw.len() as u64, &[0u8; 16]),
            &[0u8; 8],
            u32::try_from(seq).unwrap(),
            None,
        )
        .unwrap();
        raw.extend_from_slice(&f);
    }
    std::fs::write(&seg, &raw).unwrap();

    let clock = contextra_ports::clock::SystemClock::new();
    let start = contextra_ports::clock::Clock::monotonic_nanos(&clock);
    let mut seen = 0u64;
    let (_, rep) = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg,
        &qdir,
        None,
        WalTailPolicy::Quarantine,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |_| {
            seen += 1;
            Ok(())
        },
    )
    .unwrap();
    let elapsed = std::time::Duration::from_nanos(
        contextra_ports::clock::Clock::monotonic_nanos(&clock) - start,
    );
    assert_eq!(seen, FRAMES);
    assert_eq!(rep.frames_replayed, FRAMES);
    assert_eq!(
        rep.batches_replayed(),
        FRAMES.div_ceil(REPLAY_BATCH_FRAMES as u64)
    );
    assert!(rep.decode_elapsed_ns > 0, "Dekodierzeit nicht gemessen");
    assert!(u128::from(rep.decode_elapsed_ns) <= elapsed.as_nanos());
    #[cfg(not(debug_assertions))]
    assert!(elapsed.as_millis() < 500, "Replay dauerte {elapsed:?}");
}

#[test]
fn put_sealed_vector_payload_roundtrip() {
    let batch = DurableBatch {
        commit_seq: CommitSeq::from_wire(7),
        commit_unix_ms: 1_700_000_000_000,
        ops: vec![WalOp::PutSealedVector {
            tenant: TenantId(2),
            col: CatalogColId(5),
            slot: ChunkSlot(11),
            dim: 8,
            sealed_bytes: Bytes::from_static(b"\x81sealed-vector-envelope"),
        }],
        applied_bytes: 0,
    };
    let encoded = encode_batch_payload(&batch).unwrap();
    let decoded = decode_batch_payload(&encoded, 0).unwrap();
    assert_eq!(decoded.commit_seq, batch.commit_seq);
    assert_eq!(decoded.commit_unix_ms, batch.commit_unix_ms);
    assert_eq!(decoded.ops, batch.ops);
}

#[test]
fn drop_collection_payload_roundtrip() {
    let batch = DurableBatch {
        commit_seq: CommitSeq::from_wire(19),
        commit_unix_ms: 1_700_000_000_123,
        ops: vec![WalOp::DropCollection {
            tenant: TenantId(42),
            col: CatalogColId(7),
        }],
        applied_bytes: 0,
    };
    let encoded = encode_batch_payload(&batch).unwrap();
    // 20-Byte-Kopf + 13-Byte-DropCollection (Tag 0x08 + u64le + u32le)
    assert_eq!(encoded.len(), 20 + 13);
    assert_eq!(encoded.get(20).copied(), Some(0x08));
    let decoded = decode_batch_payload(&encoded, 0).unwrap();
    assert_eq!(decoded.commit_seq, batch.commit_seq);
    assert_eq!(decoded.commit_unix_ms, batch.commit_unix_ms);
    assert_eq!(decoded.ops, batch.ops);
}

/// `B-304` / `D-229`: WAL-Domänentrennung über Flag `0x03` (`Domain::Wal`),
/// Rückwärtskompatibilität für Bestands-WAL mit `0x01`, Ablehnung von `0x02` ohne `0x01`.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn wal_domain_key_separation_flag_0x03_legacy_0x01_and_invalid_0x02() {
    let dir = tempfile::tempdir().unwrap();
    let qdir = dir.path().join("wal.quarantine");
    let io = crate::io_seam::StoreEnv::system().io;
    let store_km = Arc::new(KeyManager::try_new("top-secret", b"salt-b304-domain").unwrap());
    let wal_km = derive_wal_key(&store_km).unwrap();
    let boot_random = [0x99u8; 8];

    // 1. Flag 0x03: verschlüsselt mit `Domain::Wal`.
    let seg_new = dir.path().join("wal_000001.wal");
    let hdr_new = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: MFW5_FLAG_ENCRYPTED | MFW5_FLAG_DERIVED_WAL_KEY,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 1,
    };
    assert_eq!(hdr_new.flags, 0x03);
    assert!(hdr_new.is_encrypted());
    assert!(hdr_new.uses_derived_wal_key());
    assert_eq!(Mfw5Header::decode(&hdr_new.encode()).unwrap(), hdr_new);

    let b1 = sample_batch(1, 1_000);
    let b2 = sample_batch(2, 1_005);
    let (f1, tag1) = encode_frame(
        &b1,
        FrameSite::after_confirmed(1, MFW5_HEADER_LEN as u64, &[0u8; 16]),
        &boot_random,
        0,
        Some(&wal_km),
    )
    .unwrap();
    let off2 = MFW5_HEADER_LEN as u64 + f1.len() as u64;
    let (f2, tag2) = encode_frame(
        &b2,
        FrameSite::after_confirmed(1, off2, &tag1),
        &boot_random,
        1,
        Some(&wal_km),
    )
    .unwrap();

    // Entschlüsselung mit rohem Store-DEK scheitert; mit `Domain::Wal` gelingt sie.
    assert!(matches!(
        inspect_frame_slice(
            &f1,
            hdr_new,
            MFW5_HEADER_LEN as u64,
            &[0u8; 16],
            Some(&store_km),
        ),
        FrameCheck::Damaged(_)
    ));
    assert!(matches!(
        inspect_frame_slice(
            &f1,
            hdr_new,
            MFW5_HEADER_LEN as u64,
            &[0u8; 16],
            Some(&wal_km),
        ),
        FrameCheck::Valid { .. }
    ));

    {
        let mut f = std::fs::File::create(&seg_new).unwrap();
        f.write_all(&hdr_new.encode()).unwrap();
        f.write_all(&f1).unwrap();
        f.write_all(&f2).unwrap();
    }

    // Streaming-Replay und Readonly-Scan leiten `Domain::Wal` aus dem Store-DEK ab.
    let mut replayed = Vec::new();
    let (decoded_hdr, rep) = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg_new,
        &qdir,
        Some(&store_km),
        WalTailPolicy::Fail,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |b| {
            replayed.push(b);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(decoded_hdr, hdr_new);
    assert_eq!(replayed.len(), 2);
    assert_eq!(rep.last_tag, tag2);

    let mut scanned = 0u64;
    let scan_tag = scan_segment_readonly(&io, &seg_new, Some(&store_km), [0u8; 16], |_| {
        scanned += 1;
        Ok(true)
    })
    .unwrap();
    assert_eq!(scanned, 2);
    assert_eq!(scan_tag, tag2);

    // 2. Alt-WAL mit Flag 0x01 (roher Store-DEK) bleibt rückwärtskompatibel lesbar.
    let seg_old = dir.path().join("wal_000002.wal");
    let hdr_old = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: MFW5_FLAG_ENCRYPTED,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 2,
    };
    assert!(!hdr_old.uses_derived_wal_key());
    let (f_old, tag_old) = encode_frame(
        &b1,
        FrameSite::after_confirmed(2, MFW5_HEADER_LEN as u64, &[0u8; 16]),
        &boot_random,
        0,
        Some(&store_km),
    )
    .unwrap();
    {
        let mut f = std::fs::File::create(&seg_old).unwrap();
        f.write_all(&hdr_old.encode()).unwrap();
        f.write_all(&f_old).unwrap();
    }
    let mut old_replayed = Vec::new();
    let (_, old_rep) = replay_segment_streaming(
        &crate::io_seam::StoreEnv::system(),
        &seg_old,
        &qdir,
        Some(&store_km),
        WalTailPolicy::Fail,
        DurabilityMode::Synced,
        CommitSeq::from_wire(1),
        [0u8; 16],
        |b| {
            old_replayed.push(b);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(old_replayed.len(), 1);
    assert_eq!(old_rep.last_tag, tag_old);

    let mut old_scanned = 0u64;
    let old_scan_tag = scan_segment_readonly(&io, &seg_old, Some(&store_km), [0u8; 16], |_| {
        old_scanned += 1;
        Ok(true)
    })
    .unwrap();
    assert_eq!(old_scanned, 1);
    assert_eq!(old_scan_tag, tag_old);

    // 3. Flag 0x02 ohne 0x01 wird fail-closed abgelehnt.
    let bad_hdr = Mfw5Header {
        version: MFW5_FORMAT_VERSION,
        flags: MFW5_FLAG_DERIVED_WAL_KEY,
        first_seq: CommitSeq::from_wire(1),
        seg_id: 3,
    };
    let err = Mfw5Header::decode(&bad_hdr.encode()).unwrap_err();
    assert!(matches!(err, ContextraError::WalCorruption(..)), "{err:?}");
}
