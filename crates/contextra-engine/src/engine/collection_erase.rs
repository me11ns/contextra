//! # Modul: engine::collection_erase
//!
//! **Zweck:** Collection und Mandant physisch löschen samt Wiederaufnahme offener
//! Collection-Löschabsichten (`AP6`).

use contextra_ports::ContentScope;
use contextra_store::erasure::loeschliste::Loeschung;

use super::*;
use crate::erasure::loeschliste::col_hash;

impl Engine {
    /// Entfernt eine Collection dauerhaft und physisch aus Katalog, RAM-Sichten, WAL,
    /// SSTables, `CSG2`-Segmenten und (bei Dokument-DEKs) der Schlüsselregistratur (`AP6`).
    ///
    /// Nach dem atomaren `DropCollection`-Commit ist die Collection sofort unsichtbar;
    /// parallele `insert`/`upsert`-Aufrufe auf alten Handles scheitern deterministisch mit
    /// [`ContextraError::NotFound`]. Die `CatalogColId` wird im laufenden Prozess nie
    /// wiederverwendet (kein ABA).
    ///
    /// Die Standard-Collection `"default"` ist gegen einzelnes Löschen geschützt
    /// ([`PortEraseTarget::validate`]) und kann nur über [`Self::erase_tenant`] im Zuge
    /// eines vollständigen Mandanten-Offboardings entfernt werden.
    ///
    /// Alle innerhalb der Collection liegenden Ableitungen (`derived_from`) werden zusammen
    /// mit ihren Quellen vollständig entfernt. Bei Verwendung von
    /// [`DerivedPolicy::Keep`](crate::DerivedPolicy::Keep) ist zu beachten, dass behaltene
    /// Ableitungen Personenbezug tragen können und nur bei Anonymität oder eigener
    /// Rechtsgrundlage zulässig sind (`B-765`).
    ///
    /// # Errors
    /// - [`ContextraError::InvalidInput`], wenn `name` `"default"` ist.
    /// - [`ContextraError::NotFound`], wenn die Collection nicht existiert.
    /// - [`ContextraError::DurabilityOutcomeUnknown`], wenn ein Teilauftrag nach dauerhafter
    ///   Annahme offen bleibt (z. B. Dateihalter, Abbruch); der Auftrag wird beim Neustart
    ///   bzw. über [`Self::resume_erasures`] fortgesetzt und meldet niemals vorzeitig `Purged`.
    /// - [`ContextraError::Closed`] nach [`Self::close`].
    pub async fn drop_collection(
        &self,
        tenant: TenantId,
        name: &CollectionName,
        options: &EraseOptions,
    ) -> Result<EraseOutcome> {
        let nr = match self.read_col_id(tenant, name).await? {
            Some(_) if name.as_str() != "default" => {
                let col = col_hash(&self.install_key, name)?;
                self.erasure
                    .vermerken(&self.storage, tenant, Loeschung::Sammlung { col })
                    .await?
            }
            _ => None,
        };
        let result = self
            .drop_collection_inner(tenant, name, options, false)
            .await;
        let result = self.erasure.abschliessen(nr, result).await;
        if result.is_err() {
            self.erasure.wake.notify_one();
        }
        result
    }

    /// Entfernt einen gesamten Mandanten dauerhaft und physisch aus dem Store (`AP6`).
    ///
    /// Löscht zunächst alle Collections des Mandanten (einschließlich `"default"`) und führt
    /// abschließend einen mandantenweiten Löschauftrag (`KeyPattern::Prefix(b"t:{tenant}:")`)
    /// über denselben Journalautomaten aus. Andere Mandanten bleiben vollständig unberührt.
    ///
    /// # Errors
    /// - [`ContextraError::DurabilityOutcomeUnknown`], sobald ein Teilauftrag offen bleibt;
    ///   in diesem Fall wird niemals [`EraseStage::Purged`] gemeldet.
    /// - [`ContextraError::Closed`] nach [`Self::close`].
    pub async fn erase_tenant(
        &self,
        tenant: TenantId,
        options: &EraseOptions,
    ) -> Result<EraseOutcome> {
        if self.storage.is_closed() {
            return Err(ContextraError::Closed);
        }
        let _change = self.erasure.inhalt_aendert(ContentScope::Tenant { tenant });
        let nr = self
            .erasure
            .vermerken(&self.storage, tenant, Loeschung::Mandant)
            .await?;
        let result = self.erase_tenant_inner(tenant, options).await;
        self.erasure.abschliessen(nr, result).await
    }

