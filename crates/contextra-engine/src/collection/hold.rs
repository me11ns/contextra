//! Legal Hold auf Dokumentebene (`D-231`, `L-8`): setzen, aufheben, und was die Löschwege mit
//! einem gehaltenen Dokument tun.
//!
//! Ein gehaltenes Dokument wird nie ausgeblendet oder überschrieben, weil die nächste
//! Verdichtung dann den Stand entfernte. Eine verlangte Löschung sperrt es im Store für alle
//! Leser (`Restricted`) und behält ihre Absicht; nach dem letzten Hold holt die Wiederaufnahme
//! sie nach.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use contextra_ports::erasure::{KeyPattern, KeyScope, Verdict};
use contextra_ports::{CommitRequest, StagedOp, StorageEngine};
use contextra_store::record::{manifest_key, record_key, vector_key};
use contextra_store::HoldState;
use contextra_types::{AwaitLevel, CatalogColId, ContextraError, DocKey, Result, TenantId, TxId};

use super::CollectionHandle;
use crate::erasure::driver::{
    decode_intent, decode_intent_key, encode_intent, intent_key, intent_prefix, INTENT_PREFIX,
};
use crate::erasure::{EraseOptions, EraseOutcome, EraseStage};

/// Absichten je Seite.
const PAGE: usize = 256;

impl CollectionHandle {
    /// Setzt einen Legal Hold auf ein Dokument, dessen Datensätze noch vorhanden sind, auch wenn
    /// es nur ausgeblendet ist (`B-781`: sonst entfernte es `purge_retired`); dauerhaft bei der Rückkehr, idempotent
    /// je `hold_id`. Solange er gilt, werden `upsert` und `delete` mit `PolicyViolation`
    /// abgelehnt und `erase` liefert [`EraseStage::Restricted`].
    ///
    /// Der Hold bewahrt den Stand beim Setzen, nicht früher überschriebene Fassungen.
    /// `hold_id` und `reason` stehen in `erasure/holds.bin` und sollen keine Personendaten
    /// enthalten.
    ///
    /// # Fehler
    /// `NotFound` ohne Datensätze (nie angelegt oder physisch entfernt), `Conflict` während
    /// einer laufenden Löschung, sonst Store-Fehler.
    pub async fn set_hold(&self, doc_key: &DocKey, hold_id: &str, reason: &str) -> Result<()> {
        self.ensure_open()?;
        let Ok(tenant) = u32::try_from(self.tenant.as_u64()) else {
            return Err(ContextraError::InvalidInput(
                "Legal Hold nur für Mandanten bis u32::MAX".into(),
            ));
        };
        let _doc = self
            .doc_locks
            .purge_many(self.tenant, self.col, std::iter::once(doc_key))
            .await;
        let _run = self.erasure.run.lock().await;
        let state = self.hold_state_of(self.tenant, self.col, doc_key).await?;
        if !state.restricted
            && self
                .read_existing_manifest_under_pin(doc_key)
                .await?
                .is_none()
            && !self.has_retired_records(doc_key).await?
        {
            return Err(ContextraError::NotFound(format!("{doc_key:?}").into()));
        }
        self.storage
            .set_legal_hold(
                tenant,
                self.col.as_u32(),
                doc_key.as_bytes(),
                hold_id,
                reason,
            )
            .await?;
        self.vermerke_hold(doc_key, hold_id, true).await
    }

    /// Hebt einen Hold auf. War es der letzte und wurde inzwischen eine Löschung verlangt, wird
    /// sie sofort nachgeholt. Liefert den danach geltenden Stand.
    ///
    /// # Fehler
    /// `NotFound` ohne diesen Hold. `DurabilityOutcomeUnknown`, wenn der Hold aufgehoben ist,
    /// die nachzuholende Löschung aber nicht abgeschlossen wurde; sie bleibt offen und wird
    /// beim nächsten [`Engine::resume_erasures`](crate::Engine::resume_erasures) fortgesetzt.
    pub async fn release_hold(&self, doc_key: &DocKey, hold_id: &str) -> Result<HoldState> {
        self.ensure_open()?;
        let Ok(tenant) = u32::try_from(self.tenant.as_u64()) else {
            return Err(ContextraError::NotFound(
                format!("Legal Hold '{hold_id}' nicht gefunden").into(),
            ));
        };
        {
            let _doc = self
                .doc_locks
                .purge_many(self.tenant, self.col, std::iter::once(doc_key))
                .await;
            self.storage
                .release_legal_hold(tenant, self.col.as_u32(), doc_key.as_bytes(), hold_id)
                .await?;
            self.vermerke_hold(doc_key, hold_id, false).await?;
        }
        let state = self.hold_state(doc_key).await?;
        if state.restricted && state.holds.is_empty() {
            self.resume_erasures()
                .await
                .map_err(|e| ContextraError::DurabilityOutcomeUnknown {
                    reason: format!("Hold aufgehoben, Löschung noch offen: {e}").into(),
                })?;
        }
        self.hold_state(doc_key).await
    }

