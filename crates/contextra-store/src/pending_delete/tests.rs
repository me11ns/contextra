use super::*;

#[test]
fn backoff_waechst_exponentiell_und_ist_gedeckelt() {
    assert_eq!(backoff_ms(0), 0);
    assert_eq!(backoff_ms(1), 100);
    assert_eq!(backoff_ms(2), 200);
    assert_eq!(backoff_ms(4), 800);
    assert_eq!(backoff_ms(100), 60_000);
    assert_eq!(backoff_ms(u32::MAX), 60_000);
}

fn crash_vfs(seed: u64) -> contextra_testkit::crash_vfs::CrashVfs {
    use contextra_ports::Vfs;
    use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs};

    let vfs = CrashVfs::new(CrashSeed(seed));
    for d in ["/d", "/d/data", "/e"] {
        vfs.create_dir_all(Path::new(d)).unwrap();
    }
    vfs.sync_dir(Path::new("/")).unwrap();
    vfs.write_atomic(Path::new("/d/data/a.sst"), b"x").unwrap();
    vfs
}

async fn open_on(vfs: &contextra_testkit::crash_vfs::CrashVfs, retry_limit: u32) -> PendingDelete {
    let io = StoreIo::new(Arc::new(vfs.clone()));
    PendingDelete::open(io, Path::new("/e"), PathBuf::from("/d/data"), retry_limit)
        .await
        .unwrap()
}

/// Jedes `sync_dir` unter dem Datenverzeichnis scheitert, ein Eintrag bleibt offen.
async fn fail_removal(vfs: &contextra_testkit::crash_vfs::CrashVfs, pdl: &PendingDelete) {
    vfs.fail_sync(
        Path::new("/d/data"),
        0,
        contextra_testkit::crash_vfs::ErrKind::Io,
    );
    let _ = pdl
        .remove_after_commit(&[PathBuf::from("/d/data/a.sst")])
        .await;
    assert!(
        pdl.has_outstanding().await.unwrap(),
        "Eintrag muss offen bleiben"
    );
}

fn spawn_worker(pdl: &PendingDelete) -> std::thread::JoinHandle<Result<(), ErasureError>> {
    let worker = pdl.clone();
    std::thread::spawn(move || worker.run_worker())
}

async fn join_worker(worker: std::thread::JoinHandle<Result<(), ErasureError>>) {
    let join = tokio::task::spawn_blocking(move || worker.join());
    tokio::time::timeout(std::time::Duration::from_secs(5), join)
        .await
        .expect("Arbeiter endet nicht: Stoppsignal verloren")
        .unwrap()
        .expect("Arbeiter abgestürzt")
        .unwrap();
}

/// `B-556`: Ein Stopp vor dem ersten Warten beendet den Arbeiter ohne Tokio-Runtime.
#[test]
fn stopp_vor_dem_ersten_warten_ohne_runtime() {
    let vfs = crash_vfs(556);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let pdl = rt.block_on(open_on(&vfs, 4));
    drop(rt);
    pdl.signal().stop().unwrap();
    pdl.run_worker().unwrap();
}

/// `B-55c`: Mehrere Fehlversuche in Folge laufen mit wachsendem Abstand und enden am Limit.
#[tokio::test]
async fn retry_until_drained_wartet_backoff_ab_und_stoppt_am_limit() {
    let vfs = crash_vfs(55);
    let pdl = open_on(&vfs, 4).await;
    let start = tokio::time::Instant::now();
    fail_removal(&vfs, &pdl).await;
    let worker = pdl.clone();
    let drained = blocking(move || worker.retry_until_drained())
        .await
        .unwrap();
    assert!(!drained, "Limit erreicht, Liste nicht leer");
    assert!(pdl.has_outstanding().await.unwrap());
    assert_eq!(pdl.with_state(|st| st.retries).unwrap(), 4);
    // Nach dem ersten Fehlversuch folgen 100, 200 und 400 ms.
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(600),
        "Backoff wurde nicht abgewartet: {:?}",
        start.elapsed()
    );
}

