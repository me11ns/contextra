//! Gemeinsame Segment-Konstanten (`D-98`, `D-99`) und der einfache CRC-Rahmen der
//! `VisTable`-Snapshots. Vektor-, Text- und Sichtbarkeitssegmente liegen im Container
//! [`crate::csg2`] (`WPS-02`, `store_format` 8); das Altformat `CVSG`/`CTSG` ist entfernt.

use contextra_types::{ContextraError, Result};

/// Maximale Dateigröße für G3-Neuschreiben (`D-98`, Default 64 MiB).
pub const DEFAULT_MAX_REWRITE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Standardgröße der Neuschreib-Reserve `RESERVE` für `Standard`/`Regulated`
/// (`INV-ENOSPC-1`: [`contextra_types::ERASE_RESERVE_MIN_BASE`], 264 MiB; die frühere Formel
/// `2 × max_rewrite_file_bytes` = 128 MiB unterschritt die SPEC-Untergrenze).
///
/// Die Datei `RESERVE` legt `LsmConfig::erase_reserve_bytes` an (Default `0` = aus); der Wert
/// dient zugleich als Platzschwelle für die Rückkehr aus `ReadOnlyDegraded`.
pub const DEFAULT_ERASE_RESERVE_BYTES: u64 = contextra_types::ERASE_RESERVE_MIN_BASE;

/// Mindest-Reserve je Profil (`INV-ENOSPC-1`, `D-192`): `Micro` 20, `Edge` 72, sonst 264 MiB.
#[must_use]
pub const fn erase_reserve_min_bytes(profile: contextra_types::DeploymentProfile) -> u64 {
    match profile {
        contextra_types::DeploymentProfile::Micro => contextra_types::ERASE_RESERVE_MIN_MICRO,
        contextra_types::DeploymentProfile::Edge => contextra_types::ERASE_RESERVE_MIN_EDGE,
        contextra_types::DeploymentProfile::Standard
        | contextra_types::DeploymentProfile::Regulated => contextra_types::ERASE_RESERVE_MIN_BASE,
    }
}

/// Standard-Bündelungsfenster für `erase`-Dateineuschreiben (`D-99`).
pub const DEFAULT_ERASE_REWRITE_WINDOW_SECS: u64 = 5;

/// Wählt unter `flush_mutex` einen eindeutigen Segment-Dateinamen, der weder im aktuellen
/// Manifest steht, noch im Datenverzeichnis existiert, noch in `pending-delete.list` vorkommt.
pub(crate) async fn choose_unique_segment_name(
    io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    counter: &std::sync::atomic::AtomicU64,
    manifest_names: &std::collections::BTreeSet<String>,
    pending_names: &std::collections::BTreeSet<String>,
    mut format_candidate: impl FnMut(u32) -> String,
) -> Result<String> {
    for _ in 0..1_000_000 {
        let raw = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let n = u32::try_from(raw % 1_000_000).unwrap_or(0);
        let candidate = format_candidate(n);
        if manifest_names.contains(&candidate) || pending_names.contains(&candidate) {
            continue;
        }
        if !io.exists(&data_dir.join(&candidate)).await? {
            return Ok(candidate);
        }
    }
    Err(ContextraError::Storage(
        "kein freier Segment-Dateiname im 1M-Namensraum gefunden".into(),
    ))
}

#[cfg(test)]
mod reserve_tests {
    use super::*;
    use contextra_types::DeploymentProfile as P;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn reserve_je_profil_entspricht_inv_enospc_1() {
        assert_eq!(erase_reserve_min_bytes(P::Micro), 20 * MIB);
        assert_eq!(erase_reserve_min_bytes(P::Edge), 72 * MIB);
        assert_eq!(erase_reserve_min_bytes(P::Standard), 264 * MIB);
        assert_eq!(erase_reserve_min_bytes(P::Regulated), 264 * MIB);
        assert_eq!(
            DEFAULT_ERASE_RESERVE_BYTES,
            erase_reserve_min_bytes(P::Standard)
        );
    }

    #[test]
    fn standard_reserve_deckt_zwei_neuschreib_dateien() {
        const { assert!(DEFAULT_ERASE_RESERVE_BYTES >= 2 * DEFAULT_MAX_REWRITE_FILE_BYTES) };
    }
}