    /// Aktive Holds und ob eine Löschung aufgeschoben ist.
    ///
    /// # Fehler
    /// Store-Fehler, wenn der Hold-Stand nicht lesbar ist.
    pub async fn hold_state(&self, doc_key: &DocKey) -> Result<HoldState> {
        self.ensure_open()?;
        self.hold_state_of(self.tenant, self.col, doc_key).await
    }

    /// Wie [`Self::hold_state`] für ein beliebiges Dokument. Mandanten über `u32::MAX` können
    /// nicht gehalten werden.
    pub(super) async fn hold_state_of(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: &DocKey,
    ) -> Result<HoldState> {
        let Ok(tenant) = u32::try_from(tenant.as_u64()) else {
            return Ok(HoldState::default());
        };
        self.storage
            .hold_state(tenant, col.as_u32(), doc_key.as_bytes())
            .await
    }

    /// `true`, wenn kein Löschweg das Dokument anfassen darf oder es erst freigegeben werden muss.
    pub(super) async fn is_held_or_restricted(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: &DocKey,
    ) -> Result<bool> {
        let state = self.hold_state_of(tenant, col, doc_key).await?;
        Ok(state.restricted || !state.holds.is_empty())
    }

    /// Stufe, die eine verlangte, aber zurückgestellte Löschung dieser Collection höchstens
    /// zulässt (`B-749e`): `Restricted`, solange ein Hold sie zurückhält, `Purging` nach der
    /// Aufhebung bis zum Nachholen, sonst `None`.
    ///
    /// Grundlage sind die Absichten: Ein lebend gehaltenes Dokument wird nur gesperrt, nie
    /// ausgeblendet, ein Scan nach ausgeblendeten Datensätzen sieht es also nicht. Ein Hold
    /// ohne Sperre zählt mit, weil ein Absturz zwischen Absicht und Sperre genau so aussieht.
    pub(super) async fn deferred_erasure(&self) -> Result<Option<EraseStage>> {
        let prefix = intent_prefix(self.tenant, self.col);
        let mut cursor: Option<Bytes> = None;
        let mut deferred = None;
        loop {
            let (page, next) = self
                .storage
                .scan_prefix_bounded(&prefix, PAGE, cursor.as_deref())
                .await?;
            for (key, _) in page {
                let (tenant, col, doc) = decode_intent_key(&key)?;
                let state = self.hold_state_of(tenant, col, &doc).await?;
                if !state.holds.is_empty() {
                    return Ok(Some(EraseStage::Restricted));
                }
                if state.restricted {
                    deferred = Some(EraseStage::Purging);
                }
            }
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(deferred),
            }
        }
    }

    /// Verlangte Löschung eines gehaltenen Dokuments: erst die Absicht, dann die Lesesperre.
    /// Der Aufrufer hält die Dokumentsperre exklusiv.
    pub(super) async fn restrict_document(
        &self,
        doc_key: &DocKey,
        level: AwaitLevel,
        options: &EraseOptions,
    ) -> Result<EraseOutcome> {
        // Nur die physische Löschung hinterlässt eine Absicht, die nachgeholt wird.
        if level != AwaitLevel::Purged {
            return Err(ContextraError::PolicyViolation(
                "Dokument steht unter Legal Hold".into(),
            ));
        }
        let seq = self
            .storage
            .submit_commit(CommitRequest::SubmitBatch {
                ops: vec![StagedOp::KvPut {
                    key: intent_key(self.tenant, self.col, doc_key),
                    value: encode_intent(options, &self.name)?,
                }],
            })
            .await
            .into_result()?;
        self.wait_visible(seq).await?;
        let affected_slots = self.hide_held(doc_key).await?;
        Ok(EraseOutcome {
            stage: EraseStage::Restricted,
            affected_slots,
            exceptions: Vec::new(),
            exceptions_unknown: false,
            derived_kept: 0,
            crypto_erased: false,
        })
    }

    /// Sperrt alle Schlüssel des Dokuments im Store und seine Slots in den Indizes.
    async fn hide_held(&self, doc_key: &DocKey) -> Result<usize> {
        let Ok(tenant) = u32::try_from(self.tenant.as_u64()) else {
            return Ok(0);
        };
        let mut keys = BTreeSet::from([manifest_key(self.tenant, self.col, doc_key)]);
        let mut slots = 0;
        if let Some((gen, list)) = self.source_slots(doc_key).await? {
            slots = list.len();
            for &slot in &list {
                keys.insert(Bytes::copy_from_slice(&record_key(
                    self.tenant,
                    self.col,
                    gen,
                    slot,
                )));
                keys.insert(Bytes::copy_from_slice(&vector_key(
                    self.tenant,
                    self.col,
                    gen,
                    slot,
                )));
            }
            self.erasure_gate
                .block_slots(self.tenant, self.col, gen, &list);
        }
        let scope = KeyScope::new(
            keys.into_iter()
                .map(|k| (KeyPattern::Exact(k.to_vec()), Verdict::In))
                .collect(),
        )
        .map_err(ContextraError::from)?;
        self.storage
            .mark_held_doc_restricted(tenant, self.col.as_u32(), doc_key.as_bytes(), scope, None)
            .await?;
        Ok(slots)
    }

    /// Vor der Wiederaufnahme: Absichten gehaltener Dokumente bleiben gesperrt (auch nach einem
    /// Absturz zwischen Absicht und Sperre), aufgehobene werden ausgeblendet, damit der
    /// gewöhnliche Weg sie bereinigt und die Platte prüft.
    pub(super) async fn resume_held_intents(&self) -> Result<()> {
        let mut cursor: Option<Bytes> = None;
        let mut first_error = None;
        loop {
            let (page, next) = self
                .storage
                .scan_prefix_bounded(INTENT_PREFIX, PAGE, cursor.as_deref())
                .await?;
            let mut intents = BTreeMap::new();
            for (key, value) in page {
                // Unlesbare Absichten meldet die Wiederaufnahme selbst.
                if let Ok((tenant, col, doc)) = decode_intent_key(&key) {
                    intents.insert((tenant, col, doc), Bytes::copy_from_slice(&value));
                }
            }
            for ((tenant, col, doc), value) in intents {
                if !self.is_held_or_restricted(tenant, col, &doc).await? {
                    continue;
                }
                let resumed = match decode_intent(&value) {
                    Ok((options, name)) => {
                        let handle = self.for_collection(tenant, col, name);
                        handle.resume_held_intent(&doc, &options).await
                    }
                    Err(e) => Err(e),
                };
                if let Err(e) = resumed {
                    first_error.get_or_insert(e);
                }
            }
            match next {
                Some(c) => cursor = Some(c),
                None => return first_error.map_or(Ok(()), Err),
            }
        }
    }

    async fn resume_held_intent(&self, doc_key: &DocKey, options: &EraseOptions) -> Result<()> {
        let Ok(tenant) = u32::try_from(self.tenant.as_u64()) else {
            return Ok(());
        };
        let _docs = self
            .doc_locks
            .purge_many(self.tenant, self.col, std::iter::once(doc_key))
            .await;
        let _run = self.erasure.run.lock().await;
        if self
            .storage
            .get_tracked(TxId::new(0), &intent_key(self.tenant, self.col, doc_key))
            .await?
            .is_none()
        {
            return Ok(());
        }
        let state = self.hold_state_of(self.tenant, self.col, doc_key).await?;
        if !state.holds.is_empty() {
            // Auch ein schon gesperrtes Dokument: Die Sperre der Index-Slots überlebt den
            // Neustart nicht.
            if !state.restricted {
                self.hide_held(doc_key).await?;
            }
            return Ok(());
        }
        if !state.restricted {
            return Ok(());
        }
        let col = self.col.as_u32();
        self.storage
            .lift_restriction(tenant, col, doc_key.as_bytes())
            .await?;
        self.retire_documents(std::slice::from_ref(doc_key), AwaitLevel::Purged, options)
            .await?;
        self.storage
            .end_restriction(tenant, col, doc_key.as_bytes())
            .await?;
        // `retire_documents` merkte einen Scan des Aufrufers vor; den macht die Wiederaufnahme.
        self.erasure
            .awaiting_scan
            .lock()
            .remove(&(self.tenant, self.col, doc_key.clone()));
        Ok(())
    }
}