/// `B-55c`: Ein wartender Arbeiter wird nach einem gescheiterten Abbau geweckt.
#[tokio::test]
async fn b55c_worker_wakes_after_failed_remove_after_commit() {
    let vfs = crash_vfs(5503);
    let pdl = open_on(&vfs, 4).await;
    let worker = spawn_worker(&pdl);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    fail_removal(&vfs, &pdl).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let retries = pdl.with_state(|st| st.retries).unwrap();
    pdl.signal().stop().unwrap();
    join_worker(worker).await;
    assert!(retries >= 2, "Arbeiter nicht geweckt (retries={retries})");
}

#[test]
fn pending_paths_must_be_safe_and_store_relative() {
    assert!(PendingDelete::is_safe_relative(Path::new("sst-1.sst")));
    assert!(!PendingDelete::is_safe_relative(Path::new("../outside")));
    assert!(!PendingDelete::is_safe_relative(Path::new("/outside")));
    assert!(!PendingDelete::is_safe_relative(Path::new("")));
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn test_pending_delete_roundtrip_and_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let erasure_dir = dir.path().join("erasure");
    let io = crate::io_seam::StoreEnv::system().io;
    let pdl = PendingDelete::open(io.clone(), &erasure_dir, dir.path().to_path_buf(), 10)
        .await
        .unwrap();

    let f1 = dir.path().join("sst-1.sst");
    let f2 = dir.path().join("already-gone.sst");
    std::fs::write(&f1, b"abc").unwrap();

    let removed = pdl.remove_after_commit(&[f1.clone(), f2]).await.unwrap();
    assert_eq!(removed, 2);
    assert!(!f1.exists());
    assert!(!pdl.has_outstanding().await.unwrap());
}

#[test]
fn pending_decode_defekt_ist_strukturiert() {
    assert!(matches!(
        PendingDelete::decode(b"short"),
        Err(ErasureError::PendingListCorrupt(
            PendingListDefect::Truncated
        ))
    ));
    assert!(matches!(
        PendingDelete::decode(b"BADMAGIC01234567"),
        Err(ErasureError::PendingListCorrupt(
            PendingListDefect::BadMagic
        ))
    ));
    let mut bad_crc = vec![0u8; 16];
    bad_crc[..8].copy_from_slice(PDL_MAGIC);
    assert!(matches!(
        PendingDelete::decode(&bad_crc),
        Err(ErasureError::PendingListCorrupt(
            PendingListDefect::CrcMismatch
        ))
    ));
}

/// `B-55c`: Ein Stopp während des Backoffs beendet den Arbeiter sofort.
#[tokio::test]
async fn b55c_stop_during_backoff_never_loses_wakeup() {
    for round in 0..20u64 {
        let vfs = crash_vfs(55_000 + round);
        let pdl = open_on(&vfs, 8).await;
        fail_removal(&vfs, &pdl).await;
        let worker = spawn_worker(&pdl);
        tokio::task::yield_now().await;
        pdl.signal().stop().unwrap();
        join_worker(worker).await;
    }
}

/// Eine Lease ist kein Endzustand: Der Lauf wartet ihre Freigabe ab und löscht dann, ohne
/// sich in einer Dauerschleife selbst zu wecken.
#[tokio::test]
async fn lease_wird_abgewartet_statt_selbst_geweckt() {
    use contextra_ports::Vfs;
    use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs};

    let vfs = CrashVfs::new(CrashSeed(12));
    for d in ["/d", "/d/data", "/e"] {
        vfs.create_dir_all(Path::new(d)).unwrap();
    }
    vfs.sync_dir(Path::new("/")).unwrap();
    let file = PathBuf::from("/d/data/a.sst");
    vfs.write_atomic(&file, b"x").unwrap();
    let io = StoreIo::new(Arc::new(vfs.clone()));
    let pdl = PendingDelete::open(io, Path::new("/e"), PathBuf::from("/d/data"), 4)
        .await
        .unwrap();
    let lease = pdl.leases().acquire(vec![file.clone()]);
    assert_eq!(pdl.remove_after_commit(&[file]).await.unwrap(), 0);
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        drop(lease);
    };
    let worker = pdl.clone();
    let (drained, ()) = tokio::join!(blocking(move || worker.retry_until_drained()), release);
    assert!(
        drained.unwrap(),
        "nach der Freigabe muss die Liste leer sein"
    );
    assert!(!pdl.has_outstanding().await.unwrap());
}