/// Welche Sichten eine `FlushBarrier` einfriert (WPS-04).
#[cfg(not(contextra_loom))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewFreeze {
    /// Vollstand über [`contextra_ports::CommitApplier::freeze_at`] (erster Flush oder neue Kette).
    Full,
    /// Nur Änderungen in `(since, cut_seq]` über [`contextra_ports::CommitApplier::freeze_delta`].
    DeltaSince(contextra_types::CommitSeq),
}

/// Minimale Zielbeschreibung für [`write_fused_artifacts`], damit `erasure` und `lsm`
/// dieselbe Segment-Schreiblogik ohne Aufwärtskante teilen.
#[cfg(not(contextra_loom))]
pub(crate) struct SegmentWriteTarget<'a> {
    pub(crate) io: &'a crate::io_seam::StoreIo,
    pub(crate) data_dir: &'a std::path::Path,
    pub(crate) segment_counter: &'a std::sync::atomic::AtomicU64,
    pub(crate) key_manager: Option<&'a contextra_crypto::KeyManager>,
}

/// Segmentstand, an den ein Flush anknüpft (WPS-04).
#[cfg(not(contextra_loom))]
#[derive(Default)]
pub(crate) struct ChainBase {
    /// Artefakte des letzten `FusedFlush` (leer bei neuer Kette).
    artifacts: crate::manifest::FusedFlushArtifacts,
    /// `Some(S)`: Die Kette bildet den vollständigen Stand bis `S` ab; der Flush schreibt nur
    /// `(S, cut]` und hängt an. `None`: neue Kette aus dem Vollstand.
    since: Option<contextra_types::CommitSeq>,
}

#[cfg(not(contextra_loom))]
impl ChainBase {
    /// Segmentstand des Manifests, an den der nächste Flush anknüpft.
    pub(crate) fn from_manifest(manifest: &crate::manifest::Manifest) -> Self {
        let st = manifest.state();
        match st.restorable_views_seq() {
            Some(s) => Self {
                artifacts: st.latest_artifacts().clone(),
                since: Some(s),
            },
            None => Self::default(),
        }
    }

    /// Freeze-Art für die `FlushBarrier`: Delta seit `S` oder Vollstand bei neuer Kette.
    pub(crate) fn view_freeze(&self) -> ViewFreeze {
        self.since.map_or(ViewFreeze::Full, ViewFreeze::DeltaSince)
    }
}

/// Schreibt die Segmente eines Flushs. Auch der Purge-Flush (`erase_wal_cut`) nutzt das:
/// Er schneidet das WAL, also müssen die Sichten bis `cut_seq` in Segmenten liegen, sonst
/// fehlen sie nach einem Absturz (Q2, `I-STO-8`).
#[cfg(not(contextra_loom))]
pub(crate) async fn write_fused_artifacts(
    target: &SegmentWriteTarget<'_>,
    gate: &crate::gate::StoreGate,
    pending_delete: &crate::pending_delete::PendingDelete,
    cut_seq: contextra_types::CommitSeq,
    frozen_views: &contextra_ports::FrozenViews,
    chain_base: &ChainBase,
) -> Result<crate::manifest::FusedFlushArtifacts> {
    let seq_val = cut_seq.as_u64();
    let mut artifacts = crate::manifest::FusedFlushArtifacts {
        segments: chain_base.artifacts.segments.clone(),
        hnsw_snapshots: chain_base.artifacts.hnsw_snapshots.clone(),
    };
    let mut manifest_names = artifacts.file_names();
    let pending_names = pending_delete
        .snapshot_entries()
        .await
        .map_err(|e| ContextraError::Storage(e.to_string().into()))?;

    let max_part = DEFAULT_MAX_REWRITE_FILE_BYTES;
    for full_or_delta in &frozen_views.collections {
        let restricted = chain_base
            .since
            .map(|s| restrict_to_delta(full_or_delta, s, cut_seq));
        let col = restricted.as_ref().unwrap_or(full_or_delta);
        let gated_slots = gated_slots_at_freeze(gate, col);
        for (lo, hi) in segment_slot_ranges(col, max_part) {
            write_collection_segments(
                target.io,
                target.data_dir,
                target.segment_counter,
                &mut manifest_names,
                &pending_names,
                seq_val,
                col,
                (lo, hi),
                &gated_slots,
                target.key_manager,
                &mut artifacts.segments,
            )
            .await?;
        }

        if let Some((covered, ref hnsw_bytes)) = col.hnsw_snapshot {
            write_hnsw_snapshot_artifact(
                target.io,
                target.data_dir,
                target.key_manager,
                col,
                seq_val,
                covered,
                hnsw_bytes,
                &mut artifacts.hnsw_snapshots,
            )
            .await?;
        }
    }

    Ok(artifacts)
}

