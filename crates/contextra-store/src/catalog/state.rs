//! Ein Zustandsautomat für Katalog, Fingerprints, Dokument-Versionen und Slots
//! (ST-05, ST-07, ST-09, ST-27; Zielentwurf B).
//!
//! [`CatalogState::apply_batch`] ist die einzige Mutation. Der WAL-Writer-Aktor nutzt sie über
//! eine [`CatalogTxn`] bei der Zulassung, die Recovery beim Replay. Damit ist der Live-Zustand
//! nach Konstruktion gleich dem Replay-Zustand. Eine Transaktion wird ganz oder gar nicht
//! übernommen: Scheitert eine Operation, rollt `Drop` alle vorherigen zurück.

use super::key::CatalogKey;
use super::kv::{CatalogRow, ChangedRow, CollectionRow};
use crate::record::{
    catalog_key, decode_catalog_key, decode_manifest_key, decode_record_key, manifest_key,
};
use bytes::Bytes;
use contextra_ports::WalOp;
use contextra_types::{
    CatalogColId, ChunkSlot, CollectionName, CommitSeq, ContextraError, DocKey, GenerationId,
    Result, TenantId,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

type ColKey = (TenantId, CatalogColId);
type DocMapKey = (TenantId, CatalogColId, DocKey);
type SlotKey = (TenantId, CatalogColId, ChunkSlot);

/// Zustand einer Collection in ihrer aktiven Generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColMeta {
    pub generation: GenerationId,
    pub next_slot: u32,
    /// Gebundener Embedding-Fingerprint `(dim, bytes)`.
    pub fingerprint: Option<(u32, Vec<u8>)>,
    /// Höchste Version aller je ausgeblendeten Quellen (`D-222` Nr. 2). Neue Dokumente beginnen
    /// darüber; sonst kehrte nach der Bereinigung eine gelöschte Version zurück (ABA, `D-83`),
    /// ohne dass der Katalog dafür Dokumentschlüssel behalten müsste.
    ///
    /// Steigt beim Ausblenden, nicht erst bei der Bereinigung: So ändert nur ein Commit die
    /// Collection-Zeile, und zu einer Sequenz gibt es nie zwei Fassungen (`B-585`).
    pub version_floor: u64,
}

impl Default for ColMeta {
    fn default() -> Self {
        Self {
            generation: GenerationId::INITIAL,
            next_slot: 0,
            fingerprint: None,
            version_floor: 0,
        }
    }
}

/// Lebenszustand einer Quelle (Dokument) im Tombstone-Manifest (`D-158`, `B-20`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SourceState {
    /// Manifest vorhanden, Chunks sichtbar.
    Active,
    /// Per `delete` weich gelöscht: Manifest weg, Slots noch physisch vorhanden.
    Retired,
    /// Physisch entfernt (`erase(…, Purged)`) oder nie vorhanden.
    #[default]
    Purged,
}

/// Stand einer Quelle: Zustand, letzte vergebene Version (zählt auch nach einem Delete weiter,
/// ABA-Schutz `D-83`) sowie alle Slots, die die Quelle seit dem letzten `Purged` in `gen` belegt
/// hat. Damit findet `erase` auch nach `delete` alle Reste (`D-158`, `B-20`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocState {
    pub state: SourceState,
    pub version: u64,
    pub gen: GenerationId,
    pub slots: BTreeSet<ChunkSlot>,
}

impl Default for DocState {
    fn default() -> Self {
        Self {
            state: SourceState::Purged,
            version: 0,
            gen: GenerationId::INITIAL,
            slots: BTreeSet::new(),
        }
    }
}

impl DocState {
    /// `true`, solange das Manifest existiert.
    pub fn present(&self) -> bool {
        self.state == SourceState::Active
    }
}

