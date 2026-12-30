//! Rechte eines Dokuments ändern, ohne seinen Inhalt zu kennen (`B-1204`).

use std::collections::BTreeSet;

use contextra_ports::CommitRequest;
use contextra_types::{ContextraError, DocKey, Result};

use super::CollectionHandle;
use crate::commit::prepare::prepare_relabel;
use crate::commit::{map_commit_outcome, WriteOutcome, MAX_ACL_LABELS};

impl CollectionHandle {
    /// Ersetzt die ACL-Labels eines lebenden Dokuments; `Ok(false)`, wenn sie schon gelten.
    ///
    /// Schreibt nur das Manifest. Ein Entzug braucht so weder die Quelle noch den
    /// Embedding-Provider und kann nicht an ihnen scheitern.
    ///
    /// # Fehler
    /// `NotFound`, wenn es kein Dokument gibt, `InvalidInput` bei mehr als
    /// [`MAX_ACL_LABELS`] oder leeren Labels, sonst wie ein Schreibvorgang.
    pub async fn set_acl_labels(&self, doc_key: &DocKey, labels: BTreeSet<String>) -> Result<bool> {
        if labels.len() > MAX_ACL_LABELS || labels.iter().any(|l| l.trim().is_empty()) {
            return Err(ContextraError::InvalidInput(
                format!("höchstens {MAX_ACL_LABELS} nichtleere ACL-Labels").into(),
            ));
        }
        // Exklusiv wie `delete`: Gelesenes Manifest und Commit gehören zusammen.
        let _doc = self
            .doc_locks
            .purge_many(self.tenant, self.col, [doc_key])
            .await;
        let seal = self.storage.seals_documents();
        if seal {
            self.storage
                .ensure_document_keys(self.tenant, self.col, std::slice::from_ref(doc_key))
                .await?;
        }
        let Some(existing) = self
            .read_existing_manifest_under_pin(doc_key)
            .await?
            .map(|m| self.without_retired(m))
        else {
            return Err(ContextraError::NotFound(format!("{doc_key:?}").into()));
        };
        if existing.acl_labels == labels {
            return Ok(false);
        }
        let next_version = existing.version.saturating_add(1);
        let (tenant, col, key) = (self.tenant, self.col, doc_key.clone());
        let (op, pending) = if seal {
            self.storage
                .with_document_crypto(move |crypto| {
                    prepare_relabel(Some(crypto), tenant, col, key, &existing, labels)
                })
                .await?
        } else {
            prepare_relabel(None, tenant, col, key, &existing, labels)?
        };
        let outcome = self
            .submit_with_sealed(CommitRequest::SubmitBatch { ops: vec![op] }, &pending)
            .await;
        if let WriteOutcome::Committed { seq, .. } = map_commit_outcome(outcome, next_version)? {
            self.wait_visible(seq).await?;
        }
        Ok(true)
    }
}
