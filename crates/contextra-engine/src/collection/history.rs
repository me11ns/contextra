//! # Modul: collection::history
//!
//! **Zweck:** Lesen und Suchen an einer früheren `CommitSeq` (`B-749f`, `SPEC §11.2`).
//!
//! Die Indizes im RAM kennen nach einem Neustart nur lebende Stände. Historisch wird deshalb
//! **exakt über die Datensätze des Stores** gesucht: Manifest, Text und Vektor werden an der
//! genannten Sequenz gelesen. Was ein Aufrufer sehen darf, entscheidet allein der heutige Stand:
//!
//! - Ein Dokument ist in der Historie nur sichtbar, wenn es heute für ihn sichtbar ist (Rechte,
//!   Löschsperren).
//! - Jeder Löschweg schreibt im selben Commit eine **Verlaufssperre**: die höchste gelöschte
//!   Manifest-Version. Ältere Fassungen bleiben verborgen, auch wenn unter demselben Schlüssel
//!   neu geschrieben wird. Die Versionen zählt der Store über das Löschen hinweg weiter.
//!
//! Kosten je Suche: linear in den heute sichtbaren Dokumenten und deren damaligen Chunks (je
//! Dokument drei Punktlesungen, je Chunk Datensatz und Vektor). Im RAM liegen je Chunk nur
//! Schlüssel, Länge und die Häufigkeit der Suchterme.

use std::collections::BTreeSet;

use bytes::Bytes;
use contextra_ports::StagedOp;
use contextra_store::record::{
    decode_vector_into, record_key, vector_key, ChunkRecord, DocumentManifest, MetadataScalar,
};
use contextra_text::tail::{TextTail, TextTailLimits};
use contextra_text::{analyze_query, Analysis, Bm25Params, CorpusStats, Term};
use contextra_types::{
    ChunkSlot, CommitSeq, ContextraError, DegradedSignal, DocKey, GenerationId, Result, TxId,
};
use roaring::RoaringBitmap;

use crate::apply::metadata::MetadataIndex;
use crate::apply::views::{analyze_text, analyzer_config};
use crate::collection::{CollectionHandle, LoadedDocument, SearchQuery, SearchResponse};
use crate::erasure::driver::marker_key;
use crate::search::scope::Admission;
use crate::search::{
    fuse, HydratedHit, Principal, QueryScope, ScopeOpts, SignalHit, WeightedSignal,
};

const BARRIER_PREFIX: &str = "history-barrier:";
/// Chunks je Block: begrenzt Text und Vektoren, die gleichzeitig im RAM liegen.
const BLOCK: usize = 256;

/// Ein heute sichtbares Dokument in seiner Fassung an der angefragten Sequenz.
struct Past {
    doc_key: DocKey,
    manifest: DocumentManifest,
    /// Heutige Generation und Slots, für die Löschsperre unmittelbar vor der Antwort.
    today: (GenerationId, Vec<ChunkSlot>),
}

/// Zwischenstand der Bewertung; `id` ist die Position im nach Slot sortierten Verzeichnis.
struct Scoring {
    terms: Vec<Term>,
    text: TextTail,
    text_ids: RoaringBitmap,
    vector_hits: Vec<SignalHit>,
    vector_missing: bool,
}

impl CollectionHandle {
    /// Jüngster sichtbarer Stand; Eingang für [`Self::get_at`] und [`Self::search_at`].
    pub fn snapshot_seq(&self) -> Result<CommitSeq> {
        self.ensure_open()?;
        Ok(self.storage.pin_current().commit_seq())
    }

    /// Sequenz des letzten Commits bis `unix_ms` (Unix-Millisekunden, `SPEC §11.3`).
    ///
    /// Die Zuordnung gilt für den ganzen Store und übersteht Neustarts.
    ///
    /// # Errors
    /// `NoStateAtTime`, wenn `unix_ms` vor dem ersten bekannten Commit liegt.
    pub fn seq_as_of(&self, unix_ms: u64) -> Result<CommitSeq> {
        self.ensure_open()?;
        self.storage
            .resolve_time_at(unix_ms)
            .ok_or(ContextraError::NoStateAtTime { unix_ms })
    }

    /// [`Self::get_at`] an [`Self::seq_as_of`].
    ///
    /// # Errors
    /// Wie beide.
    pub async fn get_as_of(
        &self,
        doc_key: &DocKey,
        principal: &Principal,
        opts: ScopeOpts,
        unix_ms: u64,
    ) -> Result<LoadedDocument> {
        let seq = self.seq_as_of(unix_ms)?;
        self.get_at(doc_key, principal, opts, seq).await
    }

