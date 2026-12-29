//! Gestellte Wanduhr für das unveränderte Release-Binary (`L-4`, `R-11`): Eine kleine
//! `LD_PRELOAD`-Bibliothek (`uhr/uhr.c`) verschiebt `CLOCK_REALTIME`. Das Binary braucht dafür
//! weder ein Testfeature noch einen Schalter. Nur Linux mit dynamisch gebundener libc und `cc`.
//!
//! Wirkt die Bibliothek nicht, werden die Fristtests rot, nie grün: Jeder verlangt ein Ergebnis,
//! das nur mit verschobener Uhr eintritt.

use std::path::PathBuf;
use std::process::Command;

use crate::{ensure, Res};

/// Übersetzte Uhr; die Bibliothek lebt so lange wie der Wert.
pub struct Uhr {
    _dir: tempfile::TempDir,
    library: PathBuf,
}

impl Uhr {
    /// Übersetzt `uhr/uhr.c` mit `cc`.
    ///
    /// # Errors
    /// `cc` fehlt oder scheitert.
    pub fn bauen() -> Res<Self> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let library = dir.path().join("uhr.so");
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("uhr/uhr.c");
        let out = Command::new("cc")
            .args(["-shared", "-fPIC", "-O2", "-o"])
            .arg(&library)
            .arg(&source)
            .output()
            .map_err(|e| format!("cc nicht startbar: {e}"))?;
        ensure(
            out.status.success(),
            format!("cc: {}", String::from_utf8_lossy(&out.stderr)),
        )?;
        Ok(Self { _dir: dir, library })
    }

    /// Umgebung eines Prozesses, dessen Wanduhr um `offset_s` Sekunden verschoben ist.
    ///
    /// # Errors
    /// Der Bibliothekspfad ist kein UTF-8.
    pub fn env(&self, offset_s: i64) -> Res<[(&'static str, String); 2]> {
        let library = self
            .library
            .to_str()
            .ok_or_else(|| "Pfad der Uhr ist kein UTF-8".to_owned())?;
        Ok([
            ("LD_PRELOAD", library.to_owned()),
            ("CONTEXTRA_E2E_CLOCK_OFFSET_S", offset_s.to_string()),
        ])
    }
}
