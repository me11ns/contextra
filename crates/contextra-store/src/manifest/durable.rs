//! Dauerhaftes Anlegen neuer Dateien mit Digest und Beleg (`INV-PUB-1`).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contextra_ports::{Vfs, VfsFile, VfsOpenOptions};
use contextra_types::{ContextraError, PoisonCauseKind};

use super::v3::is_no_space;

/// Fehler beim Anlegen einer Datei samt Folge für den Store.
///
/// `poison == None` heißt: Das Ziel ist unberührt, ein neuer Versuch mit einer neuen Datei ist
/// erlaubt (volle Platte). Sonst ist der Zustand des Datenträgers unbekannt; der Aufrufer
/// vergiftet den Store, statt zu wiederholen.
#[derive(Debug)]
pub(crate) struct DurableWriteError {
    pub(crate) error: ContextraError,
    pub(crate) poison: Option<PoisonCauseKind>,
}

impl DurableWriteError {
    fn untouched(error: ContextraError) -> Self {
        Self {
            error,
            poison: None,
        }
    }

    fn poisoned(error: ContextraError, cause: PoisonCauseKind) -> Self {
        Self {
            error,
            poison: Some(cause),
        }
    }

    /// Fehler vor dem `rename`: Fehlender Platz betrifft nur die Temp-Datei, die verworfen wird.
    fn before_rename(error: std::io::Error, cause: PoisonCauseKind) -> Self {
        let error = ContextraError::Io(error);
        if is_no_space(&error) {
            Self::untouched(error)
        } else {
            Self::poisoned(error, cause)
        }
    }
}

/// Schreibt eine neue Datei und bildet dabei ihren Digest.
///
/// Der Digest entsteht aus den Bytes, die an das Dateisystem gehen. Läse man die Datei dafür
/// zurück, bestätigte er auch, was die Platte falsch gespeichert hat.
pub(crate) struct DurableFileWriter {
    vfs: Arc<dyn Vfs>,
    final_path: PathBuf,
    /// `None` nach dem `rename`: Dann gibt es keine Temp-Datei mehr, die `Drop` entfernen dürfte.
    tmp: Option<PathBuf>,
    file: Option<Box<dyn VfsFile>>,
    len: u64,
    hasher: blake3::Hasher,
}

impl DurableFileWriter {
    pub(crate) fn create(
        vfs: Arc<dyn Vfs>,
        final_path: &Path,
    ) -> std::result::Result<Self, DurableWriteError> {
        Self::create_at(vfs, final_path, crate::io_seam::temp_path_for(final_path))
    }

    /// Wie [`Self::create`] mit vorgegebenem Temp-Namen: Das Löschjournal vermerkt ihn, bevor
    /// die Datei entsteht (`B-571`).
    pub(crate) fn create_at(
        vfs: Arc<dyn Vfs>,
        final_path: &Path,
        tmp: PathBuf,
    ) -> std::result::Result<Self, DurableWriteError> {
        let options = VfsOpenOptions {
            write: true,
            create_new: true,
            ..VfsOpenOptions::default()
        };
        let file = vfs
            .open(&tmp, &options)
            .map_err(DurableWriteError::untouched)?;
        Ok(Self {
            vfs,
            final_path: final_path.to_path_buf(),
            tmp: Some(tmp),
            file: Some(file),
            len: 0,
            hasher: blake3::Hasher::new(),
        })
    }

    /// Hängt `data` an. Nach einem Fehler ist der Schreiber verbraucht: Ein `fsync` darauf
    /// könnte Erfolg für Bytes melden, die der Kern schon verworfen hat.
    pub(crate) fn write(&mut self, data: &[u8]) -> std::result::Result<(), DurableWriteError> {
        let Some(file) = self.file.take() else {
            return Err(Self::spent());
        };
        let mut rest = data;
        let mut offset = self.len;
        while !rest.is_empty() {
            let written = match file.write_at_dontcache(rest, offset) {
                Ok(0) => Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "write_at wrote 0 bytes",
                )),
                other => other,
            }
            .map_err(|error| {
                DurableWriteError::before_rename(error, PoisonCauseKind::WriteFailed)
            })?;
            rest = rest.get(written..).unwrap_or_default();
            offset = offset.saturating_add(written as u64);
        }
        self.hasher.update(data);
        self.len = offset;
        self.file = Some(file);
        Ok(())
    }

    fn spent() -> DurableWriteError {
        let cause = PoisonCauseKind::WriteFailed;
        DurableWriteError::poisoned(ContextraError::Poisoned { cause }, cause)
    }

    /// `fsync`, `rename`, `sync_dir`, jeweils genau einmal.
    pub(crate) fn seal(mut self) -> std::result::Result<DurableFileWitness, DurableWriteError> {
        let (Some(file), Some(tmp)) = (self.file.take(), self.tmp.clone()) else {
            return Err(Self::spent());
        };
        crate::io_seam::sync_written(file.as_ref(), true).map_err(|error| {
            DurableWriteError::before_rename(error, PoisonCauseKind::FsyncFailed)
        })?;
        // Erst danach liest jemand die Datei über `O_DIRECT`; gemischt mit gepufferten Seiten
        // wäre das undefiniert.
        if let Err(error) = file.advise_dontneed(0, self.len) {
            tracing::debug!(%error, "fadvise(dontneed) nach dem Versiegeln gescheitert");
        }
        // Windows benennt keine offene Datei um.
        drop(file);
        self.vfs
            .rename(&tmp, &self.final_path)
            .map_err(|error| DurableWriteError::poisoned(error, PoisonCauseKind::WriteFailed))?;
        self.tmp = None;
        self.vfs
            .sync_dir(crate::io_seam::parent_dir(&self.final_path))
            .map_err(|error| {
                DurableWriteError::poisoned(
                    crate::io_seam::wrap_replaced_sync_open(&self.final_path, error),
                    PoisonCauseKind::FsyncFailed,
                )
            })?;
        Ok(DurableFileWitness {
            path: std::mem::take(&mut self.final_path),
            len: self.len,
            digest: *self.hasher.finalize().as_bytes(),
        })
    }
}

impl Drop for DurableFileWriter {
    fn drop(&mut self) {
        self.file = None;
        if let Some(tmp) = &self.tmp {
            if let Err(error) = self.vfs.remove_file(tmp) {
                tracing::debug!(%error, "Temp-Datei bleibt bis zum nächsten Öffnen liegen");
            }
        }
    }
}

/// Beleg, dass Inhalt und Name einer Datei dauerhaft sind (`INV-PUB-1`).
///
/// Entsteht nur in [`DurableFileWriter::seal`]. Kein `Clone`: Ein Beleg veröffentlicht eine
/// Datei genau einmal.
#[derive(Debug)]
#[must_use = "ohne Veröffentlichung im MANIFEST gilt die Datei als Waise"]
pub(crate) struct DurableFileWitness {
    pub(super) path: PathBuf,
    pub(super) len: u64,
    pub(super) digest: [u8; 32],
}