/// Öffentliche Sicht auf den Quellendatensatz (`B-20`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRecord {
    /// Lebenszustand.
    pub state: SourceState,
    /// Letzte vergebene Manifestversion.
    pub version: u64,
    /// Generation, in der die Slots liegen.
    pub gen: GenerationId,
    /// Alle seit dem letzten `Purged` belegten Slots (aufsteigend).
    pub slots: Vec<ChunkSlot>,
}

impl From<DocState> for SourceRecord {
    fn from(d: DocState) -> Self {
        Self {
            state: d.state,
            version: d.version,
            gen: d.gen,
            slots: d.slots.into_iter().collect(),
        }
    }
}

/// Liest Generation, Slots und Version eines Manifests, sofern es ein kodiertes `DocumentManifest`
/// (`0x01`) oder `SealedDocumentManifest` (`0x82`) ist.
///
/// Opake Nutzlasten (ohne Versionsbyte) tragen keine Slots; ein Manifest mit Versionsbyte muss
/// strikt dekodierbar sein, sonst scheitert der Commit.
fn manifest_fields(bytes: &[u8]) -> Result<Option<(GenerationId, Vec<ChunkSlot>, u64)>> {
    match bytes.first().copied() {
        Some(crate::record::DOC_MANIFEST_VERSION) => {
            let m = crate::record::DocumentManifest::decode(bytes)?;
            Ok(Some((m.gen, m.chunk_slots, m.version)))
        }
        Some(crate::record::SEALED_MANIFEST_VERSION) => {
            let m = crate::record::SealedDocumentManifest::decode(bytes)?;
            Ok(Some((m.gen, m.chunk_slots, m.version)))
        }
        _ => Ok(None),
    }
}

/// Systemschlüssel einer Collection außerhalb von Record und Manifest.
enum ColMetaKey {
    Fingerprint,
    Generation,
}

/// Dekodiert `t:{tenant}:c:{col}:fp` bzw. `:gen`.
fn decode_col_meta_key(key: &[u8]) -> Option<(ColKey, ColMetaKey)> {
    let Ok(s) = std::str::from_utf8(key) else {
        return None;
    };
    let (t, rest) = s.strip_prefix("t:")?.split_once(":c:")?;
    let (c, kind) = if let Some(c) = rest.strip_suffix(":fp") {
        (c, ColMetaKey::Fingerprint)
    } else {
        (rest.strip_suffix(":gen")?, ColMetaKey::Generation)
    };
    match (t.parse::<u64>(), c.parse::<u32>()) {
        (Ok(t), Ok(c)) => Some(((TenantId(t), CatalogColId(c)), kind)),
        _ => None,
    }
}

/// Schlüssel des gebundenen Fingerprints einer Collection.
pub(crate) fn fingerprint_key(tenant: TenantId, col: CatalogColId) -> Bytes {
    Bytes::from(format!("t:{}:c:{}:fp", tenant.as_u64(), col.as_u32()).into_bytes())
}

/// Datensätze und Retires gelten nur in der aktuellen Generation (ST-10).
fn require_current_gen(meta: &ColMeta, gen: GenerationId) -> Result<()> {
    if gen == meta.generation {
        return Ok(());
    }
    Err(ContextraError::invalid_input(format!(
        "slot op for generation {} but collection is at {}",
        gen.as_u64(),
        meta.generation.as_u64()
    )))
}

/// Schlüssel der aktiven Generation; Wert `gen_le64 || next_slot_le32` (ST-09).
pub(crate) fn generation_key(tenant: TenantId, col: CatalogColId) -> Bytes {
    Bytes::from(format!("t:{}:c:{}:gen", tenant.as_u64(), col.as_u32()).into_bytes())
}

/// Wert zu [`generation_key`].
pub(crate) fn generation_value(generation: GenerationId, next_slot: u32) -> Bytes {
    let mut v = Vec::with_capacity(12);
    v.extend_from_slice(&generation.as_u64().to_le_bytes());
    v.extend_from_slice(&next_slot.to_le_bytes());
    Bytes::from(v)
}

