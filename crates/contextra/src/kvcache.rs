//! Feature `kvcache`: Präfix-Cache an der Fassade (`D-248`, `B-1235`).
//!
//! Zwei Schutzschichten: Der Kern meldet jede Änderung und Löschung an den Cache, auch über
//! [`CollectionHandle`](crate::CollectionHandle); zusätzlich prüft [`KvCache::lookup`] jede
//! Quelle mit den Rechten der Instanz.

use std::sync::Arc;

use contextra_engine::ScopeOpts;
pub use contextra_kvcache::{CacheConfig, CacheStats, Hit, Inserted, Ticket};
use contextra_kvcache::{PrefixCache, Source};
use contextra_types::{CollectionName, ContextraError, DocKey};

use crate::Contextra;

/// Präfix-Cache einer geöffneten Instanz.
#[derive(Clone)]
pub struct KvCache<'a> {
    db: &'a Contextra,
    cache: Arc<PrefixCache>,
}

/// Legt den Cache an und meldet ihn für Änderungen und Löschungen an. Höchstens einmal je
/// geöffneter Instanz; weitere Nutzer klonen den Griff.
///
/// # Errors
/// `InvalidInput` bei ungültiger Konfiguration, `Conflict` beim zweiten Aufruf.
pub fn attach(db: &Contextra, config: CacheConfig) -> Result<KvCache<'_>, ContextraError> {
    let cache = Arc::new(PrefixCache::new(config)?);
    db.engine.set_content_observer(Arc::clone(&cache) as _)?;
    Ok(KvCache { db, cache })
}

impl KvCache<'_> {
    /// Vor dem Lesen der Quellen zu nehmen, siehe [`PrefixCache::ticket`].
    #[must_use]
    pub fn ticket(&self) -> Ticket {
        self.cache.ticket()
    }

    /// Version des Dokuments, wie diese Instanz es lesen darf.
    async fn version(
        &self,
        collection: &CollectionName,
        doc_key: &DocKey,
    ) -> Result<u64, ContextraError> {
        let handle = self.db.collection(collection).await?;
        let principal = crate::acl::principal(self.db);
        Ok(handle
            .get(doc_key, &principal, ScopeOpts::default())
            .await?
            .version)
    }

    /// Speichert den Zustand zu `tokens`. `sources` nennt **alle** Dokumente, deren Inhalt
    /// darin steckt; `model` kennzeichnet Gewichte und Format des Zustands.
    ///
    /// # Errors
    /// `NotFound`, wenn eine Quelle nicht (mehr) lesbar ist; `InvalidInput` bei verletzter
    /// Grenze.
    pub async fn insert(
        &self,
        ticket: Ticket,
        model: [u8; 32],
        tokens: &[u32],
        state: &[u8],
        sources: &[(CollectionName, DocKey)],
    ) -> Result<Inserted, ContextraError> {
        let mut checked = Vec::with_capacity(sources.len());
        for (collection, doc_key) in sources {
            checked.push(Source {
                collection: collection.clone(),
                doc_key: doc_key.clone(),
                version: self.version(collection, doc_key).await?,
            });
        }
        self.cache
            .insert(ticket, self.db.tenant(), model, tokens, state, checked)
    }

    /// Längstes gespeichertes Präfix von `tokens`, dessen Quellen unverändert lesbar sind.
    /// Ungültig gewordene Einträge werden dabei verworfen.
    ///
    /// # Errors
    /// Fehler beim Prüfen einer Quelle außer `NotFound`.
    pub async fn lookup(
        &self,
        model: [u8; 32],
        tokens: &[u32],
    ) -> Result<Option<Hit>, ContextraError> {
        let tenant = self.db.tenant();
        'next: loop {
            let before = self.cache.ticket();
            let Some(hit) = self.cache.lookup(tenant, model, tokens) else {
                return Ok(None);
            };
            for source in &hit.sources {
                match self.version(&source.collection, &source.doc_key).await {
                    Ok(version) if version == source.version => {}
                    Ok(_) | Err(ContextraError::NotFound(_)) => {
                        self.cache.remove(tenant, hit.id);
                        continue 'next;
                    }
                    Err(e) => return Err(e),
                }
            }
            // Während der Prüfung geändert: lieber kein Treffer.
            return Ok((before == self.cache.ticket()).then_some(hit));
        }
    }

    /// Füllstand und Zähler.
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        self.cache.stats()
    }
}