    async fn erase_tenant_inner(
        &self,
        tenant: TenantId,
        options: &EraseOptions,
    ) -> Result<EraseOutcome> {
        let mut affected_slots = 0usize;
        let mut exceptions: Vec<ErasureException> = Vec::new();
        let cols = self.collections(tenant).await?;
        let mut all_crypto_erased = self.storage.supports_crypto_erased() && !cols.is_empty();
        for col_name in cols {
            let outcome = match self
                .drop_collection_inner(tenant, &col_name, options, true)
                .await
            {
                Ok(outcome) => outcome,
                Err(e) => {
                    self.erasure.wake.notify_one();
                    return Err(e);
                }
            };
            affected_slots = affected_slots.saturating_add(outcome.affected_slots);
            all_crypto_erased &= outcome.crypto_erased;
            union_exceptions(&mut exceptions, &outcome.exceptions);
        }

        let target = PortEraseTarget::Tenant { tenant };
        target.validate().map_err(ContextraError::from)?;
        let patterns = vec![
            KeyPattern::Prefix(format!("t:{}:", tenant.as_u64()).into_bytes()),
            KeyPattern::Prefix(format!("erase-intent:{}:", tenant.as_u64()).into_bytes()),
            KeyPattern::Prefix(format!("erase-col-intent:{}:", tenant.as_u64()).into_bytes()),
        ];
        let docs = vec![DocScope::Tenant { tenant }];

        let (tail_exceptions, _tail_crypto, need_resume) = {
            let _run = self.erasure.run.lock().await;
            // Abgebrochene Collection-Löschungen zuerst abschließen (`B-737c`): Das
            // Schlusspräfix nimmt ihre Absicht mit, ihre DEKs blieben sonst bestehen.
            // Unter der Sperre ist jede noch vorhandene Absicht verwaist.
            let prefix = format!("erase-col-intent:{}:", tenant.as_u64());
            let mut need_doc_resume = false;
            let orphans = self
                .col_intents(prefix.as_bytes())
                .await
                .map_err(after_drop_commit)?;
            for (intent_k, intent_v) in orphans {
                let finished = match self.finish_col_intent_locked(&intent_k, &intent_v).await {
                    Ok(finished) => finished,
                    Err(e) => {
                        self.erasure.wake.notify_one();
                        return Err(after_drop_commit(e));
                    }
                };
                if let Some(finished) = finished {
                    need_doc_resume |= finished.need_resume;
                    affected_slots = affected_slots.saturating_add(finished.affected_slots);
                    union_exceptions(&mut exceptions, &finished.exceptions);
                }
            }
            match self
                .purge_scope_jobs_locked(tenant, &target, patterns, docs, options, Vec::new())
                .await
                .map(|(e, c, need)| (e, c, need || need_doc_resume))
            {
                Ok(res) => res,
                Err(e) => {
                    self.erasure.wake.notify_one();
                    return Err(e);
                }
            }
        };
        union_exceptions(&mut exceptions, &tail_exceptions);
        if need_resume {
            self.maintenance_handle()?.resume_erasures().await?;
        }
        Ok(EraseOutcome {
            stage: EraseStage::Purged,
            affected_slots,
            exceptions,
            exceptions_unknown: false,
            derived_kept: 0,
            crypto_erased: all_crypto_erased,
        })
    }