/// `true`, wenn `key` ein Generationsschlüssel `t:{tenant}:c:{col}:gen` ist (`B-599`).
pub(crate) fn is_generation_key(key: &[u8]) -> bool {
    matches!(decode_col_meta_key(key), Some((_, ColMetaKey::Generation)))
}

/// Aktive Generation und letzte `cutover_seq` je Collection (`B-599`).
pub(crate) type GenerationSnapshot = BTreeMap<(TenantId, CatalogColId), (GenerationId, CommitSeq)>;

/// Mit der Compaction geteilter [`GenerationSnapshot`].
///
/// Reine Blattsperre (`parking_lot::RwLock`), nie über `.await` gehalten.
pub(crate) type ActiveGenerations = Arc<parking_lot::RwLock<GenerationSnapshot>>;

/// Ersetzt den geteilten Stand unter kurzer Blattsperre (`B-599`). Der Aufrufer liefert nur
/// dauerhafte und sichtbare Cutover: Die Compaction verwirft danach die alte Generation.
pub(crate) fn sync_active_generations(target: &ActiveGenerations, snapshot: GenerationSnapshot) {
    *target.write() = snapshot;
}

/// `true`, wenn der Schlüssel dem Store gehört (Katalog, Record, Manifest, `:fp`, `:gen`).
/// Rohe `KvPut`/`KvDelete` darauf sind verboten (ST-04); die Prüfung nutzt dieselben
/// Decoder wie [`CatalogState::apply`].
pub(crate) fn is_system_key(key: &[u8]) -> bool {
    crate::catalog::key::is_reserved(key)
        || decode_catalog_key(key).is_some()
        || decode_record_key(key).is_some()
        || decode_manifest_key(key).is_some()
        || decode_col_meta_key(key).is_some()
}

fn not_found(tenant: TenantId, col: CatalogColId) -> ContextraError {
    ContextraError::NotFound(
        format!(
            "collection t:{}:c:{} does not exist",
            tenant.as_u64(),
            col.as_u32()
        )
        .into(),
    )
}

fn bad_value(what: &str) -> ContextraError {
    ContextraError::Serialization(format!("invalid {what} value").into())
}

/// Katalogzustand des Aktors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogState {
    names: BTreeMap<(TenantId, CollectionName), CatalogColId>,
    cols: BTreeMap<ColKey, ColMeta>,
    docs: BTreeMap<DocMapKey, DocState>,
    /// Retirete Slots der aktiven Generation mit der Sequenz ihres Retire-Commits; über den
    /// Zeitindex ergibt sie den Beginn der Löschfrist (`INV-DELETE-5`). Ein Generationswechsel
    /// leert sie.
    retired: BTreeMap<SlotKey, CommitSeq>,
    /// Abgeleitet aus `names`: nächste freie `CatalogColId` je Mandant.
    next_col_ids: BTreeMap<TenantId, u32>,
    /// Sequenz des letzten `CompactCutover` je Collection (`B-599`).
    cutover_seqs: CutoverSeqs,
    changed: ChangedKeys,
}

/// Sequenz des letzten `CompactCutover` je Collection (`B-599`). Nicht Teil der
/// Katalog-KV-Zeilen; beim Öffnen konservativ auf `applied_seq` gesetzt. Für den Vergleich
/// zweier Stände ohne Bedeutung.
#[derive(Debug, Clone, Default)]
struct CutoverSeqs(BTreeMap<ColKey, CommitSeq>);

