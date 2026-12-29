use super::{BlockCache, SstableReader};
use crate::sstable::builder::SstableBuilder;
use contextra_types::ContextraError;
use std::sync::Arc;

#[tokio::test]
async fn b590b_scan_keys_sync_prefetches_in_order_and_respects_early_stop_and_empty() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(BlockCache::new(4 * 1024 * 1024));

    // 1. Leere SSTable liefert 0 Schlüssel.
    let empty_path = dir.path().join("empty.sst");
    let empty_builder = SstableBuilder::create_with_key_manager(&empty_path, None)
        .await
        .unwrap();
    empty_builder.finish().await.unwrap();
    let empty_reader = SstableReader::open(&empty_path, Arc::clone(&cache))
        .await
        .unwrap();
    let mut empty_seen = Vec::new();
    empty_reader
        .scan_keys_sync(|k, seq| {
            empty_seen.push((k.to_vec(), seq));
            Ok(true)
        })
        .unwrap();
    assert!(empty_seen.is_empty());

    // 2. SSTable mit > 4 Blöcken (je 4 KiB Wert -> mehrere Chunks à 4 Blöcke).
    let multi_path = dir.path().join("multi.sst");
    let mut builder = SstableBuilder::create_with_key_manager(&multi_path, None)
        .await
        .unwrap();
    let payload = vec![0x5Au8; 4096];
    let mut expected = Vec::new();
    for i in 0u64..40 {
        let key = format!("k-{i:04}");
        let seq = 100 + i;
        builder.add(key.as_bytes(), &payload, seq, 1).await.unwrap();
        expected.push((key.into_bytes(), seq));
    }
    builder.finish().await.unwrap();

    let reader = SstableReader::open(&multi_path, cache).await.unwrap();
    assert!(
        reader.block_ranges().len() > 4,
        "Test braucht > 4 Blöcke für mehrere Prefetch-Chunks, hat {}",
        reader.block_ranges().len()
    );

    let mut seen = Vec::new();
    reader
        .scan_keys_sync(|k, seq| {
            seen.push((k.to_vec(), seq));
            Ok(true)
        })
        .unwrap();
    assert_eq!(seen, expected);

    // 3. Früher Abbruch mitten im Chunk stoppt exakt am gewünschten Schlüssel.
    let mut partial = Vec::new();
    reader
        .scan_keys_sync(|k, seq| {
            partial.push((k.to_vec(), seq));
            Ok(partial.len() < 7)
        })
        .unwrap();
    assert_eq!(partial.len(), 7);
    assert_eq!(
        partial,
        expected.iter().take(7).cloned().collect::<Vec<_>>()
    );

    // 4. Fehler aus dem Callback wird unverändert durchgereicht und bricht ab.
    let mut calls = 0usize;
    let err = reader.scan_keys_sync(|_k, _seq| {
        calls += 1;
        if calls == 3 {
            return Err(ContextraError::InvalidInput("stop-test".into()));
        }
        Ok(true)
    });
    assert!(matches!(err, Err(ContextraError::InvalidInput(_))));
    assert_eq!(calls, 3);
}