/// `B-579` (`#A8`): Persistenter Hardlink-Zähler im `CTXPDL02`-Header überlebt Neustarts
/// und bleibt abwärtskompatibel zu `CTXPDL01` (`hardlinked = 0`).
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn b579_external_hardlink_ueberlebt_neustart() {
    // 1. Abwärtskompatibilität: v1-Format (`CTXPDL01`) dekodiert mit `hardlinked == 0`.
    let mut v1 = Vec::new();
    v1.extend_from_slice(PDL_MAGIC);
    v1.extend_from_slice(&1u32.to_le_bytes());
    let name = b"alt.sst";
    v1.extend_from_slice(&(name.len() as u16).to_le_bytes());
    v1.extend_from_slice(name);
    let crc = crc32fast::hash(&v1);
    v1.extend_from_slice(&crc.to_le_bytes());
    let (v1_entries, v1_hardlinked) = PendingDelete::decode(&v1).unwrap();
    assert_eq!(v1_hardlinked, 0);
    assert!(v1_entries.contains("alt.sst"));

    // 2. v2-Format Roundtrip (`CTXPDL02`) inklusive abgeschnittener Prüfung.
    let encoded_v2 = PendingDelete::encode(&v1_entries, 5).unwrap();
    assert_eq!(&encoded_v2[..8], PDL_MAGIC_V2);
    let (v2_entries, v2_hardlinked) = PendingDelete::decode(&encoded_v2).unwrap();
    assert_eq!(v2_entries, v1_entries);
    assert_eq!(v2_hardlinked, 5);

    let mut short_v2 = vec![0u8; 16];
    short_v2[..8].copy_from_slice(PDL_MAGIC_V2);
    assert!(matches!(
        PendingDelete::decode(&short_v2),
        Err(ErasureError::PendingListCorrupt(
            PendingListDefect::Truncated
        ))
    ));

    // 3. Echter Neustart nach `record_external_hardlink` und nach Entfernen einer Datei mit Hardlink.
    let dir = tempfile::tempdir().unwrap();
    let erasure_dir = dir.path().join("erasure");
    let io = crate::io_seam::StoreEnv::system().io;

    {
        let pdl = PendingDelete::open(io.clone(), &erasure_dir, dir.path().to_path_buf(), 10)
            .await
            .unwrap();
        assert_eq!(pdl.hardlinked_removals(), 0);
        pdl.record_external_hardlink_blocking(2).unwrap();
        assert_eq!(pdl.hardlinked_removals(), 2);

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let target = dir.path().join("linked.sst");
            std::fs::write(&target, b"daten").unwrap();
            std::fs::hard_link(&target, outside.path().join("copy.sst")).unwrap();
            let removed = pdl.remove_after_commit(&[target]).await.unwrap();
            assert_eq!(removed, 1);
            assert_eq!(pdl.hardlinked_removals(), 3);
        }
    }

    // Neustart: `PendingDelete::open` muss den Zähler aus `pending-delete.list` wiederherstellen.
    let reopened = PendingDelete::open(io, &erasure_dir, dir.path().to_path_buf(), 10)
        .await
        .unwrap();
    #[cfg(unix)]
    assert_eq!(reopened.hardlinked_removals(), 3);
    #[cfg(not(unix))]
    assert_eq!(reopened.hardlinked_removals(), 2);
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[tokio::test]
async fn acknowledge_external_hardlinks_subtrahiert_und_persistiert() {
    let dir = tempfile::tempdir().unwrap();
    let erasure_dir = dir.path().join("erasure");
    let io = crate::io_seam::StoreEnv::system().io;

    {
        let pdl = PendingDelete::open(io.clone(), &erasure_dir, dir.path().to_path_buf(), 10)
            .await
            .unwrap();
        pdl.record_external_hardlink_blocking(3).unwrap();
        assert_eq!(pdl.hardlinked_removals(), 3);
        // Teilweise Bestätigung (simuliert gleichzeitigen neuen Fund zwischen Lesen und Reset).
        pdl.acknowledge_external_hardlinks(2).await.unwrap();
        assert_eq!(pdl.hardlinked_removals(), 1);
    }

    let reopened = PendingDelete::open(io, &erasure_dir, dir.path().to_path_buf(), 10)
        .await
        .unwrap();
    assert_eq!(reopened.hardlinked_removals(), 1);
    reopened.acknowledge_external_hardlinks(5).await.unwrap();
    assert_eq!(reopened.hardlinked_removals(), 0);
}