impl PartialEq for CutoverSeqs {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for CutoverSeqs {}

/// Zeilen, die sich seit der letzten Flush-Barriere geändert haben, mit der Sequenz der letzten
/// Änderung. Für den Vergleich zweier Stände ohne Bedeutung.
#[derive(Debug, Clone, Default)]
struct ChangedKeys {
    rows: BTreeMap<CatalogKey, CommitSeq>,
    /// Mandanten, deren `CatalogColId`-Hochwassermarke seit dem letzten Flush gestiegen ist
    /// (`B-566`).
    next_col_ids: BTreeMap<TenantId, CommitSeq>,
}

impl PartialEq for ChangedKeys {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for ChangedKeys {}

enum Undo {
    Name((TenantId, CollectionName), Option<CatalogColId>),
    Col(ColKey, Option<ColMeta>),
    Doc(DocMapKey, Option<DocState>),
    RetiredInserted(SlotKey),
    /// Slots, die der Wechsel weg von dieser Generation gegenstandslos macht.
    RetiredRemoved(GenerationId, Vec<(SlotKey, CommitSeq)>),
    /// Vorherige `cutover_seq` einer Collection vor einem Generationswechsel (`B-599`).
    Cutover(ColKey, Option<CommitSeq>),
    /// Entfernte `cutover_seq` einer gedroppten Collection (`AP6`).
    CutoverRemoved(ColKey, CommitSeq),
    NextColId(TenantId, Option<u32>),
}

mod apply;

/// Transaktion über [`CatalogState`]; hält eine Rückgängig-Liste.
pub(crate) struct CatalogTxn<'a> {
    state: &'a mut CatalogState,
    undo: Vec<Undo>,
    /// Je Batch höchstens eine Manifest-Operation pro Dokument (ST-04).
    docs_in_batch: BTreeSet<DocMapKey>,
    committed: bool,
}

impl CatalogTxn<'_> {
    /// Lesender Zugriff auf den Zustand inklusive der bisherigen Operationen.
    pub(crate) fn state(&self) -> &CatalogState {
        self.state
    }

    /// Übernimmt alle Operationen als Stand von `seq`.
    pub(crate) fn commit(mut self, seq: CommitSeq) {
        self.committed = true;
        let state = &mut *self.state;
        for undo in &self.undo {
            let mut mark = |key| {
                state.changed.rows.insert(key, seq);
            };
            match undo {
                Undo::Col(col, _) => mark(CatalogKey::Collection(*col)),
                Undo::Doc((tenant, col, doc_key), _) => {
                    mark(CatalogKey::Source((*tenant, *col), doc_key.clone()));
                }
                Undo::RetiredInserted((tenant, col, slot)) => {
                    let col = (*tenant, *col);
                    state.retired.insert((col.0, col.1, *slot), seq);
                    // Ausblenden prüft gegen die aktive Generation, die Collection gibt es also.
                    if let Some(meta) = state.cols.get(&col) {
                        let key = CatalogKey::Retired(col, meta.generation, *slot);
                        state.changed.rows.insert(key, seq);
                    }
                }
                Undo::RetiredRemoved(gen, slots) => {
                    for ((tenant, col, slot), _) in slots {
                        mark(CatalogKey::Retired((*tenant, *col), *gen, *slot));
                    }
                }
                Undo::Cutover(col, _) => {
                    state.cutover_seqs.0.insert(*col, seq);
                }
                Undo::NextColId(tenant, _) => {
                    state.changed.next_col_ids.insert(*tenant, seq);
                }
                // Der Name steht in der Collection-Zeile.
                Undo::Name(..) | Undo::CutoverRemoved(..) => {}
            }
        }
    }

    fn set_name(&mut self, key: (TenantId, CollectionName), val: Option<CatalogColId>) {
        let old = match val {
            Some(v) => self.state.names.insert(key.clone(), v),
            None => self.state.names.remove(&key),
        };
        self.undo.push(Undo::Name(key, old));
    }

    fn set_col(&mut self, key: ColKey, val: ColMeta) {
        let old = self.state.cols.insert(key, val);
        self.undo.push(Undo::Col(key, old));
    }

