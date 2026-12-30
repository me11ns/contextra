//! Kosten der Cache-Operationen: Einfügen, Treffer, Fehlschlag, Verdrängung an der
//! Byte-Grenze, Entfernen bei Löschung. Keine Aussage zum Nutzen für eine Inferenz (`B-1350`).
#![allow(clippy::unwrap_used)]

use std::hint::black_box;

use contextra_kvcache::{CacheConfig, Inserted, PrefixCache, Source};
use contextra_ports::{ContentObserver, ContentScope};
use contextra_types::{CollectionName, DocKey, TenantId};
use criterion::{criterion_group, criterion_main, BatchSize, Criterion};

const T: TenantId = TenantId(1);
const M: [u8; 32] = [0; 32];
const ENTRIES: u32 = 256;
const TOKENS: usize = 512;
const STATE: usize = 16 * 1024;

fn tokens(n: u32) -> Vec<u32> {
    let mut t = vec![7; TOKENS];
    t.splice(..1, [n]);
    t
}

fn put(cache: &PrefixCache, n: u32, sources: Vec<Source>) {
    let got = cache
        .insert(cache.ticket(), T, M, &tokens(n), &[1; STATE], sources)
        .unwrap();
    assert_eq!(got, Inserted::Stored);
}

fn source(collection: &CollectionName, n: u32) -> Source {
    Source {
        collection: collection.clone(),
        doc_key: DocKey::try_new(n.to_le_bytes().to_vec()).unwrap(),
        version: 1,
    }
}

fn filled(config: CacheConfig, collection: &CollectionName) -> PrefixCache {
    let cache = PrefixCache::new(config).unwrap();
    for n in 0..ENTRIES {
        put(&cache, n, vec![source(collection, n)]);
    }
    cache
}

fn bench(c: &mut Criterion) {
    let name = CollectionName::try_new("bench".to_string()).unwrap();
    let mut group = c.benchmark_group("kvcache");

    group.bench_function("einfuegen", |b| {
        b.iter_batched(
            || PrefixCache::new(CacheConfig::default()).unwrap(),
            |cache| {
                put(&cache, 0, Vec::new());
                cache
            },
            BatchSize::SmallInput,
        );
    });

    let cache = filled(CacheConfig::default(), &name);
    let mut hit = tokens(ENTRIES / 2);
    hit.push(9);
    assert!(cache.lookup(T, M, &hit).is_some());
    group.bench_function("treffer", |b| {
        b.iter(|| cache.lookup(T, M, black_box(&hit)));
    });
    let miss = tokens(ENTRIES + 1);
    assert!(cache.lookup(T, M, &miss).is_none());
    group.bench_function("fehlschlag", |b| {
        b.iter(|| cache.lookup(T, M, black_box(&miss)));
    });

    // Die Byte-Grenze ist genau erreicht: Jedes neue Einfügen verdrängt einen Eintrag.
    let full = filled(CacheConfig::default(), &name).stats().bytes;
    let tight = filled(
        CacheConfig {
            max_bytes: full,
            max_entry_bytes: full,
            ..CacheConfig::default()
        },
        &name,
    );
    let mut next = ENTRIES;
    group.bench_function("verdraengung", |b| {
        b.iter(|| {
            next = next.wrapping_add(1);
            put(&tight, next, vec![source(&name, next % ENTRIES)]);
        });
    });
    assert!(tight.stats().evicted > 0);

    let keys = [source(&name, ENTRIES / 2).doc_key];
    group.bench_function("loeschen", |b| {
        b.iter_batched(
            || filled(CacheConfig::default(), &name),
            |cache| {
                cache.content_changed(&ContentScope::Documents {
                    tenant: T,
                    collection: &name,
                    doc_keys: &keys,
                });
                cache
            },
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