    /// [`Self::search_at`] an [`Self::seq_as_of`]; `seq` der Antwort nennt den gelesenen Stand.
    ///
    /// # Errors
    /// Wie beide.
    pub async fn search_as_of(&self, query: SearchQuery, unix_ms: u64) -> Result<SearchResponse> {
        let seq = self.seq_as_of(unix_ms)?;
        self.search_at(query, seq).await
    }

    /// Liest die Fassung eines Dokuments an der Sequenz `seq`.
    ///
    /// Rechte und Löschsperren gelten nach heutigem Stand; Taint nach der gelesenen Fassung.
    ///
    /// # Errors
    /// `InvalidSequenceNumber` für eine noch nicht vergebene Sequenz, `SnapshotExpired`, wenn
    /// die Fassung verworfen wurde, `NotFound`, wenn es das Dokument damals nicht gab oder es
    /// heute nicht sichtbar oder die Fassung gelöscht ist.
    pub async fn get_at(
        &self,
        doc_key: &DocKey,
        principal: &Principal,
        opts: ScopeOpts,
        seq: CommitSeq,
    ) -> Result<LoadedDocument> {
        self.ensure_open()?;
        self.check_tenant(principal)?;
        self.check_seq(seq)?;
        let missing = || ContextraError::NotFound(format!("{doc_key:?}").into());
        let snapshot = self.acquire_consistent_snapshot()?;
        let now = snapshot.pin.seq_no();
        let Some((current, _)) = self
            .read_existing_manifest_at_seq_with_flag(doc_key, now)
            .await?
        else {
            return Err(missing());
        };
        let today = ScopeOpts {
            exclude_tainted: false,
        };
        let scope = self.build_points_scope(snapshot, principal, today, &current.chunk_slots)?;
        let past = self
            .past_version(doc_key, current, &scope, now, seq)
            .await?
            .ok_or_else(missing)?;
        let gen = past.manifest.gen;
        let mut chunks = Vec::with_capacity(past.manifest.chunk_slots.len());
        for block in past.manifest.chunk_slots.chunks(BLOCK) {
            let slots: Vec<_> = block.iter().map(|&slot| (gen, slot)).collect();
            let records = self.records_at(&slots, seq).await?;
            chunks.extend(
                records
                    .into_iter()
                    .filter(|r| !(opts.exclude_tainted && r.flags.tainted)),
            );
        }
        let gated = self.is_gated(&past.today);
        if gated || (chunks.is_empty() && !past.manifest.chunk_slots.is_empty()) {
            return Err(missing());
        }
        Ok(LoadedDocument {
            doc_key: past.doc_key,
            version: past.manifest.version,
            chunks,
            manifest: past.manifest,
        })
    }