    fn set_doc(&mut self, key: DocMapKey, val: DocState) {
        let old = self.state.docs.insert(key.clone(), val);
        self.undo.push(Undo::Doc(key, old));
    }

    fn existing_col(&self, tenant: TenantId, col: CatalogColId) -> Result<ColMeta> {
        self.state
            .cols
            .get(&(tenant, col))
            .cloned()
            .ok_or_else(|| not_found(tenant, col))
    }

    /// Einzige Mutation des Katalogzustands.
    pub(crate) fn apply(&mut self, op: &WalOp) -> Result<()> {
        match op {
            WalOp::KvPut { key, value } => self.apply_kv_put(key, value),
            WalOp::KvDelete { key } => self.apply_kv_delete(key),
            WalOp::PutRecord {
                tenant,
                col,
                gen,
                slot,
                ..
            } => self.apply_put_record(*tenant, *col, *gen, *slot),
            WalOp::PutVector {
                tenant,
                col,
                slot,
                dim,
                values,
            } => self.apply_put_vector(*tenant, *col, *slot, *dim, values),
            WalOp::PutSealedVector {
                tenant,
                col,
                slot,
                dim,
                sealed_bytes,
            } => self.apply_put_sealed_vector(*tenant, *col, *slot, *dim, sealed_bytes),
            WalOp::Retire {
                tenant,
                col,
                gen,
                slot,
            } => self.apply_retire(*tenant, *col, *gen, *slot),
            WalOp::PutManifest {
                tenant,
                col,
                expected_version,
                doc_key,
                manifest_bytes,
            } => self.apply_put_manifest(*tenant, *col, *expected_version, doc_key, manifest_bytes),
            WalOp::DropCollection { tenant, col } => self.apply_drop_collection(*tenant, *col),
        }
    }

    fn apply_put_record(
        &mut self,
        tenant: TenantId,
        col: CatalogColId,
        gen: GenerationId,
        slot: ChunkSlot,
    ) -> Result<()> {
        let mut meta = self.existing_col(tenant, col)?;
        require_current_gen(&meta, gen)?;
        if slot.as_u32() < meta.next_slot {
            return Err(ContextraError::invalid_input(format!(
                "PutRecord slot {} below next_slot {}",
                slot.as_u32(),
                meta.next_slot
            )));
        }
        meta.next_slot = slot.as_u32().checked_add(1).ok_or_else(|| {
            ContextraError::limit_exceeded(u32::MAX as usize, "ChunkSlot u32 overflow")
        })?;
        self.set_col((tenant, col), meta);
        Ok(())
    }

    fn apply_put_vector(
        &mut self,
        tenant: TenantId,
        col: CatalogColId,
        slot: ChunkSlot,
        dim: u32,
        values: &[f32],
    ) -> Result<()> {
        let meta = self.existing_col(tenant, col)?;
        let bound = meta.fingerprint.as_ref().map(|(d, _)| *d);
        if bound != Some(dim) || values.len() != dim as usize {
            return Err(ContextraError::EmbeddingDimensionMismatch {
                expected: bound.unwrap_or(0) as usize,
                got: values.len(),
            });
        }
        if slot.as_u32() >= meta.next_slot {
            return Err(ContextraError::invalid_input(
                "PutVector for unallocated slot",
            ));
        }
        Ok(())
    }

    fn apply_put_sealed_vector(
        &mut self,
        tenant: TenantId,
        col: CatalogColId,
        slot: ChunkSlot,
        dim: u32,
        sealed_bytes: &[u8],
    ) -> Result<()> {
        let meta = self.existing_col(tenant, col)?;
        let bound = meta.fingerprint.as_ref().map(|(d, _)| *d);
        if bound != Some(dim) {
            return Err(ContextraError::EmbeddingDimensionMismatch {
                expected: bound.unwrap_or(0) as usize,
                got: dim as usize,
            });
        }
        if slot.as_u32() >= meta.next_slot {
            return Err(ContextraError::invalid_input(
                "PutSealedVector for unallocated slot",
            ));
        }
        crate::record::decode_sealed_value(sealed_bytes)?;
        Ok(())
    }

