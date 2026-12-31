//! Historie je Sammlung: Einstellung und Platzbedarf (`D-249`).

use super::LsmStorage;
use crate::manifest::{HistoryPolicy, ManifestEdit, MAX_HISTORY_COLLECTIONS};
use contextra_types::{CatalogColId, ContextraError, Result, TenantId};
use std::sync::Arc;

/// Platzbedarf der Historie einer Sammlung in den SSTables. Die MemTable zählt erst nach dem
/// Flush mit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryUsage {
    /// Überschriebene Fassungen, die noch auf der Platte liegen.
    pub superseded_versions: u64,
    /// Ihre Schlüssel und Werte in Bytes, ohne Verwaltungsanteil.
    pub superseded_bytes: u64,
    /// Unterhalb dieser Sequenz meldet ein historisches Lesen `SnapshotExpired`.
    pub history_floor: u64,
}

impl LsmStorage {
    /// Schaltet die Historie der Sammlung ein oder ändert sie (`Some`) bzw. beendet sie
    /// (`None`). `Ok` heißt dauerhaft.
    ///
    /// Eingeschaltet bleiben Fassungen, die ab jetzt überschrieben werden, für das Fenster und
    /// an Checkpoint-Pins lesbar, ohne Löschfrist. Ausgeschaltet gilt die Löschfrist wieder.
    /// Gelöschtes und Zurückgezogenes hält keine Einstellung.
    ///
    /// # Errors
    /// `InvalidInput` bei Werten außerhalb der Grenzen oder bei mehr als
    /// [`MAX_HISTORY_COLLECTIONS`] Sammlungen.
    pub async fn set_history(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        policy: Option<HistoryPolicy>,
    ) -> Result<()> {
        self.ensure_open()?;
        if let Some(policy) = &policy {
            policy.validate()?;
        }
        self.pipeline.ensure_unpoisoned()?;
        // Kein Flush mit der alten Regel überholt den Stand beim Einschalten.
        let _flush = Arc::clone(&self.flush_ctx.deps.flush_mutex)
            .lock_owned()
            .await;
        let state = self.manifest.state();
        let table = state.history();
        let id = (tenant, col);
        match (&policy, table.contains_key(&id)) {
            (None, false) => return Ok(()),
            (Some(_), false) if table.len() >= MAX_HISTORY_COLLECTIONS => {
                return Err(ContextraError::invalid_input(
                    "zu viele Sammlungen mit Historie",
                ));
            }
            _ => {}
        }
        let since = self.pipeline.visible_seq_u64();
        self.manifest
            .publish(ManifestEdit::default().history_setting(id, policy, since))
            .await
    }

    /// Einstellung der Sammlung; `None`, wenn sie keine Historie führt.
    #[must_use]
    pub fn history_policy(&self, tenant: TenantId, col: CatalogColId) -> Option<HistoryPolicy> {
        self.manifest
            .state()
            .history()
            .get(&(tenant, col))
            .map(|entry| entry.policy)
    }

    /// Misst den Platzbedarf; liest dafür alle SSTables mit begrenztem Speicher.
    ///
    /// # Errors
    /// Lesefehler einer SSTable.
    pub async fn history_usage(&self, tenant: TenantId, col: CatalogColId) -> Result<HistoryUsage> {
        self.ensure_open()?;
        let ssts = Arc::clone(&self.read_view.read()).sstables.clone();
        let history_floor = self
            .manifest
            .state()
            .history()
            .get(&(tenant, col))
            .map_or_else(|| self.manifest.history_floor(), |entry| entry.floor);
        let (superseded_versions, superseded_bytes) =
            crate::compaction::superseded_on_disk(&ssts, (tenant, col)).await?;
        Ok(HistoryUsage {
            superseded_versions,
            superseded_bytes,
            history_floor,
        })
    }
}
