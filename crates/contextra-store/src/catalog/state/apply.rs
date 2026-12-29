//! Aufbau des Katalogstands aus Zeilen und WAL-Operationen.

use super::*;

impl CatalogState {
    /// Collection-ID zu einem Namen.
    pub(crate) fn col_id(&self, tenant: TenantId, name: &CollectionName) -> Option<CatalogColId> {
        self.names.get(&(tenant, name.clone())).copied()
    }

    /// Sequenz des Retire-Commits eines Slots der aktiven Generation.
    pub(crate) fn retired_seq(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        slot: ChunkSlot,
    ) -> Option<CommitSeq> {
        self.retired.get(&(tenant, col, slot)).copied()
    }

    /// Zustand einer Collection.
    pub(crate) fn col(&self, tenant: TenantId, col: CatalogColId) -> Option<&ColMeta> {
        self.cols.get(&(tenant, col))
    }

    /// Sequenz des letzten `CompactCutover` einer Collection (`CommitSeq::ZERO`, wenn keiner).
    pub(crate) fn cutover_seq(&self, tenant: TenantId, col: CatalogColId) -> CommitSeq {
        self.cutover_seqs
            .0
            .get(&(tenant, col))
            .copied()
            .unwrap_or(CommitSeq::ZERO)
    }

    /// Setzt für aus Katalog-KV geladene Collections mit `generation > 0`, für die noch kein
    /// Cutover-Commit bekannt ist, konservativ `applied_seq` als `cutover_seq` (`B-599`).
    pub(crate) fn init_loaded_cutover_seqs(&mut self, applied_seq: CommitSeq) {
        for (&col_key, meta) in &self.cols {
            if meta.generation > GenerationId::INITIAL {
                self.cutover_seqs.0.entry(col_key).or_insert(applied_seq);
            }
        }
    }

    /// Liefert je Collection ihre aktive Generation und die zugehörige `cutover_seq` (`B-599`).
    pub(crate) fn active_generations(&self) -> GenerationSnapshot {
        self.cols
            .iter()
            .map(|(&(tenant, col), meta)| {
                let cutover_seq = self.cutover_seq(tenant, col);
                ((tenant, col), (meta.generation, cutover_seq))
            })
            .collect()
    }

    /// Stand eines Dokument-Manifests.
    pub(crate) fn doc(&self, tenant: TenantId, col: CatalogColId, doc_key: &DocKey) -> DocState {
        self.docs
            .get(&(tenant, col, doc_key.clone()))
            .cloned()
            .unwrap_or_default()
    }

    /// Quellendatensatz (`B-20`): `None`, wenn die Quelle nie existierte.
    pub(crate) fn source(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: &DocKey,
    ) -> Option<DocState> {
        self.docs.get(&(tenant, col, doc_key.clone())).cloned()
    }

    /// Entfernt eine physisch gelöschte Quelle aus dem Katalog (`erase … Purged`, `D-222` Nr. 2).
    ///
    /// Eine aktive Quelle wird nie entfernt. Eine unbekannte ist schon entfernt, etwa durch den
    /// WAL-Schnitt desselben Löschlaufs.
    pub(crate) fn mark_purged(
        &mut self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: &DocKey,
    ) -> Result<()> {
        let key = (tenant, col, doc_key.clone());
        match self.docs.get(&key) {
            Some(d) if d.present() => Err(ContextraError::invalid_input(
                "aktive Quelle kann nicht als purged markiert werden",
            )),
            _ => {
                self.forget(&key);
                Ok(())
            }
        }
    }

    /// Entfernt alle ausgeblendeten Quellen, deren Manifestschlüssel `erased` nennt.
    ///
    /// Aktive Quellen bleiben: Sie wurden nach dem Löschauftrag neu geschrieben.
    pub(crate) fn forget_hidden_sources(&mut self, erased: impl Fn(&[u8]) -> bool) {
        let hidden: Vec<DocMapKey> = self
            .docs
            .iter()
            .filter(|((t, c, dk), d)| !d.present() && erased(&manifest_key(*t, *c, dk)))
            .map(|(key, _)| key.clone())
            .collect();
        for key in &hidden {
            self.forget(key);
        }
    }

