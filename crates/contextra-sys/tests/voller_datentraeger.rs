//! `ENOSPC` gegen ein echtes, volles Dateisystem (`B-219`): ein `tmpfs` mit 64 KiB in eigenem
//! User- und Mount-Namensraum, also ohne root.
//!
//! Nicht jede Umgebung erlaubt unprivilegierte Namensräume (Ubuntu sperrt sie per `AppArmor`),
//! deshalb läuft der Test nur auf Anforderung:
//! `cargo test -p contextra-sys --test voller_datentraeger -- --ignored`
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use std::fs::OpenOptions;
use std::process::Command;

use contextra_sys::{
    fallocate_reserve, preallocate, pwrite_dsync_aligned, AlignedBuffer, KernelCapabilities,
    ProbeOutcome, IO_ALIGN,
};

const ZIEL: &str = "CONTEXTRA_SYS_VOLL_DIR";
/// Größe des `tmpfs`; [`ZU_VIEL`] passt sicher nicht hinein.
const GROESSE: &str = "size=64k";
const ZU_VIEL: usize = 32 * IO_ALIGN;

#[test]
#[ignore = "nur als Kindprozess im eigenen Mount-Namensraum"]
#[allow(clippy::disallowed_methods, reason = "Testschalter")]
fn auf_vollem_tmpfs() {
    let Some(dir) = std::env::var_os(ZIEL) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let neu = |name: &str| {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dir.join(name))
            .unwrap()
    };
    let enospc = Some(libc::ENOSPC);

    let fehler = fallocate_reserve(&neu("reserve"), 0, ZU_VIEL as u64).unwrap_err();
    assert_eq!(fehler.raw_os_error(), enospc);
    let fehler = preallocate(&neu("vorbelegt"), 0, ZU_VIEL as u64).unwrap_err();
    assert_eq!(fehler.raw_os_error(), enospc);

    // Ein Teil passt: Der kurze Schreibvorgang darf nicht als Erfolg gelten.
    let puffer = AlignedBuffer::new_zeroed(ZU_VIEL).unwrap();
    let datei = neu("schreiben");
    let fehler = pwrite_dsync_aligned(&datei, 0, &puffer).unwrap_err();
    assert_eq!(fehler.raw_os_error(), enospc);
    assert!(datei.metadata().unwrap().len() > 0);

    // Das Dateisystem ist jetzt voll: zurückhaltende Werte statt Abbruch, keine Reste.
    let caps = KernelCapabilities::probe(&dir).unwrap();
    assert_eq!(
        caps.outcome,
        ProbeOutcome::NoWritableSpace {
            errno: libc::ENOSPC
        }
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    // Der Beleg liegt außerhalb des Namensraums nicht vor, deshalb über die Ausgabe.
    println!("fertig");
}

#[test]
#[ignore = "braucht unprivilegierte User-Namensräume (unshare -rm)"]
fn volles_dateisystem_meldet_enospc() {
    let dir = tempfile::tempdir().unwrap();
    let kind = Command::new("unshare")
        .args(["-rm", "sh", "-c"])
        .arg(format!(
            "mount -t tmpfs -o {GROESSE} none \"$1\" && exec \"$0\" --exact auf_vollem_tmpfs --ignored --nocapture"
        ))
        .arg(std::env::current_exe().unwrap())
        .arg(dir.path())
        .env(ZIEL, dir.path())
        .output()
        .unwrap();
    let ausgabe = String::from_utf8_lossy(&kind.stdout);
    assert!(
        kind.status.success() && ausgabe.contains("fertig"),
        "{}\n{ausgabe}{}",
        kind.status,
        String::from_utf8_lossy(&kind.stderr)
    );
}