/// Versiegelt einen HNSW-Snapshot, schreibt ihn atomar und ersetzt den Vorgänger
/// derselben Collection-Generation in `snapshots`.
#[cfg(not(contextra_loom))]
#[allow(clippy::too_many_arguments)]
async fn write_hnsw_snapshot_artifact(
    io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    km: Option<&contextra_crypto::KeyManager>,
    col: &contextra_ports::FrozenCollectionView,
    seq_val: u64,
    covered: u32,
    hnsw_bytes: &[u8],
    snapshots: &mut Vec<(u32, String)>,
) -> Result<()> {
    let prefix = format!(
        "hnsw-t{}-c{}-g{}-",
        col.tenant.as_u64(),
        col.col.as_u32(),
        col.gen.as_u64()
    );
    let name = format!("{prefix}s{seq_val:020}.bin");
    let payload =
        encode_hnsw_snapshot(km, col.tenant, col.col, col.gen, covered, &name, hnsw_bytes)?;
    io.write_atomic(&data_dir.join(&name), payload).await?;
    // Ein neuer Snapshot ersetzt den älteren derselben Collection-Generation.
    snapshots.retain(|(_, f)| !f.starts_with(&prefix));
    snapshots.push((covered, name));
    Ok(())
}

/// Schneidet eine eingefrorene Sicht auf die Änderungen in `(since, cut]` zu (WPS-04).
#[cfg(not(contextra_loom))]
fn restrict_to_delta(
    col: &contextra_ports::FrozenCollectionView,
    since: contextra_types::CommitSeq,
    cut: contextra_types::CommitSeq,
) -> contextra_ports::FrozenCollectionView {
    use contextra_types::{ChunkSlot, CommitSeq};
    let changed = |s: CommitSeq| s > since && s <= cut;
    let mut new_slots: std::collections::BTreeSet<ChunkSlot> = std::collections::BTreeSet::new();
    let vis_entries = col
        .vis_entries
        .iter()
        .filter(|(slot, ins, ret)| {
            if changed(*ins) {
                new_slots.insert(*slot);
                true
            } else {
                ret.is_some_and(changed)
            }
        })
        .copied()
        .collect();
    let text_postings = col
        .text_postings
        .iter()
        .filter_map(|(term, list)| {
            let l: Vec<_> = list
                .iter()
                .filter(|(s, _)| new_slots.contains(s))
                .copied()
                .collect();
            (!l.is_empty()).then(|| (term.clone(), l))
        })
        .collect();
    contextra_ports::FrozenCollectionView {
        tenant: col.tenant,
        col: col.col,
        gen: col.gen,
        next_slot: col.next_slot,
        vectors: col
            .vectors
            .iter()
            .filter(|(s, _, _)| new_slots.contains(s))
            .cloned()
            .collect(),
        text_postings,
        doc_lengths: col
            .doc_lengths
            .iter()
            .filter(|(s, _)| new_slots.contains(s))
            .copied()
            .collect(),
        vis_entries,
        hnsw_snapshot: col.hnsw_snapshot.clone(),
        text_analyzer_fp: col.text_analyzer_fp,
    }
}

/// Geschätzte Bytes je Slot über alle Segmentarten (Grundlage der Dateiaufteilung, `D-98`).
#[cfg(not(contextra_loom))]
fn slot_costs(col: &contextra_ports::FrozenCollectionView) -> std::collections::BTreeMap<u32, u64> {
    let mut cost: std::collections::BTreeMap<u32, u64> = std::collections::BTreeMap::new();
    let mut add = |slot: contextra_types::ChunkSlot, bytes: usize| {
        let e = cost.entry(slot.as_u32()).or_default();
        *e = e.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    };
    for (slot, _, values) in &col.vectors {
        add(
            *slot,
            12usize.saturating_add(values.len().saturating_mul(4)),
        );
    }
    for (slot, _) in &col.doc_lengths {
        add(*slot, 8);
    }
    for (term, postings) in &col.text_postings {
        for (slot, _) in postings {
            add(*slot, 8usize.saturating_add(term.len()));
        }
    }
    for (slot, _, _) in &col.vis_entries {
        add(*slot, 21);
    }
    cost
}

