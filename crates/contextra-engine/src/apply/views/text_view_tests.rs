use super::*;
use contextra_text::tail::PostingSource;

fn seq(n: u64) -> CommitSeq {
    CommitSeq::from_wire(n)
}

/// Postings verschwinden erst, wenn kein angemeldeter Leser den Slot mehr sehen kann.
#[test]
fn bereinigung_wartet_auf_den_aeltesten_leser() {
    let mut view = TextView::default();
    for slot in 0..200u32 {
        view.insert(ChunkSlot(slot), "apfel").unwrap();
    }
    let retire = |view: &mut TextView, range: std::ops::Range<u32>, now: u64| {
        for slot in range {
            view.retire(ChunkSlot(slot), seq(now));
        }
    };
    let present = |view: &TextView, slot| view.tail.doc_len(ChunkSlot(slot)).is_some();

    retire(&mut view, 0..100, 10);
    // Erster Lauf: nur die Grenze setzen.
    view.purge(seq(10), None);
    assert!(present(&view, 0));
    // Ein Leser am Stand 9 sieht die Slots noch.
    view.purge(seq(11), Some(seq(9)));
    assert!(present(&view, 0));
    view.purge(seq(12), None);
    assert!(!present(&view, 0));
    assert!(present(&view, 100));
}

/// `B-24`: Der Löschpfad bereinigt unabhängig von der Mindestzahl toter Einträge.
#[test]
fn erase_bereinigt_auch_unter_der_schwelle() {
    let mut view = TextView::default();
    for slot in 0..4u32 {
        view.insert(ChunkSlot(slot), "geheimwort").unwrap();
    }
    view.retire(ChunkSlot(1), seq(5));
    // Normalbetrieb: unter der Schwelle bleibt der Eintrag stehen.
    view.purge(seq(5), None);
    view.purge(seq(6), None);
    assert!(view.tail.doc_len(ChunkSlot(1)).is_some());
    view.purge_dead_now(None);
    assert!(view.tail.doc_len(ChunkSlot(1)).is_none());
    assert!(view.tail.doc_len(ChunkSlot(0)).is_some());
}

/// `B-24`: Ein angemeldeter älterer Leser hält den Eintrag auch beim Löschpfad.
#[test]
fn erase_respektiert_aeltesten_leser() {
    let mut view = TextView::default();
    view.insert(ChunkSlot(0), "geheimwort").unwrap();
    view.retire(ChunkSlot(0), seq(5));
    view.purge_dead_now(Some(seq(4)));
    assert!(view.tail.doc_len(ChunkSlot(0)).is_some());
    view.purge_dead_now(Some(seq(5)));
    assert!(view.tail.doc_len(ChunkSlot(0)).is_none());
}

/// `#A2`: `CollectionView::purge_text_now` bereinigt auch Metadaten und leer gewordene
/// `acl_by_label`-Einträge und respektiert dabei aktive ältere Leser.
#[test]
fn purge_text_now_bereinigt_metadaten_und_acl_labels() {
    use contextra_store::record::MetadataScalar;
    use contextra_types::FilterExpr;

    let view = Arc::new(CollectionView::new(
        TenantId::SYSTEM,
        CatalogColId(1),
        GenerationId(0),
    ));
    view.vis.record_insert(ChunkSlot(0), seq(1));
    view.vis.record_insert(ChunkSlot(1), seq(1));
    {
        let mut st = view.state.write();
        st.metadata.insert(
            ChunkSlot(0),
            &BTreeMap::from([(
                "geheim".to_string(),
                MetadataScalar::Str("klartext-aus-view".into()),
            )]),
        );
        st.acl_by_label
            .entry("nur-geloescht".to_string())
            .or_default()
            .insert(0);
        st.acl_by_label
            .entry("geteilt".to_string())
            .or_default()
            .insert(0);
        st.acl_by_label
            .entry("geteilt".to_string())
            .or_default()
            .insert(1);
    }

    view.vis.record_retire(ChunkSlot(0), seq(5));
    view.state.write().metadata.retire(ChunkSlot(0), seq(5));

    // Ein älterer aktiver Leser hält Metadaten und ACL-Label noch fest.
    let guard = view.enter(seq(4));
    view.purge_text_now();
    {
        let st = view.state.read();
        assert!(st.acl_by_label.contains_key("nur-geloescht"));
        let uni = RoaringBitmap::from_iter([0u32, 1u32]);
        let hits = st
            .metadata
            .eval(
                &FilterExpr::Eq {
                    field: "geheim".into(),
                    value: serde_json::json!("klartext-aus-view"),
                },
                &uni,
                &|| false,
            )
            .unwrap();
        assert_eq!(hits.iter().collect::<Vec<_>>(), vec![0]);
    }

    // Nach Freigabe des Lesers verschwinden Metadaten und das leere ACL-Label vollständig.
    drop(guard);
    view.purge_text_now();
    let st = view.state.read();
    assert!(!st.acl_by_label.contains_key("nur-geloescht"));
    assert_eq!(
        st.acl_by_label
            .get("geteilt")
            .unwrap()
            .iter()
            .collect::<Vec<_>>(),
        vec![1]
    );
    let uni = RoaringBitmap::from_iter([0u32, 1u32]);
    let hits = st
        .metadata
        .eval(
            &FilterExpr::Eq {
                field: "geheim".into(),
                value: serde_json::json!("klartext-aus-view"),
            },
            &uni,
            &|| false,
        )
        .unwrap();
    assert!(hits.is_empty());
}