    /// Hybrid-Suche am Stand `seq`: Kandidaten, Filter, beide Signale und die Hydration lesen
    /// dieselbe Sequenz (`INV-SEARCH-1`). Rechte und Löschsperren gelten nach heutigem Stand.
    ///
    /// Die Suche ist exakt und linear im sichtbaren Bestand (siehe Modulkommentar); sie hat
    /// keine Frist.
    ///
    /// # Errors
    /// Wie [`Self::search`], dazu `InvalidSequenceNumber` für eine noch nicht vergebene Sequenz,
    /// `SnapshotExpired`, wenn eine benötigte Fassung verworfen wurde, und
    /// `CapabilityUnsupported` für den Relationsfilter.
    pub async fn search_at(&self, query: SearchQuery, seq: CommitSeq) -> Result<SearchResponse> {
        self.ensure_open()?;
        self.validate_query(&query)?;
        self.check_tenant(&query.principal)?;
        self.check_seq(seq)?;
        if query.relation.is_some() {
            return Err(ContextraError::capability_unsupported(
                "search_at.relation",
                "Relationen werden nur am aktuellen Stand gefiltert",
            ));
        }
        let hybrid = query.vector.is_some() && query.text.is_some();
        let _slots = self.acquire_search_slots(hybrid).await?;
        let today = ScopeOpts {
            exclude_tainted: false,
        };
        let scope = match self.admit_scope(&query.principal, today)? {
            Admission::Granted(scope) => scope,
            Admission::Rebuilding(_) => {
                return Ok(SearchResponse {
                    deadline_hit: false,
                    underfilled: false,
                    security_index_rebuilding: true,
                    ..SearchResponse::cut_off(seq, DegradedSignal::Scope)
                })
            }
        };

        let (docs, chunks) = self.past_corpus(&scope, seq).await?;
        let (scoring, degraded_signals) = self.score_past(&query, &docs, &chunks, seq).await?;
        Self::check_degrade_policy(query.degrade_policy, &degraded_signals)?;

        let candidate_k = query.k.saturating_mul(4).max(50);
        let text_hits = text_hits(&scoring, candidate_k)?;
        let fused = fuse(
            query.fusion,
            &[
                WeightedSignal {
                    weight: query.vector_weight,
                    hits: &scoring.vector_hits,
                },
                WeightedSignal {
                    weight: query.text_weight,
                    hits: &text_hits,
                },
            ],
            query.k,
        )?;

        let mut hits = Vec::with_capacity(fused.len());
        for hit in fused {
            let Some(&(gen, slot, doc)) = chunks.get(hit.slot.0 as usize) else {
                return Err(ContextraError::Internal(
                    "Treffer außerhalb des Verzeichnisses".into(),
                ));
            };
            let Some(past) = docs.get(doc) else {
                return Err(ContextraError::Internal("Treffer ohne Dokument".into()));
            };
            // Löschsperre live, unmittelbar vor der Antwort (`INV-DELETE-2`).
            if self.is_gated(&past.today) {
                continue;
            }
            for record in self.records_at(&[(gen, slot)], seq).await? {
                let page = match record.metadata.get("page") {
                    Some(&MetadataScalar::Int(n)) => u32::try_from(n).into_iter().next(),
                    _ => None,
                };
                hits.push(HydratedHit {
                    slot,
                    doc_key: record.doc_key,
                    chunk_index: record.chunk_index,
                    text: record.text,
                    score: hit.score,
                    taint: record.flags.tainted,
                    section_id: record.section_id,
                    source: past.manifest.source.uri.clone(),
                    page,
                });
            }
        }
        Ok(SearchResponse {
            seq,
            hits,
            degraded: !degraded_signals.is_empty(),
            security_index_rebuilding: false,
            deadline_hit: false,
            underfilled: false,
            degraded_signals,
        })
    }

    /// Schreiboperation der Verlaufssperre; gehört in den Commit, der `version` löscht.
    pub(super) async fn history_barrier(&self, doc_key: &DocKey, version: u64) -> Result<StagedOp> {
        let now = self.storage.pin_current();
        let barrier = self.barrier_at(doc_key, now.seq_no()).await?.max(version);
        Ok(StagedOp::KvPut {
            key: self.barrier_key(doc_key)?,
            value: Bytes::copy_from_slice(&barrier.to_le_bytes()),
        })
    }

    fn barrier_key(&self, doc_key: &DocKey) -> Result<Bytes> {
        marker_key(
            &self.install_key,
            BARRIER_PREFIX,
            "history-barrier",
            self.tenant,
            self.col,
            &contextra_types::encode_hex(doc_key.as_bytes()),
        )
    }