/// Teilt den Slot-Raum einer Collection gierig in Bereiche `[lo, hi)`, deren geschätzte
/// Größe `max_part` nicht übersteigt (ein einzelner Slot kann eine Ausnahme bilden).
#[cfg(not(contextra_loom))]
fn segment_slot_ranges(
    col: &contextra_ports::FrozenCollectionView,
    max_part: u64,
) -> Vec<(u32, u32)> {
    let costs = slot_costs(col);
    let mut ranges = Vec::new();
    let mut lo: Option<u32> = None;
    let mut acc = 0u64;
    let mut last = 0u32;
    for (&slot, &c) in &costs {
        match lo {
            None => {
                lo = Some(slot);
                acc = c;
            }
            Some(l) if acc.saturating_add(c) > max_part => {
                ranges.push((l, slot));
                lo = Some(slot);
                acc = c;
            }
            Some(_) => acc = acc.saturating_add(c),
        }
        last = slot;
    }
    if let Some(l) = lo {
        ranges.push((l, last.saturating_add(1)));
    }
    ranges
}

/// Teilmenge einer Collection für den Slot-Bereich `[lo, hi)`.
#[cfg(not(contextra_loom))]
struct SegmentSlices {
    vectors: Vec<(contextra_types::ChunkSlot, u32, Vec<f32>)>,
    doc_lengths: Vec<(contextra_types::ChunkSlot, u32)>,
    postings: Vec<(String, Vec<(contextra_types::ChunkSlot, u32)>)>,
    vis: Vec<(
        contextra_types::ChunkSlot,
        contextra_types::CommitSeq,
        Option<contextra_types::CommitSeq>,
    )>,
}

#[cfg(not(contextra_loom))]
fn collect_segment_slices(
    col: &contextra_ports::FrozenCollectionView,
    (lo, hi): (u32, u32),
) -> SegmentSlices {
    let in_range = |s: &contextra_types::ChunkSlot| (lo..hi).contains(&s.as_u32());
    SegmentSlices {
        vectors: col
            .vectors
            .iter()
            .filter(|(s, _, _)| in_range(s))
            .cloned()
            .collect(),
        doc_lengths: col
            .doc_lengths
            .iter()
            .filter(|(s, _)| in_range(s))
            .copied()
            .collect(),
        postings: col
            .text_postings
            .iter()
            .filter_map(|(term, list)| {
                let l: Vec<_> = list.iter().filter(|(s, _)| in_range(s)).copied().collect();
                (!l.is_empty()).then(|| (term.clone(), l))
            })
            .collect(),
        vis: col
            .vis_entries
            .iter()
            .filter(|(s, _, _)| in_range(s))
            .copied()
            .collect(),
    }
}