    pub(super) fn forget(&mut self, key: &DocMapKey) {
        let Some(removed) = self.docs.remove(key) else {
            return;
        };
        self.changed
            .rows
            .remove(&CatalogKey::Source((key.0, key.1), key.2.clone()));
        if let Some(meta) = self.cols.get_mut(&(key.0, key.1)) {
            meta.version_floor = meta.version_floor.max(removed.version);
        }
    }

    /// Version, die das nächste Manifest dieser Quelle trägt.
    pub(crate) fn next_version(
        &self,
        tenant: TenantId,
        col: CatalogColId,
        doc_key: &DocKey,
    ) -> u64 {
        self.docs
            .get(&(tenant, col, doc_key.clone()))
            .map(|d| d.version)
            .or_else(|| self.cols.get(&(tenant, col)).map(|m| m.version_floor))
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Vorhandene Dokumente einer Collection mit ihrer Version (Phase A von `compact`, WPS-10).
    pub(crate) fn present_docs(&self, tenant: TenantId, col: CatalogColId) -> Vec<(DocKey, u64)> {
        self.docs
            .iter()
            .filter(|((t, c, _), st)| *t == tenant && *c == col && st.present())
            .map(|((_, _, dk), st)| (dk.clone(), st.version))
            .collect()
    }

    /// Alle bekannten Quellen des Katalogs (`Active` und `Retired`, `D-229` §3).
    pub(crate) fn all_source_keys(
        &self,
    ) -> impl Iterator<Item = (TenantId, CatalogColId, &DocKey)> + '_ {
        self.docs
            .keys()
            .map(|(tenant, col, doc_key)| (*tenant, *col, doc_key))
    }

    /// Nächste freie `CatalogColId` des Mandanten.
    pub(crate) fn next_col_id(&self, tenant: TenantId) -> Result<CatalogColId> {
        let id = self.next_col_ids.get(&tenant).copied().unwrap_or(1);
        if id == u32::MAX {
            return Err(ContextraError::limit_exceeded(
                u32::MAX as usize,
                "CatalogColId u32 overflow",
            ));
        }
        Ok(CatalogColId(id))
    }

