//! # Modul: compliance
//!
//! **Zweck:** Legal Hold auf Quellenebene (`D-231`, `L-8`) über die Fassade.
//!
//! Wie [`store_id`](crate::store_id), [`drop_collection`](crate::drop_collection) und
//! [`erase_tenant`](crate::erase_tenant) ist [`compliance`] eine freie Funktion, weil
//! [`Contextra`] das Methodenlimit von `I-FAS-2` (20 öffentliche Methoden) bereits
//! vollständig ausschöpft.
//!
//! Alle Methoden lösen `source` mit derselben Logik wie [`erase`](crate::erase) auf
//! (Dateipfad, URI und selbst gewählter [`DocKey`](contextra_types::DocKey)), sodass
//! `set_hold`, `release_hold`, `hold_state` und `delete_source`/`erase_batch` dasselbe
//! Dokument treffen.

use contextra_engine::CollectionHandle;
use contextra_store::HoldState;
use contextra_types::{CollectionName, ContextraError, DocKey, Result};

use crate::{source_keys, Contextra};

/// Geborgtes Sub-Handle für Legal-Hold-Operationen auf einer [`Contextra`]-Instanz.
pub struct ComplianceHandle<'a> {
    db: &'a Contextra,
}

/// Liefert das Compliance-Sub-Handle für `db` (freie Funktion wegen `I-FAS-2`).
#[must_use]
pub fn compliance(db: &Contextra) -> ComplianceHandle<'_> {
    ComplianceHandle { db }
}

impl ComplianceHandle<'_> {
    /// Collection und Schlüssel der Quelle; `hidden` wie bei [`source_keys::resolve`].
    async fn targets(
        &self,
        collection: &str,
        source: &str,
        hidden: bool,
    ) -> Result<(CollectionHandle, Vec<DocKey>)> {
        let name = CollectionName::try_new(collection.to_string())?;
        let handle = self.db.collection(&name).await?;
        let by_uri = source_keys::keys_by_uri(&handle)?;
        let keys = source_keys::resolve(&handle, &by_uri, source, hidden).await?;
        Ok((handle, keys))
    }

    /// Setzt einen Legal Hold auf alle Dokumente der Quelle `source` in `collection`.
    ///
    /// Solange mindestens ein Hold aktiv ist, lehnen `upsert` und `delete` Änderungen mit
    /// `PolicyViolation` ab und ein physisches Löschen liefert [`EraseStage::Restricted`](crate::EraseStage::Restricted).
    ///
    /// # Fehler
    /// `NotFound`, wenn Collection oder Dokument fehlt; `Conflict` während einer laufenden
    /// Löschung; sonst Store-Fehler.
    pub async fn set_hold(
        &self,
        collection: &str,
        source: &str,
        hold_id: &str,
        reason: &str,
    ) -> Result<()> {
        // Auch Ausgeblendetes halten, sonst entfernt `purge` es trotz Erfolgsmeldung (`B-781`).
        let (handle, keys) = self.targets(collection, source, true).await?;
        let mut held_any = false;
        let mut first_not_found: Option<ContextraError> = None;
        for key in &keys {
            match handle.set_hold(key, hold_id, reason).await {
                Ok(()) => held_any = true,
                // Kandidat ohne Datensätze, etwa nur noch ein Beleg.
                Err(err @ ContextraError::NotFound(_)) => {
                    first_not_found.get_or_insert(err);
                }
                Err(err) => return Err(err),
            }
        }
        match first_not_found {
            Some(err) if !held_any => Err(err),
            _ => Ok(()),
        }
    }

    /// Hebt den Hold `hold_id` für die Quelle `source` in `collection` auf.
    ///
    /// War es der letzte Hold und wurde inzwischen eine physische Löschung verlangt, wird sie
    /// sofort nachgeholt. Liefert den danach geltenden [`HoldState`].
    ///
    /// # Fehler
    /// `NotFound`, wenn Collection oder Hold fehlt; `DurabilityOutcomeUnknown`, wenn der Hold
    /// aufgehoben wurde, die nachzuholende Löschung aber noch offen ist.
    pub async fn release_hold(
        &self,
        collection: &str,
        source: &str,
        hold_id: &str,
    ) -> Result<HoldState> {
        let (handle, keys) = self.targets(collection, source, true).await?;
        let mut combined = HoldState::default();
        let mut released_any = false;
        let mut first_not_found: Option<ContextraError> = None;
        for key in &keys {
            match handle.release_hold(key, hold_id).await {
                Ok(state) => {
                    released_any = true;
                    combined.holds.extend(state.holds);
                    combined.restricted |= state.restricted;
                }
                Err(err @ ContextraError::NotFound(_)) => {
                    first_not_found.get_or_insert(err);
                }
                Err(err) => return Err(err),
            }
        }
        if !released_any {
            if let Some(err) = first_not_found {
                return Err(err);
            }
            return Err(ContextraError::NotFound(
                format!("Legal Hold '{hold_id}' nicht gefunden").into(),
            ));
        }
        Ok(combined)
    }

    /// Liefert den aktuellen [`HoldState`] der Quelle `source` in `collection`.
    ///
    /// # Fehler
    /// `NotFound`, wenn die Collection fehlt; sonst Store-Fehler.
    pub async fn hold_state(&self, collection: &str, source: &str) -> Result<HoldState> {
        let (handle, keys) = self.targets(collection, source, true).await?;
        let mut combined = HoldState::default();
        for key in &keys {
            let state = handle.hold_state(key).await?;
            combined.holds.extend(state.holds);
            combined.restricted |= state.restricted;
        }
        Ok(combined)
    }
}