/// Schreibt die `CSG2`-Segmente (Vektor, Text, Sichtbarkeit) einer Collection für
/// `[lo, hi)` durabel (`write_atomic`) und hängt die Verweise an `out`.
#[cfg(not(contextra_loom))]
#[allow(clippy::too_many_arguments)]
async fn write_collection_segments(
    io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    segment_counter: &std::sync::atomic::AtomicU64,
    manifest_names: &mut std::collections::BTreeSet<String>,
    pending_names: &std::collections::BTreeSet<String>,
    seq_val: u64,
    col: &contextra_ports::FrozenCollectionView,
    (lo, hi): (u32, u32),
    gated_slots: &std::collections::BTreeSet<contextra_types::ChunkSlot>,
    km: Option<&contextra_crypto::KeyManager>,
    out: &mut Vec<crate::manifest::SegmentRef>,
) -> Result<()> {
    use crate::csg2::Csg2Kind;
    let slices = collect_segment_slices(col, (lo, hi));

    let mut encoded = Vec::with_capacity(3);
    if !slices.vectors.is_empty() {
        let (b, _, p) = crate::csg2::encode_csg2_vector(
            col.tenant,
            col.col,
            col.gen,
            &slices.vectors,
            gated_slots,
            km,
        )?;
        encoded.push((Csg2Kind::Vector, "vec", b, p));
    }
    if !slices.doc_lengths.is_empty() || !slices.postings.is_empty() {
        let (b, _, p) = crate::csg2::encode_csg2_text_with_fp(
            col.tenant,
            col.col,
            col.gen,
            &slices.doc_lengths,
            &slices.postings,
            gated_slots,
            km,
            col.text_analyzer_fp.unwrap_or(0),
        )?;
        encoded.push((Csg2Kind::Text, "txt", b, p));
    }
    if !slices.vis.is_empty() {
        let (b, _, p) =
            crate::csg2::encode_csg2_vis(col.tenant, col.col, col.gen, &slices.vis, km)?;
        encoded.push((Csg2Kind::Vis, "vis", b, p));
    }

    for (kind, tag, bytes, blake3_prefix) in encoded {
        let file = choose_unique_segment_name(
            io,
            data_dir,
            segment_counter,
            manifest_names,
            pending_names,
            |n| {
                format!(
                    "{tag}-t{}-c{}-g{}-s{seq_val:020}-l{lo:010}-f{n:04}.csg",
                    col.tenant.as_u64(),
                    col.col.as_u32(),
                    col.gen.as_u64(),
                )
            },
        )
        .await?;
        manifest_names.insert(file.clone());
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        io.write_atomic(&data_dir.join(&file), bytes).await?;
        io.write_stats()
            .record_write(crate::io_seam::IoWriteCategory::Csg2Flush, len);
        out.push(crate::manifest::SegmentRef {
            kind,
            tenant: col.tenant,
            col: col.col,
            gen: col.gen,
            slot_lo: lo,
            slot_hi: hi,
            file,
            blake3_prefix,
            len,
        });
    }
    Ok(())
}

/// Ermittelt die Slots einer Collection, die beim Einfrieren unter dem Gate liegen.
#[cfg(not(contextra_loom))]
fn gated_slots_at_freeze(
    gate: &crate::gate::StoreGate,
    col: &contextra_ports::FrozenCollectionView,
) -> std::collections::BTreeSet<contextra_types::ChunkSlot> {
    use contextra_ports::gate::ReadGate;
    if !gate.is_active() {
        return std::collections::BTreeSet::new();
    }
    let snap = match gate.snapshot() {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(
                error = %err,
                "INV-LOCK-1: gated_slots_at_freeze fail-closed — alle Slots gesperrt behalten"
            );
            return col.vis_entries.iter().map(|(slot, _, _)| *slot).collect();
        }
    };
    col.vis_entries
        .iter()
        .filter(|(slot, ins, _)| {
            let key = crate::record::record_key(col.tenant, col.col, col.gen, *slot);
            snap.check_version(&key, contextra_types::Seq(ins.as_u64()))
                != contextra_ports::gate::GateDecision::Open
        })
        .map(|(slot, _, _)| *slot)
        .collect()
}

#[cfg(not(contextra_loom))]
pub(crate) const HNSW_SNAPSHOT_MAGIC: &[u8; 8] = b"CTXHNSW1";
#[cfg(not(contextra_loom))]
pub(crate) const HNSW_SNAPSHOT_VERSION: u8 = 1;
#[cfg(not(contextra_loom))]
pub(crate) const HNSW_SNAPSHOT_FLAG_AEAD: u8 = 1;
#[cfg(not(contextra_loom))]
const HNSW_SNAPSHOT_HEADER_LEN: usize = 8 + 1 + 1 + 2 + 12 + 16;

#[cfg(not(contextra_loom))]
fn hnsw_snapshot_aad(
    tenant: contextra_types::TenantId,
    col: contextra_types::CatalogColId,
    gen: contextra_types::GenerationId,
    covered: u32,
    name: &str,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(8 + 8 + 4 + 8 + 4 + name.len());
    aad.extend_from_slice(HNSW_SNAPSHOT_MAGIC);
    aad.extend_from_slice(&tenant.as_u64().to_le_bytes());
    aad.extend_from_slice(&col.as_u32().to_le_bytes());
    aad.extend_from_slice(&gen.as_u64().to_le_bytes());
    aad.extend_from_slice(&covered.to_le_bytes());
    aad.extend_from_slice(name.as_bytes());
    aad
}