    fn apply_retire(
        &mut self,
        tenant: TenantId,
        col: CatalogColId,
        gen: GenerationId,
        slot: ChunkSlot,
    ) -> Result<()> {
        let meta = self.existing_col(tenant, col)?;
        require_current_gen(&meta, gen)?;
        let key = (tenant, col, slot);
        if slot.as_u32() >= meta.next_slot || self.state.retired.contains_key(&key) {
            return Err(ContextraError::invalid_input(format!(
                "Retire slot {} for t:{}:c:{} is not live (next_slot {})",
                slot.as_u32(),
                tenant.as_u64(),
                col.as_u32(),
                meta.next_slot
            )));
        }
        // Die Sequenz steht erst bei `commit` fest.
        self.state.retired.insert(key, CommitSeq::ZERO);
        self.undo.push(Undo::RetiredInserted(key));
        Ok(())
    }

    fn apply_put_manifest(
        &mut self,
        tenant: TenantId,
        col: CatalogColId,
        expected_version: Option<u64>,
        doc_key: &DocKey,
        manifest_bytes: &[u8],
    ) -> Result<()> {
        self.existing_col(tenant, col)?;
        let key = (tenant, col, doc_key.clone());
        self.claim_doc(&key)?;
        let cur = self.state.doc(tenant, col, doc_key);
        let current = cur.present().then_some(cur.version);
        if current != expected_version {
            return Err(ContextraError::Conflict(
                format!(
                    "FCW manifest version mismatch on t:{}:c:{}:dm: expected {:?}, current {:?}",
                    tenant.as_u64(),
                    col.as_u32(),
                    expected_version,
                    current
                )
                .into(),
            ));
        }
        let mut version = self.state.next_version(tenant, col, doc_key);
        let mut slots = cur.slots;
        let mut gen = cur.gen;
        if let Some((m_gen, m_slots, m_version)) = manifest_fields(manifest_bytes)? {
            // Das Manifest trägt die bei der Zulassung vergebene Version. Nach einem
            // Absturz zwischen WAL-Schnitt und Snapshot kennt der Replay die Quelle noch,
            // die Zulassung hatte sie schon vergessen; beide müssen gleich zählen.
            version = version.max(m_version);
            if m_gen != gen {
                // Slots einer anderen Generation sind mit dem Wechsel gegenstandslos.
                slots.clear();
                gen = m_gen;
            }
            slots.extend(m_slots);
        }
        self.set_doc(
            key,
            DocState {
                state: SourceState::Active,
                version,
                gen,
                slots,
            },
        );
        Ok(())
    }

    fn apply_drop_collection(&mut self, tenant: TenantId, col: CatalogColId) -> Result<()> {
        let col_key = (tenant, col);
        let old_meta = self
            .state
            .cols
            .remove(&col_key)
            .ok_or_else(|| not_found(tenant, col))?;
        self.undo.push(Undo::Col(col_key, Some(old_meta.clone())));

        let matching_name = self
            .state
            .names
            .iter()
            .find_map(|((t, name), &c)| (*t == tenant && c == col).then(|| name.clone()));
        if let Some(name) = matching_name {
            self.set_name((tenant, name), None);
        }

        // Alle Quellen dieser Collection entfernen; `next_col_ids` bleibt strikt unverändert
        // (kein ABA bei Neuanlage gleichen Namens).
        let doc_keys: Vec<DocMapKey> = self
            .state
            .docs
            .keys()
            .filter(|(t, c, _)| *t == tenant && *c == col)
            .cloned()
            .collect();
        for dk in doc_keys {
            if let Some(prev) = self.state.docs.remove(&dk) {
                self.undo.push(Undo::Doc(dk, Some(prev)));
            }
        }

        // Alle retirten Slots der aktiven Generation entfernen.
        let removed_retired: Vec<(SlotKey, CommitSeq)> = self
            .state
            .retired
            .range((tenant, col, ChunkSlot(0))..=(tenant, col, ChunkSlot(u32::MAX)))
            .map(|(k, s)| (*k, *s))
            .collect();
        for (k, _) in &removed_retired {
            self.state.retired.remove(k);
        }
        if !removed_retired.is_empty() {
            self.undo
                .push(Undo::RetiredRemoved(old_meta.generation, removed_retired));
        }

        if let Some(prev_cutover) = self.state.cutover_seqs.0.remove(&col_key) {
            self.undo.push(Undo::CutoverRemoved(col_key, prev_cutover));
        }
        Ok(())
    }

