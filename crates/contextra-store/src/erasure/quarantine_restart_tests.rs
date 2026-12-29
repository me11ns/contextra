use super::*;
use contextra_testkit::ManualClock;

/// Die Frist überlebt den Neustart (Zeitdatei): 90 s vorher plus 20 s nachher reichen.
/// Früher begann sie neu, womit häufige Neustarts die Löschung beliebig verschoben.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn neustart_erhaelt_quarantaene_frist() {
    let (dir, f, io) = quarantine_fixture();
    let retention = std::time::Duration::from_secs(100);
    let clock = ManualClock::new(1_000_000_000_000);

    let seen = parking_lot::Mutex::new(BTreeMap::new());
    scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
    clock.advance(std::time::Duration::from_secs(90));
    let seen = parking_lot::Mutex::new(BTreeMap::new());
    scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
    assert!(f.exists(), "vor Fristende darf nichts fallen");
    clock.advance(std::time::Duration::from_secs(20));
    let seen = parking_lot::Mutex::new(BTreeMap::new());
    scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
    assert!(!f.exists(), "Neustart darf die Frist nicht verlängern");
}

fn quarantine_fixture() -> (tempfile::TempDir, PathBuf, crate::io_seam::StoreIo) {
    let dir = tempfile::tempdir().unwrap();
    let q = dir.path().join("quarantine");
    std::fs::create_dir_all(&q).unwrap();
    let f = q.join("seg-1.quar");
    std::fs::write(&f, b"x").unwrap();
    (dir, f, crate::io_seam::StoreEnv::system().io)
}

/// Ein Lauf eines frischen Prozesses (leere Map, monotone Uhr ab 0).
fn run_process(io: &crate::io_seam::StoreIo, dir: &Path, wall: u64) -> usize {
    let clock = SprungUhr {
        wall: wall.into(),
        mono: 0.into(),
    };
    let seen = parking_lot::Mutex::new(BTreeMap::new());
    scan_and_prune_quarantine(
        io,
        dir,
        std::time::Duration::from_nanos(100),
        &clock,
        &seen,
        None,
    )
    .unwrap()
    .len()
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn zehn_neustarts_verlaengern_die_frist_nicht() {
    let (dir, f, io) = quarantine_fixture();
    for n in 0..10u64 {
        assert_eq!(run_process(&io, dir.path(), 1_000 + n * 11), 1, "Lauf {n}");
    }
    assert_eq!(run_process(&io, dir.path(), 1_000 + 10 * 11), 0);
    assert!(!f.exists());
}

/// Rückwärts gestellte Wanduhr: das aufgelaufene Alter bleibt, weiter zählt es sofort.
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn wanduhr_ruecksprung_verlaengert_die_frist_nicht() {
    let (dir, f, io) = quarantine_fixture();
    run_process(&io, dir.path(), 1_000_000);
    run_process(&io, dir.path(), 1_000_060);
    assert_eq!(run_process(&io, dir.path(), 500), 1);
    assert_eq!(run_process(&io, dir.path(), 540), 0, "60 + 40 = Frist");
    assert!(!f.exists());
}

#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn fehlende_oder_defekte_zeitdatei_startet_neu() {
    let (dir, f, io) = quarantine_fixture();
    let ledger = dir.path().join(quarantine::LEDGER_FILE);
    run_process(&io, dir.path(), 1_000);
    std::fs::remove_file(&ledger).unwrap();
    assert_eq!(run_process(&io, dir.path(), 2_000), 1);
    let valid = std::fs::read(&ledger).unwrap();
    // Defekt: abgeschnitten (Absturz eines nicht atomaren Schreibers) und Müll.
    for broken in [valid[..valid.len() / 2].to_vec(), b"muell".to_vec()] {
        std::fs::write(&ledger, broken).unwrap();
        assert_eq!(run_process(&io, dir.path(), 3_000), 1);
        assert!(f.exists(), "defekte Zeitdatei darf nicht früher löschen");
    }
    assert_eq!(run_process(&io, dir.path(), 3_100), 0);
}

/// Absturz beim Schreiben der Zeitdatei: fail-closed, danach gilt ein vollständiger Stand.
#[cfg(feature = "fault-injection")]
#[test]
fn absturz_beim_schreiben_der_zeitdatei() {
    use contextra_ports::Vfs;
    use contextra_testkit::crash_vfs::{CrashPolicy, CrashSeed, CrashVfs, ErrKind};

    let vfs = CrashVfs::new(CrashSeed(91));
    let data_dir = Path::new("/store");
    vfs.create_dir_all(&data_dir.join("quarantine")).unwrap();
    vfs.sync_dir(Path::new("/")).unwrap();
    vfs.write_atomic(&data_dir.join("quarantine/seg-1.quar"), b"pii")
        .unwrap();
    let io = crate::io_seam::StoreIo::new(Arc::new(vfs.clone()));
    assert_eq!(run_process(&io, data_dir, 1_000), 1);
    vfs.fail_sync(data_dir, 0, ErrKind::Io);
    let clock = SprungUhr {
        wall: 1_050.into(),
        mono: 0.into(),
    };
    let seen = parking_lot::Mutex::new(BTreeMap::new());
    let retention = std::time::Duration::from_nanos(100);
    let res = scan_and_prune_quarantine(&io, data_dir, retention, &clock, &seen, None);
    assert!(matches!(res, Err(ErasureError::Io(_))), "{res:?}");
    // Neustart nach dem Absturz: `fail_sync` gilt für dieses Dateisystem dauerhaft.
    let vfs = vfs.restart(CrashPolicy::DropUnsynced);
    let io = crate::io_seam::StoreIo::new(Arc::new(vfs));
    assert_eq!(run_process(&io, data_dir, 1_060), 1);
    assert_eq!(run_process(&io, data_dir, 1_200), 0);
}