/// Versiegelt einen HNSW-Index-Snapshot unter dem Store-DEK (`B-596`, `AP3-6`).
#[cfg(not(contextra_loom))]
pub(crate) fn encode_hnsw_snapshot(
    km: Option<&contextra_crypto::KeyManager>,
    tenant: contextra_types::TenantId,
    col: contextra_types::CatalogColId,
    gen: contextra_types::GenerationId,
    covered: u32,
    name: &str,
    plain: &[u8],
) -> Result<Vec<u8>> {
    let Some(km) = km else {
        return Ok(plain.to_vec());
    };
    let sub = km.derive_file_key(name.as_bytes())?;
    let aad = hnsw_snapshot_aad(tenant, col, gen, covered, name);
    let (ct, nonce, tag) = sub.encrypt_auto_nonce_with_aad(&aad, plain)?;
    let mut out = Vec::with_capacity(HNSW_SNAPSHOT_HEADER_LEN + ct.len());
    out.extend_from_slice(HNSW_SNAPSHOT_MAGIC);
    out.push(HNSW_SNAPSHOT_VERSION);
    out.push(HNSW_SNAPSHOT_FLAG_AEAD);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Gegenstück zu [`encode_hnsw_snapshot`] (`B-596`, `AP3-6`).
#[cfg(not(contextra_loom))]
#[allow(dead_code)]
pub(crate) fn decode_hnsw_snapshot(
    km: Option<&contextra_crypto::KeyManager>,
    tenant: contextra_types::TenantId,
    col: contextra_types::CatalogColId,
    gen: contextra_types::GenerationId,
    covered: u32,
    name: &str,
    stored: &[u8],
) -> Result<Vec<u8>> {
    let Some(km) = km else {
        let is_encrypted_envelope = stored.get(..8) == Some(HNSW_SNAPSHOT_MAGIC.as_slice())
            && stored.get(8).copied() == Some(HNSW_SNAPSHOT_VERSION)
            && stored
                .get(9)
                .copied()
                .is_some_and(|flags| (flags & HNSW_SNAPSHOT_FLAG_AEAD) != 0);
        if is_encrypted_envelope {
            return Err(ContextraError::Crypto(
                "HNSW-Snapshot ist verschlüsselt, aber kein Schlüssel vorhanden".into(),
            ));
        }
        return Ok(stored.to_vec());
    };
    let (head, ct) = stored
        .split_at_checked(HNSW_SNAPSHOT_HEADER_LEN)
        .ok_or_else(|| ContextraError::Crypto("HNSW-Snapshot: zu kurz für AEAD-Kopf".into()))?;
    let (magic, rest) = head
        .split_first_chunk::<8>()
        .ok_or_else(|| ContextraError::Crypto("HNSW-Snapshot: Magic fehlt".into()))?;
    let (ver, rest) = rest
        .split_first_chunk::<1>()
        .ok_or_else(|| ContextraError::Crypto("HNSW-Snapshot: Version fehlt".into()))?;
    let (flags, rest) = rest
        .split_first_chunk::<1>()
        .ok_or_else(|| ContextraError::Crypto("HNSW-Snapshot: Flags fehlen".into()))?;
    let (rsv, rest) = rest
        .split_first_chunk::<2>()
        .ok_or_else(|| ContextraError::Crypto("HNSW-Snapshot: Reserve fehlt".into()))?;
    let (nonce, rest) = rest
        .split_first_chunk::<12>()
        .ok_or_else(|| ContextraError::Crypto("HNSW-Snapshot: Nonce fehlt".into()))?;
    let (tag, _tail) = rest
        .split_first_chunk::<16>()
        .ok_or_else(|| ContextraError::Crypto("HNSW-Snapshot: Tag fehlt".into()))?;
    if magic != HNSW_SNAPSHOT_MAGIC
        || ver != &[HNSW_SNAPSHOT_VERSION]
        || flags != &[HNSW_SNAPSHOT_FLAG_AEAD]
        || rsv != &[0u8, 0u8]
    {
        return Err(ContextraError::Crypto(
            "HNSW-Snapshot: ungültiger AEAD-Kopf".into(),
        ));
    }
    let sub = km.derive_file_key(name.as_bytes())?;
    let aad = hnsw_snapshot_aad(tenant, col, gen, covered, name);
    sub.decrypt_with_nonce_and_aad(nonce, &aad, ct, tag)
        .map_err(|_| ContextraError::Crypto("HNSW-Snapshot: AEAD-Prüfung fehlgeschlagen".into()))
}
