//! Fehlerfälle gegen den echten Kernel: `ENOSPC`, `EIO` und die Sperre über Prozessgrenzen.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::{Command, Stdio};
use std::time::Duration;

use contextra_sys::{DirLock, Error};

/// `/dev/full` lehnt jedes Schreiben mit `ENOSPC` ab: Der Fehlercode muss ankommen.
#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(miri, ignore = "braucht /dev/full")]
fn volle_platte_wird_mit_enospc_gemeldet() {
    let mut voll = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let fehler = contextra_sys::write_all_durable(&mut voll, b"daten").unwrap_err();
    assert_eq!(fehler.raw_os_error(), Some(libc::ENOSPC));
}

/// Adresse 0 ist in `/proc/self/mem` nie abgebildet: Der Kernel antwortet mit `EIO`.
#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(miri, ignore = "braucht procfs")]
fn lesefehler_des_kernels_wird_mit_eio_gemeldet() {
    let speicher = std::fs::File::open("/proc/self/mem").unwrap();
    let mut puffer = contextra_sys::AlignedBuffer::new_zeroed(contextra_sys::IO_ALIGN).unwrap();
    let fehler = contextra_sys::pread_aligned(&speicher, 0, &mut puffer).unwrap_err();
    assert_eq!(fehler.raw_os_error(), Some(libc::EIO));
}

const HALTER: &str = "CONTEXTRA_SYS_SPERRHALTER";
const BEREIT: &str = "bereit";

/// Kindprozess zu [`sperre_eines_getoeteten_prozesses_wird_frei`]; ohne Variable tut er nichts.
#[test]
#[ignore = "nur als Kindprozess"]
#[allow(clippy::disallowed_methods, reason = "Testschalter")]
fn sperrhalter() {
    let Some(dir) = std::env::var_os(HALTER) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let _sperre = DirLock::try_acquire(&dir).unwrap();
    std::fs::write(dir.join(BEREIT), b"").unwrap();
    // Der Elternprozess tötet lange vorher; die Schranke verhindert nur verwaiste Prozesse.
    std::thread::sleep(Duration::from_secs(60));
}

/// `DirLock` gibt allein durch Schließen des Handles frei, also auch ohne `Drop` (`SIGKILL`).
#[test]
#[cfg_attr(miri, ignore = "startet Prozesse")]
fn sperre_eines_getoeteten_prozesses_wird_frei() {
    let dir = tempfile::tempdir().unwrap();
    let mut kind = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sperrhalter", "--ignored"])
        .env(HALTER, dir.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut versuche = 0;
    while !dir.path().join(BEREIT).exists() {
        assert!(kind.try_wait().unwrap().is_none(), "Kind endete vorzeitig");
        versuche += 1;
        assert!(versuche < 3_000, "Kind meldet sich nicht");
        std::thread::sleep(Duration::from_millis(10));
    }
    let belegt = DirLock::try_acquire(dir.path()).unwrap_err();
    assert!(matches!(belegt, Error::AlreadyLocked { .. }), "{belegt:?}");

    kind.kill().unwrap();
    kind.wait().unwrap();
    DirLock::try_acquire(dir.path()).unwrap();
}