    /// Setzt persistente Collection-Löschabsichten (`erase-col-intent:{tenant}:{col}`) nach
    /// einem Absturz zwischen `DropCollection`-Commit und `accept_job` über denselben
    /// Journalautomaten bis `Completed` fort (`AP6`).
    ///
    /// Liefert die Anzahl der vollständig abgeschlossenen Collection-Löschabsichten.
    pub async fn resume_col_intents(&self) -> Result<usize> {
        if self.storage.is_closed() {
            return Err(ContextraError::Closed);
        }
        let pending = self.col_intents(COL_INTENT_PREFIX).await?;
        let mut finished = 0usize;
        for (intent_k, intent_v) in pending {
            let done = {
                let _run = self.erasure.run.lock().await;
                self.finish_col_intent_locked(&intent_k, &intent_v).await?
            };
            let Some(done) = done else {
                continue;
            };
            if done.need_resume {
                self.maintenance_handle()?.resume_erasures().await?;
            }
            finished = finished.saturating_add(1);
        }
        Ok(finished)
    }

    /// Schließt offene Löschabsichten einer früheren Collection namens `name` ab. Der Aufrufer
    /// hält `erasure.run`.
    pub(super) async fn finish_col_intents_named(
        &self,
        tenant: TenantId,
        name: &CollectionName,
    ) -> Result<()> {
        let prefix = format!("erase-col-intent:{}:", tenant.as_u64());
        for (intent_k, intent_v) in self.col_intents(prefix.as_bytes()).await? {
            let (_, pending) = decode_intent(&intent_v)?;
            if pending.as_str() != name.as_str() {
                continue;
            }
            let finished = self
                .finish_col_intent_locked(&intent_k, &intent_v)
                .await
                .map_err(|e| {
                    self.erasure.wake.notify_one();
                    ContextraError::Conflict(
                        format!("collection name still being erased: {e}").into(),
                    )
                })?;
            if finished.is_some_and(|f| f.need_resume) {
                self.erasure.wake.notify_one();
            }
        }
        Ok(())
    }

