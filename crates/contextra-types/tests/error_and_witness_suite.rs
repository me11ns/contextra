#![allow(deprecated)]
//! Integrations-Testsuite für Fehlerpfade, RequestContext und Restmessung.
//! Stellt sicher, dass Restmessungstypen und Tombstones fehlerfrei interagieren.

//! Error, Witness, and Tombstone test suite for `contextra-types`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use contextra_types::*;
use proptest::prelude::*;

#[test]
/// Prüft Konstruktion, Feldzugriff und JSON-Serialisierung von `RequestContext`.
fn test_request_context_creation_and_fields() {
    let t_id = TenantId::try_new(42).unwrap();
    let tx_id = TxId::new(100);

    let ctx = RequestContext::new(t_id, tx_id);
    assert_eq!(ctx.tenant_id, t_id);
    assert_eq!(ctx.tx_id, tx_id);

    let json = serde_json::to_string(&ctx).unwrap();
    let deser: RequestContext = serde_json::from_str(&json).unwrap();
    assert_eq!(deser.tenant_id, t_id);
    assert_eq!(deser.tx_id, tx_id);
}

#[test]
/// Prüft die Serialisierung aller `ScanMethod`-Varianten.
fn test_scan_methods() {
    for method in [
        ScanMethod::Structural,
        ScanMethod::NotMeasured("compaction pending".to_string()),
        ScanMethod::FeatureDisabled,
    ] {
        let json_m = serde_json::to_string(&method).unwrap();
        let deser_m: ScanMethod = serde_json::from_str(&json_m).unwrap();
        assert_eq!(method, deser_m);
        assert!(!format!("{method:?}").is_empty());
    }
}

#[test]
/// Prüft Bitmanipulationen und Flags zur Erkennung von Tombstones in Sequenznummern.
fn test_tombstone_bit_manipulations_and_semantics() {
    let seq_raw = 123456789u64;
    let tombstone_bytes = SeqBitTombstone::make_tombstone(seq_raw);
    assert_eq!(tombstone_bytes.len(), 8);

    let arr: [u8; 8] = tombstone_bytes.as_slice().try_into().unwrap();
    let encoded_seq = u64::from_le_bytes(arr);

    assert!(SeqBitTombstone::is_tombstone(encoded_seq, 0));
    assert_eq!(encoded_seq & !TOMBSTONE_BIT, seq_raw);

    // Flags bit 0 check
    assert!(SeqBitTombstone::is_tombstone(0, 0x01));
    assert!(!SeqBitTombstone::is_tombstone(0, 0x00));
    assert!(!SeqBitTombstone::is_tombstone(0, 0xFE));
}

proptest! {
    #[test]
        /// Property-Test: Tombstone-Bit 63 bleibt für beliebige u64-Sequenzen und Flags stets gesetzt.
    fn prop_tombstone_bit_invariants(seq in proptest::num::u64::ANY, flags in proptest::num::u8::ANY) {
        let tombstone_bytes = SeqBitTombstone::make_tombstone(seq);
        let arr: [u8; 8] = tombstone_bytes.as_slice().try_into().unwrap();
        let encoded_seq = u64::from_le_bytes(arr);

        // Bit 63 must always be set in encoded seq
        prop_assert!(SeqBitTombstone::is_tombstone(encoded_seq, flags));
        prop_assert_eq!(encoded_seq & !TOMBSTONE_BIT, seq & !TOMBSTONE_BIT);
    }
}
