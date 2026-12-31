//! Kurze Schreibvorgänge des Kernels, erzwungen über `RLIMIT_FSIZE`.
//!
//! Das Limit gilt je Prozess, deshalb läuft die Prüfung in einem Kindprozess. `sh` setzt es und
//! ignoriert `SIGXFSZ` (wird über `exec` vererbt), so braucht der Test kein `unsafe`.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use std::fs::OpenOptions;
use std::io::IoSlice;
use std::process::Command;

use contextra_sys::{fallocate_reserve, pwritev2_dsync, write_all_durable};

const ZIEL: &str = "CONTEXTRA_SYS_FSIZE_DIR";
/// Größer als das Limit in jeder Zählweise von `ulimit -f` (512 oder 1024 Bytes je Block).
const LAENGE: usize = 64 * 1024;

#[test]
#[ignore = "nur als Kindprozess unter RLIMIT_FSIZE"]
#[allow(clippy::disallowed_methods, reason = "Testschalter")]
fn unter_dem_limit() {
    let Some(dir) = std::env::var_os(ZIEL) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let daten = vec![0x5Au8; LAENGE];
    let neu = |name: &str| {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dir.join(name))
            .unwrap()
    };

    // `write_all` setzt nach dem kurzen Schreiben fort und meldet den Folgefehler.
    let mut datei = neu("write_all");
    let fehler = write_all_durable(&mut datei, &daten).unwrap_err();
    assert_eq!(fehler.raw_os_error(), Some(libc::EFBIG));
    let geschrieben = datei.metadata().unwrap().len();
    assert!(
        geschrieben > 0 && geschrieben < LAENGE as u64,
        "{geschrieben}"
    );

    // `pwritev2_dsync` setzt nicht fort: Die kurze Länge muss beim Aufrufer ankommen.
    let datei = neu("pwritev2");
    let n = pwritev2_dsync(&datei, &[IoSlice::new(&daten)], 0).unwrap();
    assert_eq!(n as u64, geschrieben);
    let fehler = pwritev2_dsync(&datei, &[IoSlice::new(&daten)], n as u64).unwrap_err();
    assert_eq!(fehler.raw_os_error(), Some(libc::EFBIG));

    // Eine nicht gewährte Reserve darf nicht als Erfolg gelten.
    let fehler = fallocate_reserve(&neu("reserve"), 0, LAENGE as u64).unwrap_err();
    assert_eq!(fehler.raw_os_error(), Some(libc::EFBIG));
    std::fs::write(dir.join("fertig"), b"").unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "startet Prozesse")]
fn kurze_schreibvorgaenge_werden_nicht_als_erfolg_gemeldet() {
    let dir = tempfile::tempdir().unwrap();
    // Die Ausgabe über Pipes abholen: Erbte das Kind eine Logdatei, träfe das Limit schon
    // seine eigenen Meldungen.
    let kind = Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 8; exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "unter_dem_limit", "--ignored"])
        .env(ZIEL, dir.path())
        .output()
        .unwrap();
    assert!(
        kind.status.success(),
        "{}\n{}{}",
        kind.status,
        String::from_utf8_lossy(&kind.stdout),
        String::from_utf8_lossy(&kind.stderr)
    );
    // Ein umbenannter Kindtest liefe ins Leere und endete trotzdem erfolgreich.
    assert!(dir.path().join("fertig").exists());
}