    /// Alle offenen Absichten unter `prefix` als `(Schlüssel, Wert)`.
    pub(super) async fn col_intents(&self, prefix: &[u8]) -> Result<Vec<(Bytes, Bytes)>> {
        const PAGE_SIZE: usize = 256;
        let mut pending = Vec::new();
        let mut cursor: Option<Bytes> = None;
        loop {
            let (page, next) = self
                .storage
                .scan_prefix_bounded(prefix, PAGE_SIZE, cursor.as_deref())
                .await?;
            for (k, v) in page {
                pending.push((Bytes::copy_from_slice(&k), Bytes::copy_from_slice(&v)));
            }
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(pending),
            }
        }
    }

    /// Schließt eine offene Collection-Löschabsicht unter gehaltener `erasure.run`-Sperre ab.
    /// `None`, wenn sie schon erledigt war; sonst das Ergebnis des Abschlusses.
    pub(super) async fn finish_col_intent_locked(
        &self,
        intent_k: &Bytes,
        intent_v: &Bytes,
    ) -> Result<Option<FinishedColIntent>> {
        if self
            .storage
            .get_tracked(TxId::new(0), intent_k)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let (tenant, col) = decode_col_intent_key(intent_k)?;
        let (options, name) = decode_intent(intent_v)?;
        let (doc_keys, affected_slots) = self
            .collect_collection_doc_keys_and_slots(tenant, col, false)
            .await?;
        let key_targets = self.build_key_targets(tenant, col, &doc_keys)?;
        let port_target = if name.as_str() == "default" {
            PortEraseTarget::Tenant { tenant }
        } else {
            PortEraseTarget::Collection {
                tenant,
                collection: name.as_str().to_string(),
            }
        };
        let patterns = collection_erase_patterns(tenant, col, &name, intent_k);
        let docs = vec![DocScope::Collection {
            tenant,
            collection: name.as_str().to_string(),
        }];
        let (exceptions, _, need_resume) = self
            .purge_scope_jobs_locked(tenant, &port_target, patterns, docs, &options, key_targets)
            .await?;
        Ok(Some(FinishedColIntent {
            exceptions,
            affected_slots,
            need_resume,
        }))
    }

    pub(super) async fn drop_collection_inner(
        &self,
        tenant: TenantId,
        name: &CollectionName,
        options: &EraseOptions,
        allow_default: bool,
    ) -> Result<EraseOutcome> {
        if self.storage.is_closed() {
            return Err(ContextraError::Closed);
        }
        let port_target = if allow_default && name.as_str() == "default" {
            PortEraseTarget::Tenant { tenant }
        } else {
            PortEraseTarget::Collection {
                tenant,
                collection: name.as_str().to_string(),
            }
        };
        port_target.validate().map_err(ContextraError::from)?;

        let Some(col) = self.read_col_id(tenant, name).await? else {
            return Err(ContextraError::NotFound(
                format!("collection not found: {}", name.as_str()).into(),
            ));
        };

        let _change = self.erasure.inhalt_aendert(ContentScope::Collection {
            tenant,
            collection: name,
        });
        let intent_k = col_intent_key(tenant, col);
        let intent_v = encode_intent(options, name)?;

        let (exceptions, crypto_erased, need_resume, affected_slots) = {
            let _run = self.erasure.run.lock().await;

            // Atomarer Drop im Aktor: entfernt Collection aus Katalog und RAM-Sichten
            // (sofort unsichtbar, paralleles `upsert` liefert `NotFound`, `next_col_ids`
            // bleibt unverändert) und persistiert `erase-col-intent:{t}:{col}` im selben
            // WAL-Frame für Crash-Recovery.
            let drop_seq = self
                .storage
                .submit_commit(CommitRequest::DropCollection {
                    tenant,
                    name: name.clone(),
                    intent_key: intent_k.clone(),
                    intent_value: intent_v,
                })
                .await
                .into_result()?;
            let mut rx = self.storage.watch_visible_seq();
            while rx.borrow_and_update().as_u64() < drop_seq.as_u64() {
                if rx.changed().await.is_err() {
                    break;
                }
            }

            // Prozesslokale Caches der entfernten Collection sofort freigeben.
            self.erasure.old_generations.lock().remove(&(tenant, col));
            self.erasure.lineage.lock().remove(&(tenant, col));
            self.erasure.deferred.lock().remove(&(tenant, col));
            self.erasure
                .retired_uris
                .lock()
                .retain(|(t, c, _), _| !(*t == tenant && *c == col));
            self.erasure
                .awaiting_scan
                .lock()
                .retain(|(t, c, _)| !(*t == tenant && *c == col));

            // Erst nach dem Commit sammeln (`B-737b`): Jetzt kommt kein Dokument mehr hinzu.
            let (doc_keys, affected_slots) = self
                .collect_collection_doc_keys_and_slots(tenant, col, false)
                .await
                .map_err(after_drop_commit)?;
            let key_targets = self
                .build_key_targets(tenant, col, &doc_keys)
                .map_err(after_drop_commit)?;
            let patterns = collection_erase_patterns(tenant, col, name, &intent_k);
            let docs = vec![DocScope::Collection {
                tenant,
                collection: name.as_str().to_string(),
            }];
            let (exceptions, crypto_erased, need_resume) = self
                .purge_scope_jobs_locked(tenant, &port_target, patterns, docs, options, key_targets)
                .await?;
            (exceptions, crypto_erased, need_resume, affected_slots)
        };
        if need_resume {
            self.maintenance_handle()?.resume_erasures().await?;
        }
        Ok(EraseOutcome {
            stage: EraseStage::Purged,
            affected_slots,
            exceptions,
            exceptions_unknown: false,
            derived_kept: 0,
            crypto_erased,
        })
    }
}
