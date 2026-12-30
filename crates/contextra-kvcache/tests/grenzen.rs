//! Konfiguration, Grenzen, Verdrängung, Präfixsuche und Invalidierung.
#![allow(clippy::unwrap_used)]

use contextra_kvcache::{
    CacheConfig, Inserted, PrefixCache, Source, MAX_BYTES_LIMIT, MAX_ENTRIES_LIMIT,
    MAX_SOURCES_LIMIT, MAX_TOKENS_LIMIT,
};
use contextra_ports::{ContentObserver, ContentScope};
use contextra_types::{CollectionName, DocKey, TenantId};

const T: TenantId = TenantId(1);
const M: [u8; 32] = [0; 32];

fn config() -> CacheConfig {
    CacheConfig {
        max_bytes: 100,
        max_entries: 3,
        max_entry_bytes: 60,
        max_tokens: 8,
        max_sources: 1,
        min_tokens: 2,
    }
}

fn source(collection: &str, key: &str) -> Source {
    Source {
        collection: CollectionName::try_new(collection.to_string()).unwrap(),
        doc_key: DocKey::try_new(key.as_bytes().to_vec()).unwrap(),
        version: 1,
    }
}

fn put(c: &PrefixCache, tokens: &[u32], state: usize, sources: Vec<Source>) -> bool {
    c.insert(c.ticket(), T, M, tokens, &vec![7; state], sources)
        .map(|got| assert_eq!(got, Inserted::Stored))
        .is_ok()
}

#[test]
fn ungueltige_konfiguration_wird_abgelehnt_nicht_geklemmt() {
    let ok = CacheConfig::default();
    ok.validate().unwrap();
    config().validate().unwrap();
    let bad = [
        CacheConfig { max_bytes: 0, ..ok },
        CacheConfig {
            max_bytes: MAX_BYTES_LIMIT + 1,
            ..ok
        },
        CacheConfig {
            max_entry_bytes: ok.max_bytes + 1,
            ..ok
        },
        CacheConfig {
            max_entry_bytes: 0,
            ..ok
        },
        CacheConfig {
            max_entries: 0,
            ..ok
        },
        CacheConfig {
            max_entries: MAX_ENTRIES_LIMIT + 1,
            ..ok
        },
        CacheConfig {
            max_tokens: MAX_TOKENS_LIMIT + 1,
            ..ok
        },
        CacheConfig {
            max_sources: 0,
            ..ok
        },
        CacheConfig {
            max_sources: MAX_SOURCES_LIMIT + 1,
            ..ok
        },
        CacheConfig {
            min_tokens: 0,
            ..ok
        },
        CacheConfig {
            min_tokens: ok.max_tokens + 1,
            ..ok
        },
    ];
    for c in bad {
        assert!(PrefixCache::new(c).is_err(), "{c:?}");
    }
}

#[test]
fn eintragsgrenzen_gelten_genau() {
    let c = PrefixCache::new(config()).unwrap();
    assert!(!put(&c, &[1], 0, vec![]), "unter min_tokens");
    assert!(put(&c, &[1, 2], 0, vec![]), "genau min_tokens");
    assert!(put(&c, &[1; 8], 0, vec![]), "genau max_tokens");
    assert!(!put(&c, &[1; 9], 0, vec![]), "über max_tokens");
    assert!(put(&c, &[3, 3], 52, vec![]), "genau max_entry_bytes");
    assert!(!put(&c, &[4, 4], 53, vec![]), "über max_entry_bytes");
    let two = vec![source("c", "a"), source("c", "b")];
    assert!(!put(&c, &[5, 5], 0, two), "über max_sources");
}

#[test]
fn verdraengt_den_am_laengsten_ungenutzten_und_haelt_die_grenzen() {
    let c = PrefixCache::new(config()).unwrap();
    for n in 1..=3 {
        assert!(put(&c, &[n, n], 1, vec![]));
    }
    assert!(c.lookup(T, M, &[1, 1]).is_some());
    assert!(put(&c, &[4, 4], 1, vec![]));
    assert_eq!(c.stats().entries, 3);
    assert!(c.lookup(T, M, &[2, 2]).is_none(), "Ältester muss weichen");
    assert!(c.lookup(T, M, &[1, 1]).is_some());

    assert!(put(&c, &[5, 5], 52, vec![]));
    assert!(put(&c, &[6, 6], 30, vec![]));
    let stats = c.stats();
    assert!(stats.bytes <= 100, "{stats:?}");
    assert!(stats.evicted >= 2, "{stats:?}");
}

#[test]
fn laengstes_praefix_gewinnt_und_ersatz_zaehlt_nicht_doppelt() {
    let c = PrefixCache::new(config()).unwrap();
    assert!(put(&c, &[1, 2], 1, vec![]));
    assert!(put(&c, &[1, 2, 3], 2, vec![]));
    let hit = c.lookup(T, M, &[1, 2, 3, 4]).unwrap();
    assert_eq!((hit.matched_tokens, hit.state.len()), (3, 2));
    assert_eq!(c.lookup(T, M, &[1, 2, 9]).unwrap().matched_tokens, 2);
    assert!(c.lookup(T, M, &[1]).is_none());
    let before = c.stats().bytes;
    assert!(put(&c, &[1, 2], 1, vec![]));
    assert_eq!((c.stats().entries, c.stats().bytes), (2, before));
}

#[test]
fn aenderung_verwirft_genau_die_betroffenen_und_entwertet_tickets() {
    let c = PrefixCache::new(config()).unwrap();
    let ticket = c.ticket();
    assert!(put(&c, &[1, 1], 1, vec![source("eins", "a")]));
    assert!(put(&c, &[2, 2], 1, vec![source("zwei", "a")]));
    assert!(put(&c, &[3, 3], 1, vec![]));
    let name = CollectionName::try_new("eins".to_string()).unwrap();
    let keys = [DocKey::try_new(b"a".to_vec()).unwrap()];
    c.content_changed(&ContentScope::Documents {
        tenant: T,
        collection: &name,
        doc_keys: &keys,
    });
    assert!(c.lookup(T, M, &[1, 1]).is_none());
    assert!(
        c.lookup(T, M, &[2, 2]).is_some(),
        "andere Collection bleibt"
    );
    assert!(c.lookup(T, M, &[3, 3]).is_some());
    let late = c.insert(ticket, T, M, &[1, 1], b"alt", vec![source("eins", "a")]);
    assert_eq!(late.unwrap(), Inserted::Stale);
    assert!(c.lookup(T, M, &[1, 1]).is_none());

    let name = CollectionName::try_new("zwei".to_string()).unwrap();
    c.content_changed(&ContentScope::Collection {
        tenant: T,
        collection: &name,
    });
    assert!(c.lookup(T, M, &[2, 2]).is_none());
    assert_eq!(c.stats().entries, 1);
}