    fn claim_doc(&mut self, key: &DocMapKey) -> Result<()> {
        if !self.docs_in_batch.insert(key.clone()) {
            return Err(ContextraError::invalid_input(
                "batch contains more than one manifest operation for the same document",
            ));
        }
        Ok(())
    }

    fn apply_kv_put(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if let Some((tenant, name)) = decode_catalog_key(key) {
            let arr = <[u8; 4]>::try_from(value).map_err(|_| bad_value("catalog"))?;
            let id = CatalogColId(u32::from_le_bytes(arr));
            if id.as_u32() == 0 || id.as_u32() == u32::MAX {
                return Err(bad_value("catalog"));
            }
            if let Some(existing) = self.state.names.get(&(tenant, name.clone())) {
                return if *existing == id {
                    Ok(())
                } else {
                    Err(bad_value("catalog"))
                };
            }
            if self.state.cols.contains_key(&(tenant, id)) {
                return Err(bad_value("catalog"));
            }
            self.set_name((tenant, name), Some(id));
            self.set_col((tenant, id), ColMeta::default());
            let next = self.state.next_col_ids.get(&tenant).copied();
            if next.unwrap_or(1) <= id.as_u32() {
                self.state
                    .next_col_ids
                    .insert(tenant, id.as_u32().saturating_add(1));
                self.undo.push(Undo::NextColId(tenant, next));
            }
            return Ok(());
        }
        if let Some(((tenant, col), kind)) = decode_col_meta_key(key) {
            let mut meta = self.existing_col(tenant, col)?;
            match kind {
                ColMetaKey::Fingerprint => {
                    let (dim, fp) = value
                        .split_first_chunk::<4>()
                        .ok_or_else(|| bad_value("fingerprint"))?;
                    let dim = u32::from_le_bytes(*dim);
                    if dim == 0 || meta.fingerprint.is_some() {
                        return Err(bad_value("fingerprint"));
                    }
                    meta.fingerprint = Some((dim, fp.to_vec()));
                }
                ColMetaKey::Generation => {
                    let (generation, rest) = value
                        .split_first_chunk::<8>()
                        .ok_or_else(|| bad_value("generation"))?;
                    let next = <[u8; 4]>::try_from(rest).map_err(|_| bad_value("generation"))?;
                    let generation = GenerationId(u64::from_le_bytes(*generation));
                    if generation <= meta.generation {
                        return Err(bad_value("generation"));
                    }
                    let old_generation = std::mem::replace(&mut meta.generation, generation);
                    meta.next_slot = u32::from_le_bytes(next);
                    // Die Sequenz steht erst bei `commit` fest.
                    let prev_cutover = self
                        .state
                        .cutover_seqs
                        .0
                        .insert((tenant, col), CommitSeq::ZERO);
                    self.undo.push(Undo::Cutover((tenant, col), prev_cutover));
                    let removed: Vec<(SlotKey, CommitSeq)> = self
                        .state
                        .retired
                        .range((tenant, col, ChunkSlot(0))..=(tenant, col, ChunkSlot(u32::MAX)))
                        .map(|(key, seq)| (*key, *seq))
                        .collect();
                    for (k, _) in &removed {
                        self.state.retired.remove(k);
                    }
                    self.undo
                        .push(Undo::RetiredRemoved(old_generation, removed));
                }
            }
            self.set_col((tenant, col), meta);
            return Ok(());
        }
        if decode_record_key(key).is_some() || decode_manifest_key(key).is_some() {
            return Err(ContextraError::invalid_input(
                "record and manifest keys are written only via PutRecord/PutManifest",
            ));
        }
        Ok(())
    }