    async fn barrier_at(&self, doc_key: &DocKey, seq: u64) -> Result<u64> {
        let key = self.barrier_key(doc_key)?;
        let Some(raw) = self
            .storage
            .get_at_seq_tracked(TxId::new(0), &key, seq)
            .await?
        else {
            return Ok(0);
        };
        let bytes = <[u8; 8]>::try_from(raw.as_ref())
            .map_err(|_| ContextraError::Serialization("Verlaufssperre nicht lesbar".into()))?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Eine Sequenz, die es noch nicht gibt, darf nie als „jetzt“ gelesen werden.
    fn check_seq(&self, seq: CommitSeq) -> Result<()> {
        if seq > self.storage.pin_current().commit_seq() {
            return Err(ContextraError::InvalidSequenceNumber(seq.as_u64()));
        }
        Ok(())
    }

    fn is_gated(&self, (gen, slots): &(GenerationId, Vec<ChunkSlot>)) -> bool {
        slots.iter().any(|&slot| {
            self.erasure_gate
                .is_blocked(self.tenant, self.col, *gen, slot)
        })
    }

    /// Fassung an `seq`, sofern das Dokument heute (`scope`, `now`) ganz sichtbar ist und die
    /// Fassung nicht unter der Verlaufssperre liegt.
    async fn past_version(
        &self,
        doc_key: &DocKey,
        current: DocumentManifest,
        scope: &QueryScope,
        now: u64,
        seq: CommitSeq,
    ) -> Result<Option<Past>> {
        if !scope.principal.allows(&current.acl_labels) {
            return Ok(None);
        }
        let live = self.without_retired(current);
        let visible = live.gen == scope.view.gen
            && !live.chunk_slots.is_empty()
            && live.chunk_slots.iter().all(|&s| scope.contains_slot(s));
        if !visible {
            return Ok(None);
        }
        let Some((manifest, _)) = self
            .read_existing_manifest_at_seq_with_flag(doc_key, seq.as_u64())
            .await?
        else {
            return Ok(None);
        };
        if manifest.version <= self.barrier_at(doc_key, now).await? {
            return Ok(None);
        }
        Ok(Some(Past {
            doc_key: doc_key.clone(),
            manifest,
            today: (live.gen, live.chunk_slots),
        }))
    }

    /// Dokumente und Chunks an `seq`, Chunks nach Slot sortiert (Gleichstand wie in der Suche am
    /// aktuellen Stand). Kandidaten sind nur heute lebende Dokumente: Alles andere bleibt ohnehin
    /// verborgen.
    #[allow(clippy::type_complexity)]
    async fn past_corpus(
        &self,
        scope: &QueryScope,
        seq: CommitSeq,
    ) -> Result<(Vec<Past>, Vec<(GenerationId, ChunkSlot, usize)>)> {
        let keys: Vec<DocKey> = scope.view.state.read().manifests.keys().cloned().collect();
        let now = scope.seq().as_u64();
        let mut docs = Vec::new();
        let mut chunks = Vec::new();
        for doc_key in keys {
            let Some((current, _)) = self
                .read_existing_manifest_at_seq_with_flag(&doc_key, now)
                .await?
            else {
                continue;
            };
            let Some(past) = self
                .past_version(&doc_key, current, scope, now, seq)
                .await?
            else {
                continue;
            };
            let doc = docs.len();
            chunks.extend(
                past.manifest
                    .chunk_slots
                    .iter()
                    .map(|&slot| (past.manifest.gen, slot, doc)),
            );
            docs.push(past);
        }
        chunks.sort_unstable_by_key(|&(gen, slot, _)| (gen.0, slot));
        Ok((docs, chunks))
    }

    /// Datensätze an `seq`. Ein fehlender Datensatz heißt: Die Fassung ist verworfen.
    async fn records_at(
        &self,
        slots: &[(GenerationId, ChunkSlot)],
        seq: CommitSeq,
    ) -> Result<Vec<ChunkRecord>> {
        let mut values = Vec::with_capacity(slots.len());
        for &(gen, slot) in slots {
            let key = record_key(self.tenant, self.col, gen, slot);
            let value = self
                .storage
                .get_at_seq_tracked(TxId::new(0), &key, seq.as_u64())
                .await?
                .ok_or(ContextraError::SnapshotExpired { seq: seq.as_u64() })?;
            values.push(value);
        }
        crate::sealed::decode_records(&self.storage, self.tenant, self.col, values)
            .await?
            .into_iter()
            .collect()
    }

    async fn vector_at(
        &self,
        gen: GenerationId,
        slot: ChunkSlot,
        doc_key: &DocKey,
        seq: CommitSeq,
    ) -> Result<Option<Vec<f32>>> {
        let key = vector_key(self.tenant, self.col, gen, slot);
        let Some(raw) = self
            .storage
            .get_at_seq_tracked(TxId::new(0), &key, seq.as_u64())
            .await?
        else {
            return Ok(None);
        };
        if crate::sealed::is_sealed(&raw) {
            let (_, values) =
                crate::sealed::decode_vector(&self.storage, self.tenant, self.col, doc_key, raw)
                    .await?;
            return Ok(Some(values));
        }
        let mut values = Vec::new();
        decode_vector_into(&raw, &mut values)?;
        Ok(Some(values))
    }

    /// Liest das Verzeichnis blockweise und bewertet Filter, Text und Vektor.
    async fn score_past(
        &self,
        query: &SearchQuery,
        docs: &[Past],
        chunks: &[(GenerationId, ChunkSlot, usize)],
        seq: CommitSeq,
    ) -> Result<(Scoring, BTreeSet<DegradedSignal>)> {
        let candidate_k = query.k.saturating_mul(4).max(50);
        let mut degraded = BTreeSet::new();
        // Nicht bewertbar (Nullvektor, nicht endlich): nur das Signal fällt aus, wie live.
        let vector = query.vector.as_deref().filter(|v| {
            let usable = v.iter().all(|x| x.is_finite()) && v.iter().any(|&x| x != 0.0);
            if !usable {
                degraded.insert(DegradedSignal::Vector);
            }
            usable
        });
        let terms = match query.text.as_deref() {
            Some(text) => match analyze_query(text, &analyzer_config()) {
                Ok(terms) => terms,
                Err(e) => {
                    tracing::warn!(error = %e, "Textsignal übersprungen, Anfrage ungültig");
                    degraded.insert(DegradedSignal::Text);
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        let mut scoring = Scoring {
            terms,
            text: TextTail::new(TextTailLimits {
                max_slots: u32::MAX,
                max_bytes: usize::MAX,
            }),
            text_ids: RoaringBitmap::new(),
            vector_hits: Vec::new(),
            vector_missing: false,
        };

        for (block_no, block) in chunks.chunks(BLOCK).enumerate() {
            let slots: Vec<_> = block.iter().map(|&(gen, slot, _)| (gen, slot)).collect();
            let records = self.records_at(&slots, seq).await?;
            let base = block_no.saturating_mul(BLOCK);
            let mut metadata = MetadataIndex::default();
            let mut allowed = RoaringBitmap::new();
            for (offset, record) in records.iter().enumerate() {
                if query.scope_opts.exclude_tainted && record.flags.tainted {
                    continue;
                }
                let id = u32::try_from(base.saturating_add(offset)).map_err(|_| {
                    ContextraError::InvalidInput("zu viele Chunks für search_at".into())
                })?;
                metadata.insert(ChunkSlot(id), &record.metadata);
                allowed.insert(id);
            }
            if let Some(filter) = &query.filter {
                allowed = metadata
                    .eval(filter, &allowed, &|| false)
                    .ok_or_else(|| ContextraError::Internal("Filter abgebrochen".into()))?;
            }
            for id in &allowed {
                let offset = (id as usize).saturating_sub(base);
                let (Some(record), Some(&(gen, slot, doc))) =
                    (records.get(offset), block.get(offset))
                else {
                    return Err(ContextraError::Internal("Block ohne Datensatz".into()));
                };
                if !scoring.terms.is_empty() {
                    let analysis = analyze_text(&record.text).map_err(|e| {
                        ContextraError::Internal(format!("Textanalyse: {e}").into())
                    })?;
                    // Nur die Suchterme behalten; die Länge bleibt die des ganzen Textes.
                    let analysis = Analysis {
                        terms: analysis
                            .terms
                            .into_iter()
                            .filter(|t| scoring.terms.contains(t))
                            .collect(),
                        ..analysis
                    };
                    scoring
                        .text
                        .insert(ChunkSlot(id), &analysis)
                        .map_err(|e| ContextraError::Internal(format!("Textindex: {e}").into()))?;
                    scoring.text_ids.insert(id);
                }
                let Some(q) = vector else {
                    continue;
                };
                let Some(past) = docs.get(doc) else {
                    return Err(ContextraError::Internal("Chunk ohne Dokument".into()));
                };
                match self.vector_at(gen, slot, &past.doc_key, seq).await? {
                    Some(v) if v.len() == q.len() => scoring.vector_hits.push(SignalHit {
                        slot: ChunkSlot(id),
                        score: cosine(q, &v),
                    }),
                    _ => scoring.vector_missing = true,
                }
            }
            keep_best(&mut scoring.vector_hits, candidate_k);
            tokio::task::yield_now().await;
        }
        if scoring.vector_missing {
            degraded.insert(DegradedSignal::Vector);
        }
        Ok((scoring, degraded))
    }
}

fn text_hits(scoring: &Scoring, k: usize) -> Result<Vec<SignalHit>> {
    let stats = CorpusStats::over(&scoring.text_ids, &[&scoring.text]);
    if scoring.terms.is_empty() || stats.n == 0 {
        return Ok(Vec::new());
    }
    // `PS §6.2`: k1 = 1,2 und b = 0,75.
    let params = Bm25Params { k1: 1.2, b: 0.75 };
    let hits = contextra_text::search::search(
        &[&scoring.text],
        &scoring.terms,
        &scoring.text_ids,
        &stats,
        &params,
        k.min(contextra_text::LOCAL_MAX_SEARCH_K),
    )
    .map_err(|e| ContextraError::Internal(format!("Textsignal: {e}").into()))?;
    Ok(hits
        .into_iter()
        .map(|h| SignalHit {
            slot: h.slot,
            score: h.score,
        })
        .collect())
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut aa, mut bb) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (f64::from(x), f64::from(y));
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa == 0.0 || bb == 0.0 {
        return 0.0;
    }
    dot / (aa.sqrt() * bb.sqrt())
}

/// Die `k` besten, Wert absteigend, Slot aufsteigend.
fn keep_best(hits: &mut Vec<SignalHit>, k: usize) {
    hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.slot.cmp(&b.slot)));
    hits.truncate(k);
}
