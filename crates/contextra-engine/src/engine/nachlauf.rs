//! # Modul: engine::nachlauf
//!
//! **Zweck:** Beim Öffnen alles ausführen, was die Löschliste kennt und der Bestand nicht,
//! bevor `Engine::open` zurückkehrt und damit irgendetwas gelesen werden kann (`B-782`,
//! `INV-DELETE-7`). Holds und Löschungen laufen in Listenreihenfolge.

use std::collections::BTreeSet;

use contextra_store::erasure::loeschliste::{Eintrag, Hash, Loeschung};
use contextra_types::{AwaitLevel, ContextraError, DocKey, GenerationId, Result, TenantId};

use super::Engine;
use crate::collection::CollectionHandle;
use crate::erasure::driver::{decode_intent_key, intent_prefix};
use crate::erasure::loeschliste::{col_hash, dok_hash};
use crate::erasure::{DerivedPolicy, EraseOptions};
use crate::{EraseTarget, MAX_ERASE_BATCH_DOCS};

/// Grund an einem Hold, den erst die Liste in den Bestand bringt; der ursprüngliche Grund
/// steht bewusst nicht in ihr.
const HOLD_GRUND: &str = "aus der Löschliste nachgeholt";

impl Engine {
    /// Führt `fehlend` aus und liefert die Nummern, deren Abschluss noch aussteht: Die Daten
    /// sind dann schon unlesbar, die Bereinigung läuft weiter.
    ///
    /// # Fehler
    /// Jeder Fehler, nach dem Gelöschtes lesbar bleiben könnte; der Store bleibt dann zu.
    pub(super) async fn nachlauf(&self, fehlend: Vec<(u64, Eintrag)>) -> Result<BTreeSet<u64>> {
        let mut offen = BTreeSet::new();
        for (nr, eintrag) in fehlend {
            if !self.nachholen(&eintrag).await.map_err(|e| {
                ContextraError::Storage(
                    format!("Nachlauf der Löschliste scheitert an Eintrag {nr}: {e}").into(),
                )
            })? {
                offen.insert(nr);
            }
        }
        Ok(offen)
    }

    /// Die Collection zum Hash, falls der Bestand sie enthält.
    async fn sammlung(&self, tenant: TenantId, hash: &Hash) -> Result<Option<CollectionHandle>> {
        for name in self.collections(tenant).await? {
            if col_hash(&self.install_key, &name)? == *hash {
                return self.collection(tenant, &name).await.map(Some);
            }
        }
        Ok(None)
    }

    /// Schlüssel der Dokumente zu `hashes`, auch ausgeblendeter.
    async fn dokumente(
        &self,
        col: &CollectionHandle,
        hashes: &BTreeSet<Hash>,
    ) -> Result<Vec<DocKey>> {
        let (mut keys, _) = self
            .collect_collection_doc_keys_and_slots(col.tenant, col.col, true)
            .await?;
        // Ein gesperrtes Dokument (`Restricted`) verbirgt der Store; seine Löschabsicht nennt
        // den Schlüssel.
        for (intent, _) in self
            .col_intents(&intent_prefix(col.tenant, col.col))
            .await?
        {
            keys.insert(decode_intent_key(&intent)?.2);
        }
        let mut gefunden = Vec::new();
        for key in keys {
            if hashes.contains(&dok_hash(&self.install_key, &key)?) {
                gefunden.push(key);
            }
        }
        Ok(gefunden)
    }

    /// `false`: unlesbar, aber noch nicht abgeschlossen.
    async fn nachholen(&self, eintrag: &Eintrag) -> Result<bool> {
        let tenant = TenantId(eintrag.tenant);
        match &eintrag.was {
            Loeschung::Dokumente {
                col,
                behalte,
                dokumente,
            } => {
                let Some(col) = self.sammlung(tenant, col).await? else {
                    return Ok(true);
                };
                let hashes = dokumente.iter().copied().collect();
                let keys = self.dokumente(&col, &hashes).await?;
                let mut fertig = true;
                for keys in keys.chunks(MAX_ERASE_BATCH_DOCS) {
                    let items = if *behalte {
                        let options = EraseOptions {
                            derived: DerivedPolicy::Keep,
                            ..EraseOptions::default()
                        };
                        col.erase_batch_with_options(keys.to_vec(), AwaitLevel::Purged, &options)
                            .await?
                    } else {
                        col.erase_batch(keys.to_vec(), AwaitLevel::Purged).await?
                    };
                    for item in items {
                        match item.outcome {
                            Ok(_) | Err(ContextraError::NotFound(_)) => {}
                            Err(ContextraError::DurabilityOutcomeUnknown { .. })
                                if col.stored_source_uri_live(&item.doc_key).await?.is_none() =>
                            {
                                fertig = false;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
                Ok(fertig)
            }
            Loeschung::Slots { col, gen, slots } => {
                let Some(col) = self.sammlung(tenant, col).await? else {
                    return Ok(true);
                };
                let target = EraseTarget::Slots {
                    gen: GenerationId(*gen),
                    slots: slots
                        .iter()
                        .map(|&s| contextra_types::ChunkSlot(s))
                        .collect(),
                };
                match col.erase(target, AwaitLevel::Gated).await {
                    Ok(_) | Err(ContextraError::NotFound(_) | ContextraError::InvalidInput(_)) => {
                        Ok(true)
                    }
                    Err(e) => Err(e),
                }
            }
            Loeschung::Sammlung { col } => {
                let Some(col) = self.sammlung(tenant, col).await? else {
                    return Ok(true);
                };
                let ergebnis = self
                    .drop_collection(tenant, &col.name, &EraseOptions::default())
                    .await;
                unter_hold_erlaubt(ergebnis.map(|_| ()))
            }
            Loeschung::Mandant => unter_hold_erlaubt(
                self.erase_tenant(tenant, &EraseOptions::default())
                    .await
                    .map(|_| ()),
            ),
            Loeschung::Halten {
                col,
                dokument,
                hold_id,
            } => {
                let Some(col) = self.sammlung(tenant, col).await? else {
                    return Ok(true);
                };
                for key in self.dokumente(&col, &BTreeSet::from([*dokument])).await? {
                    match col.set_hold(&key, hold_id, HOLD_GRUND).await {
                        // `Conflict`: Das Dokument wird bereits gelöscht.
                        Ok(()) | Err(ContextraError::NotFound(_) | ContextraError::Conflict(_)) => {
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(true)
            }
            Loeschung::Freigeben {
                col,
                dokument,
                hold_id,
            } => {
                let Some(col) = self.sammlung(tenant, col).await? else {
                    return Ok(true);
                };
                for key in self.dokumente(&col, &BTreeSet::from([*dokument])).await? {
                    match col.release_hold(&key, hold_id).await {
                        Ok(_) | Err(ContextraError::NotFound(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(true)
            }
            Loeschung::NeuBegonnen => Ok(true),
        }
    }
}

/// Eine an einem Hold abgewiesene Löschung bleibt abgewiesen; ein offener Abschluss hat die
/// Collection schon entfernt.
fn unter_hold_erlaubt(ergebnis: Result<()>) -> Result<bool> {
    match ergebnis {
        Ok(()) | Err(ContextraError::NotFound(_) | ContextraError::PolicyViolation(_)) => Ok(true),
        Err(ContextraError::DurabilityOutcomeUnknown { .. }) => Ok(false),
        Err(e) => Err(e),
    }
}