    fn apply_kv_delete(&mut self, key: &[u8]) -> Result<()> {
        if let Some((tenant, col, doc_key)) = decode_manifest_key(key) {
            let mk = (tenant, col, doc_key);
            self.claim_doc(&mk)?;
            let cur = self.state.doc(mk.0, mk.1, &mk.2);
            if !cur.present() {
                return Err(ContextraError::invalid_input(
                    "manifest delete of absent document",
                ));
            }
            let mut meta = self.existing_col(mk.0, mk.1)?;
            if meta.version_floor < cur.version {
                meta.version_floor = cur.version;
                self.set_col((mk.0, mk.1), meta);
            }
            self.set_doc(
                mk,
                DocState {
                    state: SourceState::Retired,
                    ..cur
                },
            );
            return Ok(());
        }
        if let Some((tenant, name)) = decode_catalog_key(key) {
            if self.state.names.contains_key(&(tenant, name.clone())) {
                self.set_name((tenant, name), None);
            }
            return Ok(());
        }
        if is_system_key(key) {
            return Err(ContextraError::invalid_input(
                "system keys other than manifests cannot be deleted",
            ));
        }
        Ok(())
    }
}

impl Drop for CatalogTxn<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        while let Some(u) = self.undo.pop() {
            match u {
                Undo::Name(k, Some(v)) => {
                    self.state.names.insert(k, v);
                }
                Undo::Name(k, None) => {
                    self.state.names.remove(&k);
                }
                Undo::Col(k, Some(v)) => {
                    self.state.cols.insert(k, v);
                }
                Undo::Col(k, None) => {
                    self.state.cols.remove(&k);
                }
                Undo::Doc(k, Some(v)) => {
                    self.state.docs.insert(k, v);
                }
                Undo::Doc(k, None) => {
                    self.state.docs.remove(&k);
                }
                Undo::RetiredInserted(k) => {
                    self.state.retired.remove(&k);
                }
                Undo::RetiredRemoved(_, ks) => self.state.retired.extend(ks),
                Undo::Cutover(k, Some(v)) => {
                    self.state.cutover_seqs.0.insert(k, v);
                }
                Undo::Cutover(k, None) => {
                    self.state.cutover_seqs.0.remove(&k);
                }
                Undo::CutoverRemoved(k, v) => {
                    self.state.cutover_seqs.0.insert(k, v);
                }
                Undo::NextColId(t, Some(v)) => {
                    self.state.next_col_ids.insert(t, v);
                }
                Undo::NextColId(t, None) => {
                    self.state.next_col_ids.remove(&t);
                }
            }
        }
    }
}

/// Bausteine der Aktor-Zulassung, die Ops für den Katalogzustand erzeugen.
pub(crate) fn catalog_put(tenant: TenantId, name: &CollectionName, id: CatalogColId) -> WalOp {
    WalOp::KvPut {
        key: catalog_key(tenant, name.as_str()),
        value: Bytes::copy_from_slice(&id.as_u32().to_le_bytes()),
    }
}

/// `KvDelete` eines Dokument-Manifests.
pub(crate) fn manifest_delete(tenant: TenantId, col: CatalogColId, doc_key: &DocKey) -> WalOp {
    WalOp::KvDelete {
        key: manifest_key(tenant, col, doc_key),
    }
}

#[cfg(test)]
mod tests;
