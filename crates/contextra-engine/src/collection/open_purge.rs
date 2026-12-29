//! # Modul: collection::open_purge
//!
//! **Zweck:** Dauerhafter Vermerk, dass ein Bereinigungslauf geprüft, aber nicht belegt hat
//! (`B-786`). Die Suchmarken liegen nur im Speicher; ein späterer Lauf kann die Prüfung nicht
//! nachholen und darf deshalb nicht `Purged` melden.
//!
//! Der Vermerk gilt je Tenant, weil sich ein Rest keiner Collection zuordnen lässt. Er trägt
//! nur seinen Zeitpunkt, nichts über Gelöschtes, und verfällt wie die Löschbelege.

use bytes::Bytes;
use contextra_ports::{CommitRequest, StagedOp};
use contextra_types::{Result, TxId};

use super::CollectionHandle;

impl CollectionHandle {
    fn open_purge_key(&self) -> Bytes {
        Bytes::from(format!("purge-open:{}", self.tenant.as_u64()))
    }

    /// Hält fest, dass eine Bereinigung dieses Tenants unbelegt blieb.
    ///
    /// # Fehler
    /// Commit-Fehler; `Closed` nach dem Schließen.
    pub async fn record_open_purge(&self) -> Result<()> {
        self.ensure_open()?;
        let now_ms = self.storage.clock().now_unix_nanos() / 1_000_000;
        let op = StagedOp::KvPut {
            key: self.open_purge_key(),
            value: Bytes::copy_from_slice(&now_ms.to_le_bytes()),
        };
        let seq = self
            .storage
            .submit_commit(CommitRequest::SubmitBatch { ops: vec![op] })
            .await
            .into_result()?;
        self.wait_visible(seq).await
    }

    /// `true`, solange eine unbelegte Bereinigung jünger ist als die Aufbewahrungsfrist der
    /// Löschbelege. Ein nicht lesbarer Zeitpunkt gilt als offen.
    ///
    /// # Fehler
    /// Store-Fehler beim Lesen; `Closed` nach dem Schließen.
    pub async fn has_open_purge(&self) -> Result<bool> {
        self.ensure_open()?;
        let key = self.open_purge_key();
        let Some(raw) = self.storage.get_tracked(TxId::new(0), &key).await? else {
            return Ok(false);
        };
        let Some(retention) = self.erasure_config.receipt_retention else {
            return Ok(true);
        };
        let Ok(at) = <[u8; 8]>::try_from(raw.as_ref()) else {
            return Ok(true);
        };
        let now_ms = self.storage.clock().now_unix_nanos() / 1_000_000;
        let retention_ms = u64::try_from(retention.as_millis()).unwrap_or(u64::MAX);
        Ok(u64::from_le_bytes(at).saturating_add(retention_ms) > now_ms)
    }
}