/// Uhr mit frei stellbarer Wanduhr und eigener monotoner Zeit.
struct SprungUhr {
    wall: std::sync::atomic::AtomicU64,
    mono: std::sync::atomic::AtomicU64,
}

impl contextra_ports::Clock for SprungUhr {
    fn now_unix_nanos(&self) -> u64 {
        self.wall.load(Ordering::SeqCst)
    }
    fn monotonic_nanos(&self) -> u64 {
        self.mono.load(Ordering::SeqCst)
    }
}

/// Ohne Wanduhr-Fortschritt genügt die monotone Laufzeit; ein Sprung nach vorn lässt
/// die Frist ablaufen (gemeldet per Log).
#[cfg_attr(miri, ignore = "requires OS fsync")]
#[test]
fn quarantaene_frist_monoton_oder_wanduhr() {
    for (wall, mono) in [(1_000_000, 1_101), (u64::MAX / 2, 1_000)] {
        let (dir, f, io) = quarantine_fixture();
        let retention = std::time::Duration::from_nanos(100);
        let clock = SprungUhr {
            wall: 1_000_000.into(),
            mono: 1_000.into(),
        };
        let seen = parking_lot::Mutex::new(BTreeMap::new());
        scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
        assert!(f.exists());
        clock.wall.store(wall, Ordering::SeqCst);
        clock.mono.store(mono, Ordering::SeqCst);
        scan_and_prune_quarantine(&io, dir.path(), retention, &clock, &seen, None).unwrap();
        assert!(!f.exists(), "wall={wall} mono={mono}");
    }
}

/// Die Stufe ist auswertbar, und kein Pfad gelangt in den Fehler.
#[cfg(feature = "fault-injection")]
fn assert_quarantine_sync_dir(err: &ErasureError) {
    assert!(
        matches!(
            err,
            ErasureError::IoStage {
                stage: contextra_types::ErasureIoStage::QuarantineSyncDir,
                ..
            }
        ),
        "unerwartet: {err:?}"
    );
    assert!(!format!("{err} {err:?}").contains("store"), "Pfad: {err:?}");
}

/// `B-55c`: Schlägt `sync_dir` nach dem Entfernen abgelaufener Quarantäne-Dateien fehl,
/// muss `scan_and_prune_quarantine` fail-closed die Stufe `QuarantineSyncDir` melden.
#[cfg(feature = "fault-injection")]
#[test]
fn scan_and_prune_quarantine_sync_dir_fehler_ist_fail_closed() {
    use contextra_ports::Vfs;
    use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs, ErrKind};

    let vfs = CrashVfs::new(CrashSeed(55));
    let data_dir = Path::new("/store");
    let q_dir = data_dir.join("quarantine");
    vfs.create_dir_all(&q_dir).unwrap();
    vfs.sync_dir(Path::new("/")).unwrap();
    vfs.write_atomic(&q_dir.join("seg-1.quar"), b"pii").unwrap();
    vfs.fail_sync(&q_dir, 0, ErrKind::Io);

    let io = crate::io_seam::StoreIo::new(Arc::new(vfs));
    let clock = ManualClock::new(1_000_000_000_000);
    let seen = parking_lot::Mutex::new(BTreeMap::new());
    let err = scan_and_prune_quarantine(
        &io,
        data_dir,
        std::time::Duration::ZERO,
        &clock,
        &seen,
        None,
    )
    .expect_err("sync_dir-Fehler muss fail-closed gemeldet werden");
    assert_quarantine_sync_dir(&err);
}

/// `B-55c`: Schlägt `sync_dir` in `discard_quarantine` fehl, meldet der Aufruf dieselbe Stufe.
#[cfg(feature = "fault-injection")]
#[tokio::test]
async fn discard_quarantine_sync_dir_fehler_ist_fail_closed() {
    use contextra_ports::Vfs;
    use contextra_testkit::crash_vfs::{CrashSeed, CrashVfs, ErrKind};

    let vfs = CrashVfs::new(CrashSeed(55));
    let data_dir = Path::new("/store");
    let q_dir = data_dir.join("quarantine");
    vfs.create_dir_all(&q_dir).unwrap();
    vfs.sync_dir(Path::new("/")).unwrap();
    vfs.write_atomic(&q_dir.join("seg-2.quar"), b"pii").unwrap();
    vfs.fail_sync(&q_dir, 0, ErrKind::Io);

    let io = crate::io_seam::StoreIo::new(Arc::new(vfs));
    let err = discard_quarantine_in_io(
        &io,
        data_dir,
        &parking_lot::Mutex::new(BTreeMap::new()),
        None,
    )
    .expect_err("sync_dir-Fehler muss fail-closed gemeldet werden");
    assert_quarantine_sync_dir(&err);
}
