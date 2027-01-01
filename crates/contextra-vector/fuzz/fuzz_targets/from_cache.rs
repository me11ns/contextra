//! `B-382`: `VectorWriter::from_cache` mit fremden Bytes. Jede Abweichung muss ein
//! `CacheMiss` sein, nie ein Panic.
//!
//! Der Kopf wird gültig versiegelt, sonst endete fast jede Eingabe an der Prüfsumme und der
//! Rumpf-Parser bliebe unerreicht. Das erste Byte wählt den rohen Weg (Kopfprüfung).
#![no_main]

use contextra_ports::{seal_index_cache, IndexCacheKind, IndexCacheMeta};
use contextra_types::{ChunkSlot, CommitSeq};
use contextra_vector::{
    DistanceMetric, RoaringBitmap, SearchRequest, VectorConfig, VectorWriter,
};
use libfuzzer_sys::fuzz_target;

const DIM: usize = 8;

fuzz_target!(|data: &[u8]| {
    let Some((&mode, body)) = data.split_first() else {
        return;
    };
    let meta = IndexCacheMeta {
        covered_seq: CommitSeq::from_wire(1),
        fingerprint: [7; 32],
    };
    let sealed = if mode & 1 == 0 {
        match seal_index_cache(IndexCacheKind::Vector, &meta, body) {
            Ok(sealed) => sealed,
            Err(_) => return,
        }
    } else {
        body.to_vec()
    };
    let mut config = VectorConfig::new(DistanceMetric::Cosine);
    config.store_raw = false;
    let Ok(mut writer) = VectorWriter::from_cache(config, DIM, &meta, &sealed) else {
        return;
    };
    // Ein angenommener Stand muss benutzbar sein.
    let allowed: RoaringBitmap = (0..1024).collect();
    let query = [1.0_f32; DIM];
    let _ = writer.search(&SearchRequest::new(&query, 10, &allowed));
    let _ = writer.insert(ChunkSlot(1024), &query);
    let _ = writer.to_cache(&meta);
});
