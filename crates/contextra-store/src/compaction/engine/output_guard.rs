//! Aufräumen nicht veröffentlichter Verdichtungsausgaben.

use std::path::PathBuf;
use std::sync::Arc;

use contextra_ports::Vfs;
use contextra_types::Result;

/// Löscht eine noch nicht ins Manifest übernommene Ausgabedatei beim `drop`.
pub(crate) struct OutputGuard {
    vfs: Arc<dyn Vfs>,
    path: PathBuf,
    armed: bool,
}

impl OutputGuard {
    pub(crate) fn new(vfs: Arc<dyn Vfs>, path: PathBuf) -> Self {
        Self {
            vfs,
            path,
            armed: true,
        }
    }

    pub(crate) fn commit(&mut self) {
        self.armed = false;
    }

    /// Trägt die Ausgabedatei mit `edit` ins `MANIFEST` ein.
    ///
    /// Gelöscht wird die Datei danach nur, wenn das `MANIFEST` sie sicher nicht nennt.
    /// Vergiftet der Aufruf das `MANIFEST`, kann es auf der Platte schon die neue Fassung sein,
    /// der die Eingaben fehlen. Die Datei bleibt dann liegen; nennt das `MANIFEST` sie beim
    /// nächsten Öffnen nicht, entfernt die Recovery sie.
    pub(crate) async fn commit_via(
        &mut self,
        manifest: &crate::manifest::Manifest,
        edit: crate::manifest::ManifestEdit,
    ) -> Result<()> {
        let was_poisoned = manifest.poison_cause().is_some();
        // Vor dem `await` entschärft: Auch ein verworfenes Future darf nicht löschen.
        self.armed = false;
        let published = manifest.publish(edit).await;
        if published.is_err() && (was_poisoned || manifest.poison_cause().is_none()) {
            self.armed = true;
        }
        published
    }
}

impl Drop for OutputGuard {
    fn drop(&mut self) {
        if self.armed && !matches!(self.vfs.exists(&self.path), Ok(false)) {
            if let Err(error) = self.vfs.remove_file(&self.path) {
                tracing::warn!(path = ?self.path, error = %error, "Failed to clean up uncommitted compaction output");
            }
        }
    }
}
