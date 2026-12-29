//! # Modul: collection::vermerk
//!
//! **Zweck:** Was die Löschwege eines Handles vor der Ausführung in die Löschliste schreiben
//! (`B-782`, `D-193`).

use contextra_store::erasure::loeschliste::Loeschung;
use contextra_types::{ChunkSlot, DocKey, GenerationId, Result};

use super::{CollectionHandle, ExpectedVersion};
use crate::erasure::loeschliste::{col_hash, dok_hash};

impl CollectionHandle {
    /// Vermerkt ein `delete`, aber nur, wenn es auch ausgeführt wird. Der Aufrufer hält die
    /// Dokumentsperre, Fassung und Hold ändern sich also nicht.
    pub(super) async fn vermerke_ausblenden(
        &self,
        doc_key: &DocKey,
        expected_version: ExpectedVersion,
    ) -> Result<Option<u64>> {
        if self.erasure.liste.get().is_none() {
            return Ok(None);
        }
        let Some(manifest) = self.read_existing_manifest_under_pin(doc_key).await? else {
            return Ok(None);
        };
        if matches!(expected_version, ExpectedVersion::Exactly(v) if v.get() != manifest.version)
            || self
                .is_held_or_restricted(self.tenant, self.col, doc_key)
                .await?
        {
            return Ok(None);
        }
        self.vermerke_dokumente(std::slice::from_ref(doc_key), false)
            .await
    }

    pub(super) async fn vermerke_slots(
        &self,
        gen: GenerationId,
        slots: &[ChunkSlot],
    ) -> Result<Option<u64>> {
        if self.erasure.liste.get().is_none() {
            return Ok(None);
        }
        let was = Loeschung::Slots {
            col: col_hash(&self.install_key, &self.name)?,
            gen: gen.0,
            slots: slots.iter().map(|s| s.0).collect(),
        };
        self.erasure
            .vermerken(&self.storage, self.tenant, was)
            .await
    }

    /// Vermerkt die Löschung von `docs` in der Löschliste (`B-782`). `behalte`: Ableitungen
    /// bleiben und verlieren den Verweis.
    pub(super) async fn vermerke_dokumente(
        &self,
        docs: &[DocKey],
        behalte: bool,
    ) -> Result<Option<u64>> {
        if docs.is_empty() || self.erasure.liste.get().is_none() {
            return Ok(None);
        }
        let dokumente = docs
            .iter()
            .map(|d| dok_hash(&self.install_key, d))
            .collect::<Result<_>>()?;
        let was = Loeschung::Dokumente {
            col: col_hash(&self.install_key, &self.name)?,
            behalte,
            dokumente,
        };
        self.erasure
            .vermerken(&self.storage, self.tenant, was)
            .await
    }

    /// Quellen-URI eines noch lebenden Dokuments; `None`, wenn nichts mehr lesbar ist.
    pub(crate) async fn stored_source_uri_live(&self, doc_key: &DocKey) -> Result<Option<String>> {
        Ok(self
            .read_existing_manifest_under_pin(doc_key)
            .await?
            .map(|m| self.without_retired(m))
            .filter(|m| !m.chunk_slots.is_empty())
            .map(|m| m.source.uri))
    }

    /// Hält Setzen oder Aufheben in der Löschliste fest, damit es nach einer Rücksicherung
    /// ebenso gilt (`B-782`).
    pub(super) async fn vermerke_hold(
        &self,
        doc_key: &DocKey,
        hold_id: &str,
        gesetzt: bool,
    ) -> Result<()> {
        if self.erasure.liste.get().is_none() {
            return Ok(());
        }
        let col = col_hash(&self.install_key, &self.name)?;
        let dokument = dok_hash(&self.install_key, doc_key)?;
        let hold_id = hold_id.to_string();
        let was = if gesetzt {
            Loeschung::Halten {
                col,
                dokument,
                hold_id,
            }
        } else {
            Loeschung::Freigeben {
                col,
                dokument,
                hold_id,
            }
        };
        let nr = self
            .erasure
            .vermerken(&self.storage, self.tenant, was)
            .await?;
        self.erasure.bestaetigen(nr).await
    }
}