/// `B-24`: `freeze` enthält keine zum Stand `seq` bereits retirten Slots.
#[test]
fn freeze_enthaelt_keine_retirten_slots() {
    let view = CollectionView::new(TenantId::SYSTEM, CatalogColId(1), GenerationId(0));
    {
        let mut st = view.state.write();
        for slot in 0..3u32 {
            view.vis.record_insert(ChunkSlot(slot), seq(1));
            st.text.insert(ChunkSlot(slot), "geheimwort").unwrap();
        }
    }
    view.next_slot.store(3, Ordering::Release);
    view.vis.record_retire(ChunkSlot(1), seq(3));
    view.state.write().text.retire(ChunkSlot(1), seq(3));

    let frozen = view.freeze(seq(4), None);
    assert!(frozen.doc_lengths.iter().all(|(s, _)| *s != ChunkSlot(1)));
    assert!(frozen
        .text_postings
        .iter()
        .flat_map(|(_, list)| list)
        .all(|(s, _)| *s != ChunkSlot(1)));
    // Ein Stand vor dem Retire sieht den Slot noch.
    let before = view.freeze(seq(2), None);
    assert!(before.doc_lengths.iter().any(|(s, _)| *s == ChunkSlot(1)));
}

/// S4c: `TextView::stats_over` gleicht in allen Zweigen (voll, kleiner Ausschluss,
/// großer Ausschluss, nach `purge` und `remap`) exakt `CorpusStats::over`.
#[test]
fn stats_over_gleicht_corpus_stats_over_nach_insert_purge_und_remap() {
    let mut view = TextView::default();
    for slot in 0..100u32 {
        let text = match slot % 3 {
            0 => "arbeitsvertrag frist kuendigung",
            1 => "datenschutzrichtlinie speicherung",
            _ => "allgemeiner abschnitt",
        };
        view.insert(ChunkSlot(slot), text).unwrap();
    }
    // Einige Slots bereinigen.
    for slot in 0..30u32 {
        view.retire(ChunkSlot(slot), seq(1));
    }
    view.purge(seq(1), None);
    view.purge(seq(2), None);

    let check = |v: &TextView, allowed: &RoaringBitmap| {
        let expected = CorpusStats::over(allowed, &[&v.tail]);
        assert_eq!(v.stats_over(allowed, &|| false), Some(expected));
    };

    // `B-738`: Die Differenzschleife prüft die Frist.
    let fewer: RoaringBitmap = (33..100).collect();
    assert_eq!(view.stats_over(&fewer, &|| true), None);

    // 1. Alle sichtbaren Slots (O(1)-Pfad).
    let all: RoaringBitmap = (30..100).collect();
    check(&view, &all);

    // 2. Wenige ausgeschlossene Slots (Differenzpfad).
    let few_excluded: RoaringBitmap = (33..100).collect();
    check(&view, &few_excluded);

    // 3. Viele ausgeschlossene Slots (Fallback auf CorpusStats::over).
    let many_excluded: RoaringBitmap = (90..100).collect();
    check(&view, &many_excluded);

    // 4. Nach `remap`.
    let mapping: BTreeMap<u32, u32> = (30..100).map(|s| (s, s - 30)).collect();
    let remapped = view.remap(&mapping).unwrap();
    let remapped_all: RoaringBitmap = (0..70).collect();
    check(&remapped, &remapped_all);
    let remapped_few: RoaringBitmap = (2..70).collect();
    check(&remapped, &remapped_few);
}

