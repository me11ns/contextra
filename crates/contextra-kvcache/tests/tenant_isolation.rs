//! Fremder Mandant und fremdes Modell treffen nie (`B-1235`).
#![allow(clippy::unwrap_used)]

use contextra_kvcache::{CacheConfig, Inserted, PrefixCache};
use contextra_ports::{ContentObserver, ContentScope};
use contextra_types::TenantId;

const A: TenantId = TenantId(1);
const B: TenantId = TenantId(2);
const M: [u8; 32] = [1; 32];
const TOKENS: [u32; 5] = [10, 11, 12, 13, 14];

fn put(cache: &PrefixCache, tenant: TenantId, tokens: &[u32], state: &[u8]) {
    let got = cache
        .insert(cache.ticket(), tenant, M, tokens, state, Vec::new())
        .unwrap();
    assert_eq!(got, Inserted::Stored);
}

#[test]
fn fremder_mandant_und_fremdes_modell_treffen_nie() {
    let cache = PrefixCache::new(CacheConfig::default()).unwrap();
    put(&cache, A, &TOKENS, b"geheim-a");
    assert!(cache.lookup(B, M, &TOKENS).is_none());
    assert!(cache.lookup(A, [2; 32], &TOKENS).is_none());

    put(&cache, B, &TOKENS, b"geheim-b");
    assert_eq!(
        cache.lookup(A, M, &TOKENS).unwrap().state.as_slice(),
        b"geheim-a"
    );
    assert_eq!(
        cache.lookup(B, M, &TOKENS).unwrap().state.as_slice(),
        b"geheim-b"
    );

    let id = cache.lookup(A, M, &TOKENS).unwrap().id;
    cache.remove(B, id);
    assert!(
        cache.lookup(A, M, &TOKENS).is_some(),
        "B darf A nichts entfernen"
    );

    cache.content_changed(&ContentScope::Tenant { tenant: A });
    assert!(cache.lookup(A, M, &TOKENS).is_none());
    assert!(cache.lookup(B, M, &TOKENS).is_some());
}