    /// Beginnt eine Transaktion; ohne [`CatalogTxn::commit`] rollt `Drop` sie zurück.
    pub(crate) fn begin(&mut self) -> CatalogTxn<'_> {
        CatalogTxn {
            state: self,
            undo: Vec::new(),
            docs_in_batch: BTreeSet::new(),
            committed: false,
        }
    }

    /// Wendet alle Operationen des Frames `seq` atomar an (Replay).
    pub(crate) fn apply_batch(&mut self, seq: CommitSeq, ops: &[WalOp]) -> Result<()> {
        let mut txn = self.begin();
        for op in ops {
            txn.apply(op)?;
        }
        txn.commit(seq);
        Ok(())
    }

    /// Kodiert alle seit dem letzten Aufruf geänderten Zeilen für den nächsten Flush.
    pub(crate) fn take_changed_rows(&mut self) -> Result<Vec<ChangedRow>> {
        let names: BTreeMap<ColKey, &CollectionName> = self
            .names
            .iter()
            .map(|((tenant, name), col)| ((*tenant, *col), name))
            .collect();
        let mut rows =
            Vec::with_capacity(self.changed.rows.len() + self.changed.next_col_ids.len());
        for (key, seq) in &self.changed.rows {
            let value = match key {
                CatalogKey::Collection(col) => match (names.get(col), self.cols.get(col)) {
                    (Some(name), Some(meta)) => {
                        let row = CollectionRow {
                            name: (*name).clone(),
                            meta: meta.clone(),
                        };
                        Some(row.encode()?)
                    }
                    // Gedroppte Collection (`AP6`): Grabstein, damit `0x02` nach Flush/Reload fehlt.
                    (None, None) => None,
                    _ => return Err(not_found(col.0, col.1)),
                },
                CatalogKey::Source((tenant, col), doc_key) => {
                    match self.docs.get(&(*tenant, *col, doc_key.clone())) {
                        Some(doc) => Some(super::super::kv::encode_source(doc)?),
                        // Bereinigt: Die Zeile entfernt der Löschlauf, ein Grabstein bliebe.
                        None => continue,
                    }
                }
                CatalogKey::Retired(col, gen, slot) => {
                    let live = self.cols.get(col).is_some_and(|m| m.generation == *gen)
                        && self.retired.contains_key(&(col.0, col.1, *slot));
                    live.then(|| seq.as_u64().to_le_bytes().to_vec())
                }
                CatalogKey::TimeIndex(_) => continue,
            };
            rows.push(ChangedRow {
                key: key.encode(),
                value,
                seq: *seq,
            });
        }
        // Monotone `CatalogColId`-Hochwassermarke (`0x01 | 0x0002`, `B-566`): nur bei
        // Neuanlage / Erhöhung emittiert, auf älteren Stores optional.
        for (&tenant, &seq) in &self.changed.next_col_ids {
            let Some(&next_id) = self.next_col_ids.get(&tenant) else {
                continue;
            };
            rows.push(ChangedRow {
                key: super::super::key::next_col_id_key(tenant),
                value: Some(super::super::key::encode_next_col_id(next_id).to_vec()),
                seq,
            });
        }
        self.changed.rows.clear();
        self.changed.next_col_ids.clear();
        Ok(rows)
    }

    /// Übernimmt eine persistierte `CatalogColId`-Hochwassermarke (`0x01 | 0x0002 | tenant`,
    /// `B-566`). Hebt den Zähler nur an und senkt ihn niemals ab.
    pub(crate) fn insert_next_col_id(&mut self, tenant: TenantId, next_id: u32) {
        let next = self.next_col_ids.entry(tenant).or_insert(1);
        *next = (*next).max(next_id);
    }

    /// Nimmt eine Zeile aus den SSTables auf. Collections müssen vor ihren Quellen und Slots
    /// kommen; die Schlüsselreihenfolge stellt das sicher.
    pub(crate) fn insert_row(&mut self, row: CatalogRow) -> Result<()> {
        match row {
            CatalogRow::NextColId(tenant, next_id) => {
                self.insert_next_col_id(tenant, next_id);
            }
            CatalogRow::Collection((tenant, col), row) => {
                if self.names.insert((tenant, row.name), col).is_some() {
                    return Err(bad_value("catalog"));
                }
                self.cols.insert((tenant, col), row.meta);
                let next = self.next_col_ids.entry(tenant).or_insert(1);
                *next = (*next).max(col.as_u32().saturating_add(1));
            }
            CatalogRow::Source((tenant, col), doc_key, doc) => {
                if !self.cols.contains_key(&(tenant, col)) {
                    // Nach einem Absturz zwischen `DropCollection` (`0x02`-Grabstein) und der
                    // physischen Bereinigung durch `resume_col_intents` können noch `0x03`-Zeilen
                    // in SSTables stehen (`AP6`). Sie werden ignoriert und blockieren die ID
                    // gegen ABA-Wiederverwendung bis zur Bereinigung.
                    let next = self.next_col_ids.entry(tenant).or_insert(1);
                    *next = (*next).max(col.as_u32().saturating_add(1));
                    return Ok(());
                }
                self.docs.insert((tenant, col, doc_key), doc);
            }
            CatalogRow::Retired((tenant, col), gen, slot, seq) => {
                let Some(meta) = self.cols.get(&(tenant, col)) else {
                    let next = self.next_col_ids.entry(tenant).or_insert(1);
                    *next = (*next).max(col.as_u32().saturating_add(1));
                    return Ok(());
                };
                if meta.generation == gen {
                    self.retired.insert((tenant, col, slot), seq);
                }
            }
            CatalogRow::TimeIndex(_) => {}
        }
        Ok(())
    }
}