/// B-420: Ein Slot, der schon im Segment liegt, darf nicht zusätzlich in den Tail.
#[test]
fn segment_slot_wird_nicht_doppelt_aufgenommen() {
    let a = analyze_text("Kündigungsfrist im Arbeitsvertrag").unwrap();
    let mut source = TextTail::new(TextTailLimits::default());
    source.insert(ChunkSlot(7), &a).unwrap();
    let (postings, lengths) = source.freeze(|_| true);
    let mut view = TextView::from_segment_postings(&lengths, &postings).unwrap();
    let before = view.total_stats();

    assert!(matches!(
        view.insert_analysis(ChunkSlot(7), &a),
        Err(contextra_text::TextError::StateConflict(7))
    ));
    assert_eq!(view.total_stats(), before);
}

/// S5: `freeze -> encode_csg2_text -> decode_csg2_text -> SegmentPostings` + Tail
/// liefert bei `search` bitgleiche Ergebnisse zu einem einzigen `TextTail`.
#[test]
fn restore_segment_postings_gleicht_tail() {
    use contextra_store::csg2::{decode_csg2_text, encode_csg2_text};
    use contextra_text::tail::SegmentPostings;
    use contextra_text::{analyze_query, search, Bm25Params};
    use std::collections::BTreeSet;

    let mut full = TextTail::new(TextTailLimits::default());
    let mut frozen_src = TextTail::new(TextTailLimits::default());
    let mut delta = TextTail::new(TextTailLimits::default());

    let docs = [
        (0u32, "Arbeitsvertrag Regelung Datenschutzrichtlinie"),
        (1u32, "Kündigungsfrist Probezeit Arbeitsvertrag"),
        (2u32, "Datenschutzrichtlinie Auskunft Speicherung"),
        (3u32, "Haftpflichtversicherungsvertrag Kündigungsfrist"),
    ];
    for (slot, text) in docs {
        let a = analyze_text(text).unwrap();
        full.insert(ChunkSlot(slot), &a).unwrap();
        if slot < 2 {
            frozen_src.insert(ChunkSlot(slot), &a).unwrap();
        } else {
            delta.insert(ChunkSlot(slot), &a).unwrap();
        }
    }

    let (postings, lengths) = frozen_src.freeze(|_| true);
    let (encoded, _, _) = encode_csg2_text(
        TenantId::SYSTEM,
        CatalogColId(1),
        GenerationId(1),
        &lengths,
        &postings,
        &BTreeSet::new(),
        None,
    )
    .unwrap();
    let (_, decoded_lengths, decoded_postings) =
        decode_csg2_text(bytes::Bytes::from(encoded), "restore_test.csg", None).unwrap();
    let segment = SegmentPostings::from_decoded(&decoded_lengths, &decoded_postings).unwrap();

    let allowed: RoaringBitmap = [0u32, 1, 2, 3].into_iter().collect();
    let q = analyze_query("Arbeitsvertrag Kündigungsfrist", &analyzer_config()).unwrap();
    let params = Bm25Params::default();

    let full_sources: [&dyn PostingSource; 1] = [&full];
    let full_stats = CorpusStats::over(&allowed, &full_sources);
    let expected = search(&full_sources, &q, &allowed, &full_stats, &params, 10).unwrap();

    let split_sources: [&dyn PostingSource; 2] = [&segment, &delta];
    let split_stats = CorpusStats::over(&allowed, &split_sources);
    let got = search(&split_sources, &q, &allowed, &split_stats, &params, 10).unwrap();

    assert_eq!(got.len(), expected.len());
    for (g, e) in got.iter().zip(&expected) {
        assert_eq!(g.slot, e.slot);
        assert_eq!(g.score.to_bits(), e.score.to_bits());
    }
}
