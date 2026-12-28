//! Campaign Differential Property Test Suite for `contextra-store` (LSM Storage Engine).
//! Validates stateful LSM operations (`put`, `delete`, `put_batch`, `delete_prefix`, `get`, `get_at_seq`, `scan_prefix`, `scan_range`, `commit`, `rollback`, close/reopen)
//! against an independent `BTreeMap`-based reference model tracking active transactions, MVCC versions, and committed history.

#![allow(
    clippy::disallowed_methods,
    reason = "Proptest-Fallzahl über Umgebungsvariable (kein Kernlogik-Pfad)"
)]
use contextra_ports::StorageEngine;
use contextra_store::lsm::{LsmConfig, LsmStorage};
use contextra_types::TxId;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use tempfile::TempDir;

/// `(seq, Some(value) | None = Tombstone)`.
type VersionedValue = (u64, Option<Vec<u8>>);
/// `(key, Some(value) | None = Delete)`.
type StagedWrite = (Vec<u8>, Option<Vec<u8>>);

/// Independent MVCC Reference Model
#[derive(Debug, Default, Clone)]
struct ReferenceModel {
    /// Committed state: Key -> list of (seq, Option<Value>), ordered by seq asc
    committed: BTreeMap<Vec<u8>, Vec<VersionedValue>>,
    /// Uncommitted transaction staging: TxId -> Vec<(Key, Option<Value>)>
    active_txs: BTreeMap<u64, Vec<StagedWrite>>,
}

impl ReferenceModel {
    fn new() -> Self {
        Self::default()
    }

    // Ohne Zusammenfassen je Schlüssel: der Store vergibt jeder gepufferten Operation eine
    // eigene Sequenznummer (`assign_commit_sequences`).
    fn put_uncommitted(&mut self, tx_id: u64, key: Vec<u8>, val: Vec<u8>) {
        self.active_txs
            .entry(tx_id)
            .or_default()
            .push((key, Some(val)));
    }

    fn delete_uncommitted(&mut self, tx_id: u64, key: Vec<u8>) {
        self.active_txs.entry(tx_id).or_default().push((key, None));
    }

    fn delete_prefix_uncommitted(
        &mut self,
        tx_id: u64,
        _prefix: &[u8],
        matching_committed_keys: &[Vec<u8>],
    ) {
        for k in matching_committed_keys {
            self.delete_uncommitted(tx_id, k.clone());
        }
    }

    // V3 (`MFW5`, `I-1`, `I-WAL-1`): Jeder non-empty Commit erhält genau eine gemeinsame `CommitSeq`.
    fn commit(&mut self, tx_id: u64, starting_seq: u64) -> u64 {
        let mut curr_seq = starting_seq;
        if let Some(ops) = self.active_txs.remove(&tx_id) {
            if !ops.is_empty() {
                curr_seq += 1;
                for (key, val) in ops {
                    let versions = self.committed.entry(key).or_default();
                    versions.push((curr_seq, val));
                }
            }
        }
        curr_seq
    }

    fn rollback(&mut self, tx_id: u64) {
        self.active_txs.remove(&tx_id);
    }

    fn get_latest(&self, key: &[u8]) -> Option<Vec<u8>> {
        if let Some(versions) = self.committed.get(key) {
            if let Some((_, val_opt)) = versions.last() {
                return val_opt.clone();
            }
        }
        None
    }

    fn get_at_seq(&self, key: &[u8], target_seq: u64) -> Option<Vec<u8>> {
        if let Some(versions) = self.committed.get(key) {
            for (seq, val_opt) in versions.iter().rev() {
                if *seq <= target_seq {
                    return val_opt.clone();
                }
            }
        }
        None
    }

    fn scan_prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut results = Vec::new();
        for (k, versions) in &self.committed {
            if k.starts_with(prefix) {
                if let Some((_, Some(val))) = versions.last() {
                    results.push((k.clone(), val.clone()));
                }
            }
        }
        results
    }

    fn scan_range(&self, start: &[u8], end: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut results = Vec::new();
        for (k, versions) in self.committed.range(start.to_vec()..end.to_vec()) {
            if let Some((_, Some(val))) = versions.last() {
                results.push((k.clone(), val.clone()));
            }
        }
        results
    }
}

#[derive(Debug, Clone)]
enum CampaignOp {
    Put {
        tx: u64,
        key: Vec<u8>,
        val: Vec<u8>,
    },
    Delete {
        tx: u64,
        key: Vec<u8>,
    },
    PutBatch {
        tx: u64,
        items: Vec<(Vec<u8>, Vec<u8>)>,
    },
    DeletePrefix {
        tx: u64,
        prefix: Vec<u8>,
    },
    Commit {
        tx: u64,
    },
    Rollback {
        tx: u64,
    },
    Get {
        key: Vec<u8>,
    },
    GetAtSeq {
        key: Vec<u8>,
        target_seq: u64,
    },
    ScanPrefix {
        prefix: Vec<u8>,
    },
    ScanRange {
        start: Vec<u8>,
        end: Vec<u8>,
    },
    Flush,
    Compact,
    CloseAndReopen,
}

fn valid_key_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        (0..10u8).prop_map(|b| vec![b]),
        Just(vec![0xFF, 0xFF, 0xFF, 0xFF]),
        Just(vec![0x00, 0x00, 0x00]),
        "[a-z0-9_]{1,16}".prop_map(|s| s.into_bytes()),
        prop::collection::vec(any::<u8>(), 1024),
    ]
}

fn key_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![Just(vec![]), valid_key_strategy(),]
}

fn value_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(vec![]),
        (0..10u8).prop_map(|b| vec![b]),
        "[a-zA-Z0-9_\n\t]{1,32}".prop_map(|s| s.into_bytes()),
        prop::collection::vec(any::<u8>(), 256),
    ]
}

fn campaign_op_strategy() -> impl Strategy<Value = CampaignOp> {
    let tx_strat = 1u64..10u64;
    prop_oneof![
        (tx_strat.clone(), valid_key_strategy(), value_strategy())
            .prop_map(|(tx, key, val)| CampaignOp::Put { tx, key, val }),
        (tx_strat.clone(), valid_key_strategy())
            .prop_map(|(tx, key)| CampaignOp::Delete { tx, key }),
        (
            tx_strat.clone(),
            prop::collection::vec((valid_key_strategy(), value_strategy()), 1..5)
        )
            .prop_map(|(tx, items)| {
                let mut seen = BTreeSet::new();
                let mut rev_items = Vec::new();
                for (k, v) in items.into_iter().rev() {
                    if seen.insert(k.clone()) {
                        rev_items.push((k, v));
                    }
                }
                rev_items.reverse();
                CampaignOp::PutBatch {
                    tx,
                    items: rev_items,
                }
            }),
        (tx_strat.clone(), valid_key_strategy())
            .prop_map(|(tx, prefix)| CampaignOp::DeletePrefix { tx, prefix }),
        tx_strat.clone().prop_map(|tx| CampaignOp::Commit { tx }),
        tx_strat.clone().prop_map(|tx| CampaignOp::Rollback { tx }),
        key_strategy().prop_map(|key| CampaignOp::Get { key }),
        (key_strategy(), 0u64..100u64)
            .prop_map(|(key, target_seq)| CampaignOp::GetAtSeq { key, target_seq }),
        key_strategy().prop_map(|prefix| CampaignOp::ScanPrefix { prefix }),
        (key_strategy(), key_strategy()).prop_map(|(k1, k2)| {
            let (start, end) = if k1 <= k2 { (k1, k2) } else { (k2, k1) };
            CampaignOp::ScanRange { start, end }
        }),
        Just(CampaignOp::Flush),
        Just(CampaignOp::Compact),
        Just(CampaignOp::CloseAndReopen),
    ]
}

async fn run_campaign(ops: Vec<CampaignOp>) -> Result<(), TestCaseError> {
    let tmp = TempDir::new().map_err(|e| TestCaseError::fail(e.to_string()))?;
    let path = tmp.path().to_path_buf();

    let config = LsmConfig {
        path: path.clone(),
        memtable_size_limit: 2048,
        ..Default::default()
    };

    let mut storage = LsmStorage::new(config.clone())
        .await
        .map_err(|e| TestCaseError::fail(e.to_string()))?;
    // Retention (`retain_key_versions`): ohne Pin verwirft jeder Flush alte Versionen.
    // Der Pin auf Seq 0 hält die Historie, damit sie exakt prüfbar ist.
    storage
        .pin_checkpoint(0)
        .await
        .map_err(|e| TestCaseError::fail(e.to_string()))?;
    let mut model = ReferenceModel::new();
    let mut model_seq = 0u64;

    for (index, op) in ops.into_iter().enumerate() {
        // Bei einem Fehler nennt die letzte Zeile die auslösende Operation.
        let text = format!("{op:?}");
        eprintln!("op {index}: {}", text.get(..60).unwrap_or(&text));
        match op {
            CampaignOp::Put { tx, key, val } => {
                let res = storage.put(TxId::new(tx), &key, &val).await;
                if key.is_empty() || key.len() > 2048 {
                    prop_assert!(res.is_err(), "Empty/oversized key should fail validation");
                } else {
                    res.map_err(|e| TestCaseError::fail(e.to_string()))?;
                    model.put_uncommitted(tx, key, val);
                }
            }
            CampaignOp::Delete { tx, key } => {
                let res = storage.delete(TxId::new(tx), &key).await;
                if key.is_empty() || key.len() > 2048 {
                    prop_assert!(res.is_err(), "Empty/oversized key should fail validation");
                } else {
                    res.map_err(|e| TestCaseError::fail(e.to_string()))?;
                    model.delete_uncommitted(tx, key);
                }
            }
            CampaignOp::PutBatch { tx, items } => {
                let batch: Vec<contextra_ports::KvPair> = items
                    .iter()
                    .map(|(k, v)| (k.clone().into(), v.clone().into()))
                    .collect();
                let res = storage.put_batch(TxId::new(tx), &batch).await;
                let has_invalid = items.iter().any(|(k, _)| k.is_empty() || k.len() > 2048);
                if has_invalid {
                    prop_assert!(
                        res.is_err(),
                        "PutBatch with invalid key should fail validation"
                    );
                } else {
                    res.map_err(|e| TestCaseError::fail(e.to_string()))?;
                    for (k, v) in items {
                        model.put_uncommitted(tx, k, v);
                    }
                }
            }
            CampaignOp::DeletePrefix { tx, prefix } => {
                let res = storage.delete_prefix(TxId::new(tx), &prefix).await;
                if prefix.len() > 2048 {
                    prop_assert!(
                        res.is_err(),
                        "DeletePrefix with oversized prefix should fail validation"
                    );
                } else {
                    res.map_err(|e| TestCaseError::fail(e.to_string()))?;
                    let matching: Vec<Vec<u8>> = model
                        .scan_prefix(&prefix)
                        .into_iter()
                        .map(|(k, _)| k)
                        .collect();
                    model.delete_prefix_uncommitted(tx, &prefix, &matching);
                }
            }
            CampaignOp::Commit { tx } => {
                let res = storage.commit(TxId::new(tx)).await;
                if res.is_ok() {
                    model_seq = model.commit(tx, model_seq);
                } else {
                    model.rollback(tx);
                }
            }
            CampaignOp::Rollback { tx } => {
                storage
                    .rollback(TxId::new(tx))
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                model.rollback(tx);
            }
            CampaignOp::Get { key } => {
                if !key.is_empty() && key.len() <= 2048 {
                    let actual = storage
                        .get(&key)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    let expected = model.get_latest(&key);
                    prop_assert_eq!(
                        actual.map(|b| b.to_vec()),
                        expected,
                        "Mismatch on Get for key {:?}",
                        key
                    );
                }
            }
            CampaignOp::GetAtSeq { key, target_seq } => {
                if !key.is_empty() && key.len() <= 2048 {
                    let actual = storage
                        .get_at_seq(&key, target_seq)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    let actual = actual.map(|b| b.to_vec());
                    // Der Pin ist durabel: Die Historie bleibt auch über Neustarts exakt.
                    let expected = model.get_at_seq(&key, target_seq);
                    prop_assert_eq!(
                        actual,
                        expected,
                        "Mismatch on GetAtSeq for key {:?} at seq {}",
                        key,
                        target_seq
                    );
                }
            }
            CampaignOp::ScanPrefix { prefix } => {
                if !prefix.is_empty() && prefix.len() <= 2048 {
                    let lsm_scan = storage
                        .scan_prefix(&prefix)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    let model_scan = model.scan_prefix(&prefix);
                    prop_assert_eq!(
                        lsm_scan.len(),
                        model_scan.len(),
                        "ScanPrefix len mismatch for prefix {:?}",
                        prefix
                    );
                    for ((lk, lv), (mk, mv)) in lsm_scan.iter().zip(model_scan.iter()) {
                        prop_assert_eq!(lk.as_ref(), mk.as_slice());
                        prop_assert_eq!(lv.as_ref(), mv.as_slice());
                    }
                }
            }
            CampaignOp::ScanRange { start, end } => {
                if !start.is_empty()
                    && start.len() <= 2048
                    && !end.is_empty()
                    && end.len() <= 2048
                    && start <= end
                {
                    let lsm_scan = storage
                        .scan(
                            Bound::Included(start.as_slice()),
                            Bound::Excluded(end.as_slice()),
                            None,
                        )
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    let model_scan = model.scan_range(&start, &end);
                    prop_assert_eq!(
                        lsm_scan.len(),
                        model_scan.len(),
                        "ScanRange len mismatch for start {:?} end {:?}",
                        start,
                        end
                    );
                    for ((lk, lv), (mk, mv)) in lsm_scan.iter().zip(model_scan.iter()) {
                        prop_assert_eq!(lk.as_ref(), mk.as_slice());
                        prop_assert_eq!(lv.as_ref(), mv.as_slice());
                    }
                }
            }
            CampaignOp::Flush => {
                let _ = storage.flush().await;
            }
            CampaignOp::Compact => {
                let _ = storage.maybe_compact().await;
            }
            CampaignOp::CloseAndReopen => {
                model.active_txs.clear();
                drop(storage);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                storage = LsmStorage::new(config.clone())
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }
        }
    }

    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(200),
        ..ProptestConfig::default()
    })]
    #[test]
    fn prop_campaign_lsm_differential_simulation(ops in proptest::collection::vec(campaign_op_strategy(), 1..100)) {
        let rt = tokio::runtime::Runtime::new().map_err(|e| TestCaseError::fail(e.to_string()))?;
        rt.block_on(run_campaign(ops))?;
    }
}

/// Verkleinerter Fall aus CI-Lauf 52279788859 (Linux, 96ee88a61): `No such file or directory`.
/// Seed: `tests/proptest-regressions/campaign_prop_lsm_ops.txt`, `cc b5e26215…`.
#[tokio::test(flavor = "multi_thread")]
async fn regression_no_such_file() {
    run_campaign(regression_ops()).await.expect("Kampagne");
}

fn h(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2).expect("Paar"), 16).expect("hex"))
        .collect()
}

fn regression_ops() -> Vec<CampaignOp> {
    vec![
        CampaignOp::ScanRange{start:h(""),end:h(""),},
        CampaignOp::DeletePrefix{tx:6,prefix:h("000000"),},
        CampaignOp::DeletePrefix{tx:2,prefix:h("00"),},
        CampaignOp::Rollback{tx:7,},
        CampaignOp::Commit{tx:3,},
        CampaignOp::Compact,
        CampaignOp::GetAtSeq{key:h("000000"),target_seq:65,},
        CampaignOp::Commit{tx:1,},
        CampaignOp::Compact,
        CampaignOp::Put{tx:8,key:h("5f7a6676783438395f645f6f5f5f"),val:h("0a09094f7075455f3772755a725f5a6c"),},
        CampaignOp::GetAtSeq{key:h(""),target_seq:64,},
        CampaignOp::ScanRange{start:h(""),end:h("08"),},
        CampaignOp::Commit{tx:4,},
        CampaignOp::Put{tx:1,key:h("01"),val:h("08"),},
        CampaignOp::ScanPrefix{prefix:h(""),},
        CampaignOp::Put{tx:2,key:h("02"),val:h("eb74c1199bf1fd5469efaf7c44cf8e722e542a43ac7ec6e6e36e8673fb7c8f9f350bd42f19f605edd0bbdd6922d6591a98b0ce01c526a417a10dc8cd0e9f93f03e2b284e63426f122128ba28e335981a33444eed5fa585cb1ed4a63372b483750f556e70aefed932edad3accaa2589ea86aff69169427f047b923f30d8461b2e44dd1e1ee60f731e2585c4b8123b5b03906f35fef52b1057b4249a892b928e2df5e602b14db9864926c758765be39b4852b7aea9ed60f9180fedefbc8309d6391848352e24af2dfa7813422a9a525c38688faedb75b451288a16c4e0fbde723c80e391520a72565aa147e4c93c48251a4e0ce4c851728f0683be957cf3a22016"),},
        CampaignOp::Flush,
        CampaignOp::GetAtSeq{key:h("61716835726834736f"),target_seq:10,},
        CampaignOp::Get{key:h("04"),},
        CampaignOp::DeletePrefix{tx:7,prefix:h("06"),},
        CampaignOp::Get{key:h("cc567db7220324d29ce58d55d3b4d714125d8449f1e8e82ebfd61746fb2fd6eb9372325a7bb81baa06cf86e5faa2591ba808b5291dfbfa7508f79d258c8fd94ec1c51b0854c24e50d2683d9575ad92046a64fb2a6630904b7c55f94711221359229f8e72da5f4303e768ba583b89a6391f8b36b33ea83db411d251918bf144a83d31b7c2b32c760f617a8ff76f146ccddbc470001e32ec229098d04af5f40ee0bffa412f3bca0d90c8e0e164dc383c49d668be5cdb1cf3e946102e4e60afeabcc6b2a012c62056a23bc233fc9bfe0e6b808d7bf39aee574dd34d2e079a3282af6e0b0c0e6af5b58bc79cbcf64f1501ca80888e99afe7eb9326ef88f0ee790ad9e466095413ac169cb0260a9b9b93dfdd2ee7d360e219c6024a399aec51c4d6ac665e86a43a18a2b19840b784861270798e7440d446a6edbc1e14beb8273736eff899cd61c3abfd682d1b3ecc14e3f412c85a6b5ff71827df8954e36cb8cfad3b2d853ad3a4ff4c52435b464e61fe35c65907cc69dfda5f1975e3754727e8dd2a3470ac00327f05dfee36e3f1e9a87c3a4444c2d686a5506c2aa0ba8ec76acef60a0cd062d4d0d34603b203bb78e6ad588c372a70ba0ef621a37eb2151bef35eefe7f0ce6f5d574c6274735cd99026be255ebe2dcef3c278c9583c9b01ca83bea47187e7a3d6ad54248c8b52cace02192b0023128f1923bf78cfecf9b5d4382a46da3cae714ba0d05021a0b96d46bf0bb8637643c1a9b0ea8e32e3e9386630f6cb402606d2d3fba66b19552a08387bdec4994258743b1dcf41a319027c81dd3aa226daf3a7108ddcbd6c74af7499241deefa480af293781e0b44c78cebfaafb4eed2287d0a44ff8eca6653cacbc2ccbbba2e60dc897642dcf3df8d2b1fc0bd658dce701bcb4f1369f6e22ff69e90035ec8374d8bbf66977d5722798047618d4563bbd57f386ae4071b0e5a730a362ebd831eb472d4e5be297881a241a6c200923b4604eee193333806312abb6aedd8da545898368ab3e91bb608908a3f55e573de2c1624304f186dd3385411f509031911326f483990d2667d16b8895239977bc48c1336bdc67f4719e7a864cde9a327846c33e4ff98f4678f725e19597657978f7f91412d1091506aa1f553a6d6ee1413c5dbfac9deb2f00c6c1d2f8590fef962c7f757d9f457a3e81746caa61b4ec7a39aadc853f49fee88935aa64b337d2f00b600be89f1cc502bfdfc0bbfe0c3fd3090e72f034119d2f49bc7e242c12d7403d4efa442e09fc947b353b3e6498407a2d83668e2fe8dbf53dccc28f0defadfd126037255f568d6c2a75bd0f36fe6c03af5eba153d3ebade69eb4a9dabf88e074508feb66356482992f99a2b90b5bec1424394683dfeeb2cc9450af0ea1e76fad11b10e4f0bb5fbaf83a36cc77498c808523214d1f3321875a1ad8236fa2c9a3"),},
        CampaignOp::Delete{tx:1,key:h("ffffffff"),},
        CampaignOp::Get{key:h("07"),},
        CampaignOp::Get{key:h("ffffffff"),},
        CampaignOp::CloseAndReopen,
        CampaignOp::CloseAndReopen,
        CampaignOp::Rollback{tx:1,},
        CampaignOp::Rollback{tx:8,},
        CampaignOp::CloseAndReopen,
        CampaignOp::PutBatch{tx:7,items:vec![(h("ffffffff"),h("640a090a5343"),),(h("09"),h("797a767565645f774730484b09385f3157320909"),),],},
        CampaignOp::Put{tx:7,key:h("1a0d4f1fa881c31d6123405cf77cf733d2b12ab1958165ab69245efb0570d18971fe53babc001d7e24ac865c62a5dc4ecf432ffbf0b8cc03bd5fb751c4320bbafebaac1f6c709fb8ae69a4910b27d03224b9037c3412024f6a52c91106269d92720490f5cc7557c133695eb043745a2b57c152c0536cfba6614f1bdfb8dfd83394d7c575ddcd1d5e70acf3e0890bde9ebc9aa848cf7d0e0038f5695ffc16220e0e9dbb14988d6d63172e39dec1da1c28de8b508bffed5e66e392a1fb5d97bc009aba6acb04ecc444363dbf76e3450f18514e3c0b33f5e485ffadeeb962f140497a629442d4b35d3ab34215a6f25715b09b7c8f70c5d0b9f0bf2df7362c2dbbe07e82b9304ac86145e2994c0865eeaa805c33b79b7b3b140f85e8398fd337a503954c4115858dce5e5a2572d46255c54b5b6897d7fdb474c7612000933ce99b33a8d38ae226021449209dd320972bc8ad0f576f3f20318acd0ff87be9dabfef839bd358379e2b730719a5db2b2892feefcdfe255e315dc8fa2556d390c89966a219364b14397626e76480fe9bc5bc3bac2f6d392102e9d79e9bd8485a4ad090fe0fdf3fa93e22754536e2a287a5691646605ed1a333974d5a5607685e1fe8c87ccaf1e568e2ab8f42c942bef6115a62f78116f860b8fe8d8e158a15f54798946f6581e9f86a7090e6d049fdda9321c0b17f04c4ad334977b9de4c425c98cbf5e372d46b3aca3a8acab3fae287d4f2e030b5e9d5bdda4e14d2446bd7668e8ab07deb98664a40ce8be5591b0718f8a3e388030ef09099c684ffd347d7196147d7f848e8ace9f07e1fdec0a232325d4aa4e31933ca7b60870cce2d5d63b57d6aa9ea8eed9846ed9a9fb28af1d11ae7833c492356009727c7fa3731c15e948337a401c6139ae111b3e8a3a31c27b460f0e49dd86452569fd8ccbef3652e1ccf5a02c5b45caf3a4240d52876e91480bf6072b2afdefcaea36f3084cc36a90e8e75370703b4c5fccc9ead646bb9c51b5b5a5e1519d99561f68b3e95d05f1deeea4fd7dc7d1c621c47cb088f7d0d757fc1c50227c9f990992040d3d710826e5eedcc544cbc5672a8a2d6863e025995c26e927c9f827e156291a0bb361ac44c33ffe712a5ceb2d4a0ac8480f8dc367d98e4bfa6d5b1cb8d63653412ad08139e732fb7d1efba237c09cdc43ed2fcd6e599f52ab8fcddd6669a829dcca07a55405c4a956c9a9913aaef594d368cd0d4f45aace32d87574cab27910cd2015df513593abd7f7eb97b0b55eb261e31065fa6eddac93cd8e5e43cee00b47fde24c609949cd15499f7d1862f174b51b1f4d04fbbc11508b264c6d9658f6016a047f08551073bd898c870d27e1ef34238e64457f5886e2fa4fb99768df07ca93faa12e6e70bf00f78b241f3e778f45f336a9425352a0b01f913e601184186c8742921870fa51d761f"),val:h("01"),},
        CampaignOp::ScanPrefix{prefix:h("5f3665736c"),},
        CampaignOp::ScanRange{start:h(""),end:h("47d4ce41c3a2729481d2a47cba662213c1d8ecbc379052b763e820da81f1403c02395e2f2849ed827c6b83a3513b8bb78191d8288cf6e6e80cd6f45c6532580ca980feb2c371c891d5e968b3af82a3a84f4a75bbdeb51af397438062dc35df6256e1bf4d2a882c7c72a1b179f6f4886ef6c94afd5eac654c9e8d9d54dc734beb5befc93c094d9bd5fee70cdbf3714798bf3604a39c8f6237d90cec5a89fd2feb25c78bb28a58fb0734737038d6e73a31e3b8d27d433493c9352baa948e3c342799e027633cfb7903534f953dcb7a7214fa70d488f8e73be325ac09b8f92b44987d2a00b72652f3824d486720f29dc7d1e357e0c2ee2fac8475ecde17ce6a33ef02c3281c1794badefa7727c9ad6ec74fe783481b30a0a71507d50857a9e373717c4b0a563593a919acf38bdc02f925811d5c6f598c6abe2a22d607608eaac06a1c25444c6cbd523d5289381fc54f5d9d862ad2097f5be88cf28261665710ff3dc360718510bfed2f2d5f7f107323960840d52763b6a38a0cb63b2832a0b5c77a8cd38f5697723ec50a1ef02940dcda9fe115331c996fa3db0d5a4af1771f904573871b0a0f566b7c7d7f19aab849b6f42690f260b8046557eb95040138ccbca9a1f34dd78bb01e67f7af5cd0bd3af1c6a758f88ee5b53a3d9d6df8eb6fd47eda0d559bb4af4fff83cb336ce12b1b5321ed6ebe6e0520ded8c78d9e4b52ad91f46a78cc95150816c468384d85b68e39d93d5845e9ae9e84622218c4d444b58ad93d93b3da4f1712f818dc40565c55673ae794951908e17c3e1e56a006cb97918954ba6e5499b2fc7197137b0aa90ec7510135e4c3d3d3af90d89426daad2520ce7bf76a7cb072af3be5ee978f4a48206910506eb946675eb4419a190b2f383f2507a8ea52299acda50409a3aa17a06db808c48a7d6358acd60b561f62fdfde9784fa99c81bee50e47dc8442263a2899846b7030e47b592bd7d61dce2ad4d73cdfb0d52468f6a3963d258a41cc49be9fabc3040b34f261e3fcf7be13421cb15c5a7567d28bb914fd91740ec230f231e44010bae73fe9f62857440d9140e058e420dca7e22ce33974536150a400237d3ce1d9e93b7866fa5593ec47c711a5d8365779bbe1ddab72306ec4b8e47699e2764c269c0778fc3e5c9bd5104c4688a55c910d2b9bacb4a1897c3cc2b5de93f8b60a6a751e658c32903c469212dfd0e9e43a554673125848103d214c7227b5f8b2385bbd8b7d6f50b0b4f13186337dc427e7b089d0c822b3a261ec3bd75de36db896cdf7ba0f297a6a465c5552004fec0a23620dd0166c1d6ed00f2f9d00ebaf936eed9b58308dd73d918f621b2a3497940b176d61416e078214b5cbdfa12c087268ade2571ab21be607ac7ac798b4aa72aa6892eb75590f46a6dd886676bd26fbceaf51485d41c80cdf74bdfaa982270253"),},
        CampaignOp::ScanRange{start:h("782d0404cf48711837236311f8a73394de81284ab5269247e9b2cad6cbd0451a4ced5c505f7e6e1664caba3d3b112fd450c6ea755749af5ddf69608bf977771f88f4413fac224ea1911a3a3a6fd35f0bf282479b562d3c6bb011ff61e47fafa73976ca89b2acdbe8ff6aff20ab2069afc03e892562501a8b7813d0c8b5ce9f24b4c2e61bf343a76713cc9dead87763592e87f305fa52a5b33e542f347ed695108ea7f8dfd802eecae33b8d2c5910ffce2e511e18ecd4e8cdef2d06b2adbc769731a2b0056a227c0ef1314e4a2b558f15c0342747a36eec93f222b8acb466e5def302793835b269604437d5f1cc5b5e815cf77cde617adbb68b06ab759e73ad74d36f5a19a24e1feb2c58b71f2704f751eaccbd2f945ec7c9c9225bfd3bcd34f2ec7dbae6135b20ec4cae7f5502c9feb3b551ff1a817597f0eaf56890467fbb399bc2c10ffe57fcbde4039baa4e67c3f11cad3b01c9e0781b48f1e46796f9c8f359307ce1e65e80bff59451a23cd118a764d7dbe5593abac19d6d0111c6e39fc5c80361544458a98f43089307512a5cd13d41dd1dc996f6fc3f56717c3d7bce3ce990b0891f4368d249bd5d38b3752f82de84b03b09111e2a345f0608c78cac3f1f42c18dd75b65a280483d1db5d5e6460696f3d15715edcd900d3cb94e8cc871914d89b398194990c496f61752318fe3a97acb85189cb81be540096e9a8287d7a3f427eefb3922b102f8d232c524c3b24fbfc23f0a68173c1b0e3b9ba5f4e447cc3f6100823130a0b1dfe40b4313c2d3d56998d032f5bdbd11f0be339df8fbd4a2937a13e10dd91fb0a9c68c2dd33fc1a8fd7b7e342e83dec522e1f6fc7ca57403a27b7cf6ee19cfb91a611578def435e7d82b3fe2cbd16a68d9ea453e5151ed79896c755f3eaf7e9ffb1dbd0cea68897199a2d3c8d360b3e3a266e74ea60b5982991ab859e24c8f4c5235b3d345625979589fdf9bb5d82d19fdef178bbf6625e0a14369b5743e4f3dea5fbec8e605e3d4628fd1a57d1df177ebfedc8abe76dbc1f005347994cab906001c952758e175df7b02e412cdac460a9ceb5bdd537028a9be0d1479720c51fd1129706b96551ffc81f4dbc62dcd545fdcfff0ccaed8c926d56f1dc41ba657b6ab4a70b0b1f00d0a6677989c49dcc37f61dfca5e80dd68a0d812c798441f6d1621a6cbd97f093901f7869f4099209aee1004222d204aec948bc9230a1a6caaaf235087fd9483bc6dcc66a74fbb4962b70e1634cb468209b1a5273a9e8b26743c0d5affe30fa626758bdb8f1e6670a6d7b6431ae87d82c237af6397ecda77327d9b34f1b7bb052d9b740f74b001b39c1cb38aaded0e5d3d66a35a260fbc886b0d0114057010c84382cdbfb5cf15ff0f4d0ee14aedae48c823525f7f9347a227d12cb815cc2ad9882b6b38c1c9850d76b4eb89152577910a"),end:h("ffffffff"),},
        CampaignOp::Commit{tx:6,},
        CampaignOp::Rollback{tx:4,},
        CampaignOp::Get{key:h(""),},
        CampaignOp::Flush,
        CampaignOp::DeletePrefix{tx:2,prefix:h("3066356830666b"),},
        CampaignOp::Compact,
        CampaignOp::Delete{tx:2,key:h("81f89178ad4194540c2c4d0281e9ac5d6e24dce1e77af8796a628e4a4d9840fdc616be1e93faa047a97f2ae55b5b5e93983ada27ac84c355d56ad19dc0b70dc73f1fcd7e457a7b5793affa326a783fe1e44429e9c8e5ad23330ab4316aebaa80e06de13aee78657c639fa9332409f4d6f22940d29f1d540afcffa2b390c384f4544a025b8c613f819f1a8e0eea9d603354f979a0d81928c87e387727789f7537e024d76e129d07d29147ed920112c542a3c3127a71b84daa9d50bfb81ec6063e3e203b21379d25701e36ad2bc6cb1826c373349400154a1c8d1b44c4c95cfafa66fd0063cad6c19bc2ecde8f1b5ae32d47a8717e637b7f2d7feff65740be87d473770c66307e09dab7a9558fe583e9e4fce7c9ce2dd250f5d388107a0f7d8760f950d84f5041d633f1e899451a330c22fd0dbba9cdec799d45bed4e6977d9106bf0e077ff5b65d1297d3e88b8fdaf553a3639e358d0cd0c4d91dc373755b657d4d220587c7b387cf5ca74cf4639a3c038872e66cad894a59adf07d44fd7c9ed828f86923e7d27a2eb065473204c3651f3a5e9058dfeab89abb3c61bbf72507ecc30b916ea7a09cdc97509d5fdd3d5e6c5ff7597ae625ee05dc47e99f6c8fcc5ba63f80359ffb937479fd2cad59df78624074f158250481b757415399c123689633ef7f25c60a31d7629dc1b660b56ff5891b3d0e61fd603edbf8e2975f62dd18e4385f78cdde6ae2c9791662d04561311a16a58eddf3e1b91d853ca4077c37c9305d93e924b8204ecc85f1660a75a7284af20f4b03a6b22c1661ad042242571607218d1bf2503152b5763706fcf727697888ee9b81af43124463961b5cc0fe276a5b2ff42aaa4e9a7ede91d4c782f8905d62ef2ad646ebf22e1732d02c7f001f775c85f06585f4dd6058112ec445a7a4335ea6c0da171a478cb511bf1981416330fc3d1f15c2ef55e06890bbb0dfb7ab61878ca482bd561a6589391fd4eb64f38db393e663fecab87ec04d986d05dfb64a769fbf08e0e56eda4489deb5275deae7e2eae612adeef933ee2cdcdd425eb3dc8f2e7f83eed75ca7504286ee7416ac24246999d8a7a753ea2801208949f61a5b2a64de6096a9f21978a60a543bc93f93c0d98578b4c35165c41a8ce7a3703be19b10d43f3f8790b57469a20a82436efc5f58dd497b07ce7419db13354740c94a6fb8a83f9b3f4a8e0df68d2650ddd019cd754bc46789924761d0e5eebdad176416496ea71cbe383a9b232ad5061cd75ac0025933feb1fff99d69d85032c1aa70257f5b1662eb3d25b31d0f78a5788b23f83ff397ecddceadbd23003b83eae80bf312a4815255cd1cde9c29a118a9810bfed0b57c029b5f0517273c911dc49210fcd7a9b05e8ff73c473aa4f94d77ba2fccc0837963fd4a204cbbd16d55b3364452652d08d8118684e24d14157f736d"),},
        CampaignOp::GetAtSeq{key:h(""),target_seq:0,},
        CampaignOp::ScanPrefix{prefix:h(""),},
        CampaignOp::Flush,
        CampaignOp::PutBatch{tx:4,items:vec![(h("d372fe01c28ef632cb2135933d1cbaa0fafa916c2ca778ad7d208c1e162b76d6e0037568300f266ea94bd7a7d8f3d74d0511bce78c9de639723560574b254f4938b039cd656fe3894eec19bd725ee9a950b642ac0efea02ea917125cda704991e8c75d838c68c8ef20a277d6ab4c41694e42c7c4cb8a2a1ce4ee8f73fdf542e7d9b2cb3fe28dc1ab3277875ff38a915b58a091c64bc95965de71c8ecdaf173e2a5910ea62f57260c7a0f3786ee40f93ede5a5e671fec82e59ec8423d12b83782b2577093be0bd2d0651bdddf4390e271b8c2553ba5ec2cc7057cf731a7a0e336e06a985a35a499b12b201fd213c13a686f5fff9dc9af14ce95d7bfe1739df020d4ec3a8afef95214052c3cc25e63c429624be49021cac91a0706afd07387820bff7bfec9475d1cf2b6a3f79f3c00d1056173755ed0e7d3d8be31d7e44568954d0c0012f5644bcf34cad313c1bebba8e7bed0c751fdb1bf315bdab1cc12b35a8137d12be318750bd1e8708c3074404aba57204bc73f57a3853949a8f74a966e50161e8f6efd278f0b2f03c10a04843f2928f7888117bf8f42a4b1ff4aa02971d8481e69153806340436ae1bd273e5db77cde58075b25f72e4b324575ecbbc272a5729b9b3c662aafdb1d56d80fe6850dc238af7011bc572987049ebbd72d4ad00bd42e8d668fa7d010d579a018daad94939a2dac511dcce7031710b4c92f4c4a9bdbbfeac8f14e8bb65971a2ab99f7db005da34c6890b2953094d2b3270f28aadff261b32977a33c4143d396cd42a9a74decc1a74e3e40f624ebca9ec71774da501c030248754a89f0a5ee60bf97579f5fe6547a039008236a4b6879737c6ea53eec92afea0881e9495a6bfc1fbaf6188ac82323066e6e521da704513050f1508e1b72705aae5dc4466370c23062538e63699b8c2d47dd75712206500687678d046171372929fa501f5d8896c7ecc4fc7161cfeda74d22976cb2762ec7fee9f2a4fb9d77d964cc86ac25f412e3a1124743dcf1401fd85ecc5ec74507199d895b9bc3054b1178e3015b0c5a8fbfdbfbd2fbbe57b865f35e6889f8d8c62a7a3ac20120b4b8dfee341acab60c19729725435d088148c0b6b2dc6df9a24e6da3ceca7d5c612e951c55a78fb5d45ce67276cdb1aa77d0dcbf6b20bcf132de0d85eb9a95f84546d3d90813d2be98a38f0c3671de7ae7c80a151de2fc7e240b18ca0a17268c2a1c3adee5dd855e2c1a8c282c127fe79649eda31b4fa6e4ff3fbe120154d0762b02715c1f139f11bb32097a70ebc35ec938f4985a3a0de8cd8e48e1c972d08d4ba3f4b5748fd0265f7cc0280fd23db172ab4bb5ef711877580598e9b2ecce99a48ded18d78552cbf65b72494f55b49127559ff92e1a987bc9f9e7a9333052a698ce669dc3cbc071a23b13b5a8ff9983743e0386856226b9bde95e347a091"),h("05"),),],},
        CampaignOp::Commit{tx:4,},
        CampaignOp::Delete{tx:9,key:h("e5757843353d8fdb56d11fad6088674239b48bd76b441ff524476138db2b407b428a74f30fefdba08ba02d6e1126af4bb05c48b5b6e1546ed13229b855a2fcfd8e36c7758a1cde38c0fb036c6cabba029ae1885e441eb2df5a63e5fb084399316c01923dc2ad461303335f35713412805365fbb59fa3d9c0420077dafbdc605420045cc5fd3b5074fc803f692e6d580a52b47090076d271a0840ca230569f57bf915453c118de5ee5e3bf3f931b59eb71c61494ac90b235a277887deee8e59fe609c8ea817efb00fcd55db0c8cb294440f00287bcf231bbb4c5783a1f6a345595dd30e1c9d9072ef995f6258fe4db7f91d9c6c1d7339335d4b09c325fb2fc13ee3b53523abe9c63c7eb9fcd6f084392b5742166487a0fa3a7db8d78e5c069930e83e4c926ca7c705648a9b12df23ca214ac47bc2e877465abb74d71a1befb9be7d2c7e546676a6a166b956e0a04bb591993918611f1e43f8d8ddba032950f41e21c5d22c7b31bd42f546bcdf63adc01897fdf8706e48e9a67969591ea80ecb6fffac4d61c6b91e39da134448b938c1bcf9093c06ef2f369b3172078e84a78ec3fbdd10e08fd4128c8c0c3ef99abcab9119bbf29169172bd2cc0cbbcd1d2360b8a1f0b6a148ce0054b40bd01bb22d44c3f1f2eb90dcc3fe71f7087d09ea849006cb52a85637018a104e9838c130c0d5c2c151342569cd0e2fb7367a53599e4dcea1ea7198e38dcd4953619be731ab46bacd58022d74ec4f4b98d4580773912642ea3eaa3b15be60cd9ca5f698ecf835bb0e91dd8b7f6a84690016a8e0146276d2c135d9cbe18af18f3df8c4cb75cd37ce315e3c67d8a9e819284f2570be1eae7eccb8cfc8d586d66f0d268ee5a798e46e8fbb804e9a73b9c745a893e0fb42e1b4b4fd32d4755278b03bf72d8eb93b634787d31384a089a4018c1b86c7ff2186b5723c8687879360b6f1c09ea64b5413d09ef4c2bbee24f91b72712ff506c5aa635648330cc148212f31f32a393ab500ee54e27af857268a1981962c20467124052bdaafa08b078ef6ad971093c140ed6959e7080ec5df88c6ef3d7a670c6331ac1b10cf837286a12333cd88508f510ac3004f11a261e1bdf93d4a08ce01174f5e2a5113c78243912b7117ff849eea912ffd4aa9f5e9b6c5cb31304ec0b5763698327e6e7650eb155ff8245c7a1e00851be2a4823de60e15a1ae26ec7e94b4bda3939b8e3d5e2bd05eb9727575d3dc96029446c0686c849f8c92b12797a33a2e51a168605619b27b8ec18d4514dd19235210d0c801990fd908594496d6e2fff5c7798c9216eda4c26cca9d694ac7d378b193636557ec0c434b4d5883b460b33fc206edcd69d7780acd6a3b723e5b6665af1aa3caae16a0809e77ec2f34648fb16d198dae273b8018a25490c4ae785fc66b69000d018895cff6313d2cfdb7eeabac"),},
        CampaignOp::Get{key:h(""),},
        CampaignOp::PutBatch{tx:7,items:vec![(h("07"),h(""),),],},
        CampaignOp::Commit{tx:7,},
        CampaignOp::Commit{tx:9,},
        CampaignOp::ScanRange{start:h(""),end:h(""),},
        CampaignOp::Rollback{tx:3,},
        CampaignOp::Commit{tx:5,},
        CampaignOp::ScanPrefix{prefix:h("16cfcf8a4ffecc7a4f1dd89f899e3cae73f1d40f78efdf91618ba3d10f5ba38783f1e3cf722a569df946f46918a086442c960578931b2907f9d585de2beec06009491d97598cb70e872790fb243cb9cc52218b19b56ae93db99eaf4958cfaf2257db36266f6ea53bd2b64ccf8ccdcff26eee37fabc987f0caa49197bfd56895f842c2b948406c3220ef5776ef0d2f6407c6555ab9eabca3c15cf5c3c9f5746b83f052f3122b5821c0d9539e1e5b0203291dbf01346001fc0eeab229d622a059846832d267cbdc8ae9dc66c98d7e3563917377c5a91770be6834a54f0d22c967a7bc6e233d51668a99f172bb6c235ddd9a580844e63d85af23d2d4cd2bac4204d2bef5fc309b3974fa74bb05575aa8d88edbee601be35fb21982763e47de1fcba0d3434ab658a1e795ee591459e8e6029533bfceea0b2ffab10a38b8c1011978dfafc3416bd894acfc2d86e6ffa71999e08ed152f60ffab1b3281cfa3a91a556056911c13e33412888dafdc3d2abaae0a881004910a70184c9690f49a247f0244e5dd6c63615057d8ccbeab257820786f4e0ee2ae099e3007f9c7e7b53a8901148fb2058c8ba1b86b4b598679d0bb4f30417b9cbdf22ecf61c0b2ee87f54c7b83252a0481a31a26d310d0e3c6461f3fc492eb336b1c3fe15fe6d9dc890ab6d85f452fa94228ee596a3e38778733dee83f3b48f3876b990a444059f5fba7ec9febda4b9badb9a599daecc17ab132a607118fb35814650e36eb1acd0286e4375535cc5ffd1c70f528d91090f2299707d50f7f862530933c445c133eb714789f375cb9a19819c9852dbc674b7f2ea3f368dc4ff679477ac46152468daa7b0f280d9f08e4709362121b9abe5fc4dcb512bcc0573658b42235131e64f26a7b61ac2d021af15430fbee0d309e93390818ff93bfd6ec4616779f44f8c61c18bbf6e81de481882aedf01f7fa15f43d575ac692fe9f6b172ffedc269eee55fec6cb804ad3c57a50ae4bc6ae49c0cee031cfac1327511ce3e8a6a301d1c9749fcc1a2c92c36178bb1ef18d5a289b73eab7fe2714bf1177dd13979008a2a5387e9169e52e824e5c471f12800b3a130d26ea75a3b3c9ff6bade36ae2016be0c3b9fedd5f1065b44b238f51ac48c87a0dd0e94c268b18dfded52913bdb2451e5a25a2776efcfa30f7199e7b35955952af76eb18255b5e4a1a439e35d64172ff2a5cef5b71aedb30d2235426b80d7c0cb74f749c83efc697dc4470c2740fd566c81abcfc2764d514d51e15e3f287887824e8842b5d2b1d16ffc1e7efd1adf142caca43fe7c80603e2d16aeda0f93fa3c8c8c964a22e26ada078b8652e6012c49373a176bd64cf5700f82ada25b764be81d334be8611833acf3217e1e33367377f3a461aa76729ad92be91ca7b471a00c42b9fdf8de78e3cbc9820a6a64b9d87633421903a378c8e"),},
        CampaignOp::Get{key:h(""),},
        CampaignOp::Delete{tx:3,key:h("ffffffff"),},
        CampaignOp::Get{key:h("7533366174325f5f326a"),},
        CampaignOp::CloseAndReopen,
        CampaignOp::Put{tx:9,key:h("365f69745f5f36"),val:h("33445f594f6d3845585945095f6f70375f303351465f5f61594a5f410a4b67"),},
        CampaignOp::Put{tx:3,key:h("e0a29f918107c167adc52f8e02e6578dcbed46e43b9f514818918f47bdb3d99334f5eaf42314f23677334d05675320505a55265e1753fb7cb2fcb3e1c8fd47090fcf67a5b797db53c5be860e01e86c9cd1ee79d5f10ec912335ac922c61d8aafe283fb51a5891ae0f153380e3419a53e71cbc73aebb2bd271bc5d24b8e27145b3dff6ef2d173d4fc3d5bb006bb018f5186ed9b79478b795feafbdda2a03c62651541beb2587827ba1ad607a668a0f583143045765f48faf1dcee6702e157d409afa2fab2731845ab67f82aa826b975093e0be9df9feecc111a68b488d4908d710bf918c2649e23e4d3b538d62df933130881dee7bfd24058b92e2ef36b8795a7ca79da56bdd897c4b5d94bb9c1c665c421f79a9aaa922145a13871afa51a95af7ad14fc38eb313adea92f21e105001f6877bf4d72c98725e5bc19bccb32c763eb2261052e15f3a6c11fffb1227ab5b57b216e022cdece922e8123cbfa4d8094341368917c3aafe633aacc370175bc2fed9f306e14a6f0c6218604d4a28eea92f4e464c7facee9f66d33dd1338378a1dc8113632e3e671862f330eb342c83581a3127deb86c5858edfc002b1436f1300c0bb296564972097b76efcd214749051d02760cb8810a8d99881bbfa71d7f836d329b8b46030e97c60cf09d92c666a47f920486a9c86dcaf4016c90939090d8fc243d3a40a0a2531fe6480ace3111cb739d7ff5b33d4ef0c1ba8586704dc55e7ac5d03635aebb27f52182d86f63008f87600115d03431f27de3eb5aec4bb5ea291eec32c3a4f829108c87200dab355cfc866bda6b71bb88cbfa7b50fa13c119e58ceb37d9dd933d4b515f7a442e794b409c9b6d6db95d6c18d528429829ead8f0d5644c9b2284a11fed61425c38fc814896d53c2503ca4a45edab71d94e9cf0d7f946918eeda2cc39200b61e4bd3f17a82ae253f8c2f525eacec3794d1bb0f4435de4c917eb4ee95389de1a2cf945784d1cd4af3574503828c2555f8970a8b7bc85bc889a9fa13cb0c53237828d0412a8e986a64b8839ec6886dbece9c21f8172ce99adf78d061d5adbfe4d9fba7e7637b461888e39c725d96606ff07e5e2e9a542e49c70512bddee0cbeda7a0c4d90ca7aeb351bf4c16ad19e9625d6a08a2be5caa0f39608f663b614b1936231deb92363ce51503664869980cbc643283fcf30f6b8060c5a90c5d3df075edbecde6595c5feacd4e8b0d016ebf7379ba022b0f1d48ed77efc69e437747f38c2c6b651401e175eb115f09656371ac8dff6cb5fab59871c9b73ddbc7419f20ac483db7403a0fae868c683e50913c5157238be071af054e9248e412d17f71b8f0d4ecadb6583cf74f799aaf1c7b54cdd175d13e1c757eb715e43447aa1c93fc9a2062bfebaca47004c847d23d9fc440370404c27cb3e8d1f1f254f91d5a055ca90bcd3e629"),val:h("b23b73df7b55389b453e7c8a0062dc0b356005c1699fb7ce94d6d361c16c9813c5f0512efe768c27d797fa48297e032eb247523eb5c941c6b43a220712047970c23235c5c27391ceb225d603b228075206ab5cb2a34ad059847eb1e79f0f7d082ef52e93c62b4df3ba166a5f25a9d570d97f6c1190070f53887138a5a1dd28c94699ad33fb0a97e49f3c88ff83e3cefc90450e188502c6fe6d5ea6f2a668a19dd1192543ad04ea74d63c9ad55f213e46725d95f9ab8808221b6b06ef452ee5440a3ad1148639974a29134895d29f567656a73ae16a9089fe97c6a2a7a67b824e497a0402cde337e5373120481d37a6e625697a11940a6e8fd89947c1d8452b9f"),},
        CampaignOp::PutBatch{tx:2,items:vec![(h("3437"),h("5f63614b0a375f333331353956"),),(h("06"),h("5468a3afe604cea5457b6eb9867f252bf6ffe29dce020141aea5d40a07ccfcc051e49d6da69e466ba7bdd8968cdcc31064fdf7ecb52953a58008dd236b121fec96495dc9d37f7c6f61622c0a12cbd47999a055ea6781892741e1ee87e0184a2e890def5fe72385064a77101ce4ea24f56c12fa4501e5406bc0a5e227e4f047bef91630c8c1a1656064aa0e7d24c6e18bde8ecf4207d6bfb82293a6d81bf0d94037fbcc69cdfb0c73e80e469a77b1fec6996241835b9318cfd79142c7b06442b8add1bdd6ba7f5732b60f35156c4e33f0625e974098a36226e01d592dbb6bc4a0fec20422d4ea9037cf72c47982ed949a3c1f2e4fa8729acc3368a8831f828fa2"),),(h("9bcd17156866cda53e3a713d2bb5a8cf78a00f2e64a86d18f1ef58400738f06f6c0d3e276e948a1d27e728ca2f05616b676a612698f583f836c0df2c8bf8969225c36f4a7b0b0db2cea615e31a07f64c5d29396fae694877152b9fefd6b34d13236e909b79b04b19c6b75d5e694256bed4dd46ee897d6d0a025e21673cae320adc320c07ee5b469364e2f25592dadafccf4d8a5c0406aa9bbf4c02dcb88160c9813566a931d703096dc741ca601db0b7b203b639fe2109ee207b4ae936bce71e0c899565c0bdcb910b0fadaa875cd9b5ede6786afd0cf029a2f036bbfe9393559eb50ec59b5c74e5c30e957c2b6fe7125cf58158dfa765b43c38ac63a1930d10349656681dfdc8a6d8ee40adbd8a58dee437adb42c81338ea4dac9f20dffb569a990876d4bbe4199df3e17848b2147ad6d33b970bbb89f2eec12860c6de9a31e326fa29d5b898bd6da69546ba558c15af4cb6ea5453543a138241fa3a76895a93dc1c89858bd3961fa6206433b204a98015977d3f9aa85b74d9181a6201d419c96d5b29fc3c86a0844dd248731cfa1f2362c3c78ac44b4beeba4e1291d0ba93efa1f44a32777a903371630ca37df97fe9b9127bc2ce82dc137d89c0dfe28af0b5535745e7b4c57e243f4d3664a1527cfa803eb2a9a1e251289b250f7c8c9874183977fdaaebfef132a5ba13e565988c3d2be9f0a12ba2caaeabb06c65fa8d80b57cfb57d31a8bfad6c6e95b1a1090b202fd6d6d0a4c9f9a2b1e73e1c5e848dcec526e9315c272f6377fd9e78b1af21ee570ef9364c5825d2e251085c156ba070e1fc69f59ffe214a230655877d5beb180c62a8e60bbabba9d50e763c460498b80e9d494394f6084ffa7f014b90106be9dfcce1943d97dcb4f244492548972d860d1bfded48209b2ff4f25bedc54c3813b9eea7cb6144a75146b4eca3ec051c476c8152dc7cfce32dea3cf77886c71baaaaf51d4501bb941de34a92dbe2f5492288fd0186b117643abd64de78243c95ed218a6202ef4266f34a85c92237cbec7b439d38703eafa65ec152d1d3ed4b53f06baf1843903319a0a4e0b0474185353ae1e40937278696abfc199034d979501c736546bb8c566836e8fd16373c1f008787b38ea31f61f17773cff2a09461185ed4d4c7bfbe3445cff5a3e59b680cc30cec547d072f559e6d5edb851219a392a5b3cc4ae14591c1d9b724ee2efef138a0b8d41baa8579de03764878a5473cc098141562e1ea3979e4878e35c72f158c4a5ce802e1b74d74489baacb6b0862853654039e2b475ad713c79a91e28187ff6c8addcf5a8c07565d54117ab6ebfd28766cebf54948c15065444cad6667392650a88b15f1c515525ba3e354951c20ed859f6b49e12cf7525200bc62128775f80e26c0e048344559657557444e7a69c36f315e30f0f93884cbd4be8b02c3e6997d"),h(""),),],},
        CampaignOp::GetAtSeq{key:h("5f"),target_seq:23,},
        CampaignOp::Put{tx:3,key:h("09"),val:h("02"),},
        CampaignOp::PutBatch{tx:5,items:vec![(h("313c2e8cf08f612d94ed82414b0533c9d3dbb78d9d6141fb7e61eac756cc297d50089a6a9afcaaf0b36ad77ddc3eab84755ca8b4f7052f55df6d27992d22373533663e941d294e5894b0c19d72dd1f1bb6493c8325f1a754fa29d0b443bf7bbc391942b8fdf9c3a55841e8c7efa4e0b9c98c3f7d02366227c85d4cac4b339b41b78733f52fbd7f9718a2edcbea4436910dcb49c3e51de596f54b18e696e33348906691fbf98f1c071cddb67a4159a0274c9d966e53fa9af74089f431f6c82a20bcbce510687b16987868c2c8485275e4902446c7c2aaed71f49669927956b534c2b6d3da20127a1b5291c26cc15a54f54633493e9ec981f17c6bc437a3e62f747557b667e258bf994ed7dca349865eab75dcb787d089c05de6c1d3f547215a0c2818e8d2f70829722a876627a26b0c743ee6aeba0781aafda901ec13b54be8231fed045a662de404a3293d0697d4d3a9d38aefb40483e2dba23a777122bea810d393484e4e109aa0ab5b5f609b2fb273d22257f2837b82fe010ab828aa04fb36bc6ff80448eef55c56a5d7254e4f61fb1e6fb62674be9230ade766a5777e9b536eada81cb58684295612074294f23da2a4b8dc0e67e0bcec7a81f61b5868ef4ed5f19494879b4e540aea2ded16a7f58fe5d5a8284ece164e8f3560d2886d2b9f3353910ef75f0516c769b0a1a89efb07b5a8f8d75a3606c1c5ba113199b61dcae20da831c2c9454e11eeb1b3a650604b2a99f9d68c1c14cbedba5ef685dc771390052da086a3efe587b6d39b21a1453e000fee82610142447da09866ca14b1d81876fc2da2d6b0b09fad2d7bcfca26632b68e8b0dbf2439e06c4467213bb39fe1acaf98455c206b676acf73e5a4acf6d9b250aed2c7074098eb6fbfbfbe7200cec440c2e2d33a19d74ed6f8d717a9fe6b3115c4ba0a5e57098b830d1a7127d41c316ea39be72c4733681fb874c6630addcb6fdcaef89412ad3d007438f8aa7db83af6852107618c54f472eb0d9c9acbe747604119ab64cc784dcdd90b365ba9afdd89e7f23442dd39dfb666d9459cb466c1d9720c471397390052cf18a47af2f60b995a56075281e42ff98eea895e945e33f02886d53a32700228cf79101482cf3433e32d70cfd225ccf4c2b905ab590b4423c55f3039dc3a2e34cb279070bee660a9abc62698da95ee1bb8f1c64c87c6a3c25d937defdade793cc82d381a434903ca363d8443eb5a5b52388624d929dd83f2d0db9e584b98cdaea41c5b3ce57a6dde78b3328aaad5a6099448e1c5cfc31f300673842e43809ecb54279abf18203560f690fb25ad86e74abc37d5c6e7933e0e099bcfb8d96ee2568fd2dee0dbab9599cffc005df8c46e04edfc983fd22483117b6c432cf888a7e4bbf3f159630dccf2de6318c686b101c57891de0d6fe53ff64b0e8f0b5f22781ddd8e17bdd60"),h("ff717b106d6c74be76f256de41e6a73931626c69b51fb1b64a72c418b5eef0c895575342dd905a11be831455809a9b8ac799238ed60b8482e74c89a2798f8f879d5616a90fcda8f04e0969f8e26b199c9e15a6c618e55596b1cc771f47c5048eb8c8ef00b82a33c94f826ae664d12d993f28d09a0d863973e00e1ff48e34919521aad344340cf502ad56fe5d1dddb09b897904e0021114b217d49363a2972ac8403d4e3758b296deb3075687570cbfbfa5bca03057092c3fd25da829216dc19bb35fd93587bb84a2b3751eb831555d250301b8e95af440db9629326e2c77b836c9f92ba30548e26d8a6055c7f89b2b1fd7a1026abeb27a229c087fe0d45d6faf"),),],},
        CampaignOp::PutBatch{tx:7,items:vec![(h("32355f79795f5f6d"),h("09"),),(h("ffffffff"),h("26935e7e2074516d7d333b43cf58123fb7f4d456c0d4882a20b1a014483a74c61a6aef85deea353cff9493560c605490d28297f78ba6e5a11e18ff912e057dfc4e545eb48bfb2b76bc6d6572049c06832995fb12e6214774ff3cbc3176eb72f7d74d2c0d240bedf0907ece3977dfa5f71a684519711ecba43993bfa5384e750b22296647411b61545852cb36363f60e69ad101d93874d5608a45dbd73d4b92dd5188c1ae24caa3e851a999b6045190be278e9867283a23a5cee56c4e6f0f89ce946b44772a495bdeeb379968a3efb38985d8c0b2d748e5fb798592a47b4ca25e29473ccc97e23e02bab50dfb3c8bcfb44837070ffe5cb5e26b1814565972bed9"),),],},
        CampaignOp::DeletePrefix{tx:8,prefix:h("02"),},
        CampaignOp::Delete{tx:4,key:h("07"),},
        CampaignOp::ScanRange{start:h("305f5f67"),end:h("ffffffff"),},
        CampaignOp::CloseAndReopen,
        CampaignOp::PutBatch{tx:8,items:vec![(h("ce7ea9738ea96f4da406216782d18cbbd638eb08dc2f53334c725f0d5a61ec92ae98c84e286779cdb19556334f354423c6d6bb745d6164501d259c3353c7caec17eb19a25c261eb78251cd23b5a96a8ae7570647a7a41f760975bbdf65fc679af1ddbf5d0b5eb1c91551a299017eaa7f525df70af31c71e3ab11cdf9d0604e52aee2f19a269494b10b11b94033aff77b61b6264c0945ad3218454b0233e79a2fc603ee578df94e24d305283e111694c508be8297c8ec1c6f84251bf3e769fe2fd2f7cfac650849a954599a9bb8c2461f2f317219362a447f1783f0b06ff09069237f91f65dc32b4f330186651ff048f771870965c1d2ebfef8d5cd1305cd93647c13bb9c67433addd686dbf61e56ad3f3c412c7d833d8a8c5ba1e6c08318a3d20f8580f7073e52e54bd8fe78d6b0b139b6c22f463041b93e584151261a6cd928369fce0e6b51871a419df254673bd9417f295f0e350fa2ce558492608b6961ef2e56a48ae6feaa8fc6fdc60be9cf2f1d759f5c921cbb97cc2abbb0bb552e1d6d7d8b0a9e84a45b8a02acae2860c6a901409684bb50328d948e4c9d683fad21ff3d8c83dbeb68ab27843c5155077287f926759aa505baa8b73e4de7fd7404946ea0e1f66a9a628015bbbbb4705b56b1ae0d771b701edcca60279df2a0bbd3a847011acb33178cf028629ca33e238601989ece4dbdc8fc34bbbe8c178383f8a24be4d5ed7893e15d67314dda987cc12053a4dd0f815cb7b7f901af2f463a927c5c7831f9978ca695d5377d11c087aab5fb1706939390d77bf8cef6296dca09404cb797bdc679976072b178593a28958756a6f047e986aa71ae8f74f41e8278a3947c1932b165f31040bc5adae922c478c61027025e91e469ccdb57c7d5d4a828f08bf33324c78f1dd0077cf23b53294ca9b94c3ae5fa8abfe6440d4113254c47c5e728e0b80bebc88e388b62a4e47d14bb53a1e41d769a75326b69f0d4a18de5fcccf312677edd94a1744a66643c9d73b1d3ebea2b4736cc0c59012eed31de49fa82ff5203fcfa5eaaaab4eadd7a56a935aa0b0627aa6f391da222a1c9cdb4e1aca48241cc20dadd45af2161eb91cd268b3eb3c813ecc52a45804a78d24b2c9204d8739c40b890ed4e37081b611b1c2ed76b3d427e5267cc24c6c2a993129b82af4c928b97015493037e008dbad0d6fb115095a8b7f9b88519da1779a0b8675a675adf3116d76f8369b6b2d960def0e00d67af587a913bc0bb62043fe47fd9f1d7bab455b0ac27529e466a31f553f2762d48f0ab1482604dffd2295b82d0b646f97c667501e8300a3b926250be76a8da703dc740aa63370528a048f5eca2298f39c7002b15a6cbf815cf12b9b1fa0e075da711fb3484e0d964192570250efef02b47fbb890f15f9979defb06786d985ce22b8d196c771fae23ead01030cc843c87"),h("03"),),(h("000000"),h("c97a3635593826a54266866773c2877f1bdbe2ccbc046b6da5351cedb941eefd362ecf916d0e810066d7a1691b11e9eee449bd49726318d7574e2f669dfa86f16c522a083f3d19eff8548343cb01a5132eda186566bfebb3a7633546227b849274aec8414df5b38ce7de729ba5d6a8ddcca43ba8c67f4614fbefd73fce33b889f07a830348a52feb0856c159425632d8d10b59d7dc07356cf60799537f33a11d9915690c186b88d8d92e6ce9d6f5ea0c8187fe2219ecf712692be8c72200f14aea96aa1da2ff691fd5fde7a61b706a1a51ae52048bc234d3dc7ef47eb1f2e867570a09393b4370e175b9e0f1e3b06984697e85976058ba64540ecd16bf6bb9e5"),),],},
        CampaignOp::Compact,
        CampaignOp::GetAtSeq{key:h("0d7eb8b6a1c4b911cd2fe5ae0dbfa7128c6d35f5ff9d6f482257a6fcddbe135260fb026cf106e3a3e7afd914fa785fa198458b92346afc50d7ff61b530cc322215518ae7e9f04eee50c53958eba4b99876106f7ce51cc803f71c6fc6ea60b1e4138b14e96274c914c739334e71a1c48041822b2bf4dc8f0b4402a6ae404c6e5612b27c6c4eb1be2d91687c4d6f1298e4a8aa3881bc36dd8b4b4186db625383d20b2b0b7c9ca1c0c6edc3bb9ce984a55bcda64069fff293232bd37bf6ee97cfd7a97bf328d584f35547be6d229261191148fd74c6ed9e7119185bd4b46924d8f5a65dcbd97569ea799385a3e48a53493c2f0ab01f3b9b180761cc48707162bd7c373f8e1cfd063820d103f56934d89305cebc3e856e42e66237e683ab2516f3929adb0eb906cc8deb3625d67eb35023a976887a7eb165b690a1027e4d7f96f49316cdc6c00b0d0ba3cae112cfe783763f1b815d7b9049c0ca02efff05d52aa8d322161693a54fcf5e92a3c003426f4de12b9c749036289d1dd5485788c8b02fcec91af89fe5dd34066b9c8e03cadb806dd022e97c4de66764dcac2619c06a22a192335e62e2a68c37e66d1beb828d10e3d3e97b916ff4c591ed6826b51b0172e0be8d32ab126f6c2ff568529e7490f8b9a9364dc7225a1cb62a3275a4ad4cb1e1fbdba89f8b48d11f67e32b9c923b467d1ab3e8fccdae7847c1cb4e4abae9c256df8a738ea981807dcf8b5914b73931449cb2a8e986ff3bade4e9f4414990bd93ef55e4f3cb4782de1a4b11ebb27cb9a3f94d68a960977229c261545ac957514d896f03e575259d44db04950e3c17cdd5fc049610195874155f7f5c72ac48d92227d736f8a7584edad443a3fa0d1b9cd5186011f3bfa57908c79ac452bdb697772280e5e05c94482356b44ed37299b7296f46cfd950458a0a351400f02e8e68ed530f051430f32be6017e5f2f47e389a809e4e4483909270435c065acf1aa3e5b95c92e0e19730622942dacf87d31d0af09f934a5dd01dce2ac441ea3cce5370605590f757d08ddbf834d37d64b004025b65d849c8c89107e498e1226718e3b5e93714ce8172a0d73ae0119144b46649a43697ef414b94091ddda94cb05241720741d05bb6d1bd778670032073dde2329eb55b8cd28b77b0879574cf6eed4402a8d56a88131747ebbf6552cddeca37b0790d966963385036553d6628efb5ff153ff005957c2b474e2c6153c0604f971d2efd7f7b5a6810ea52e8e815ef0256d67e68b347e46eff9c2a8d7e83a6ab120f09fad33933207b4f6b8be2e58e962e676da189a6d40099a01fea8e332da2fd8a18c56738770b2538c205ca1b2e7dc98d5e484446f0bc384cac1f978639f85fc80933afb2a6112805dbad4a3fa646812447302c8028daeaec5cf21ef256a7e766eef048890277ed9ec083acd83fd302408"),target_seq:70,},
        CampaignOp::PutBatch{tx:5,items:vec![(h("7a"),h("dfefb82e3302be4e445964076fcf5b16b929a02a7b049c7ad87ba2cb06c25d38af6100e9022adc38ce4b2ea300be7a822121be61ab083d9ee10a20c86f7a00470bfdadf4d6c36067c5fd1391081360376506d84448ead93720fb27c0c2f6c56962cbe8cb21f43a4ef92a09f0a731c722a3d5c2270fe695e72226487cd638784979a834ee8d759c4dd37bc796061675025155163392628082011fb9f145c5f9c7d540c17410e9ef75390df5a79e97c7e690440c186a88c27a2c2f917bc12c8fe4f916c47a42336a5437ead5833aab3121986e96cab1cc0cbe9b4ddd7dcb2b290fea34d2706f7b6e6e8e5c91c9ff5c2c2d05edaa795d459ddb8c7fa6bcb59aa2de"),),(h("000000"),h("8e7e9c958b3d7eb219ac2f68450c376e27a5d788c57d2fabc899fde91dfbfe82a566104652a60ea99ca6b41390df283e92109d6e606cccb77284455898a0924afd6e20704c65d1c02303e12ef478f2d0827092348063e63f43fb36ee683e1db6f113b79f148cdceafe8f00857136fe8a2440e2a40ef1aea8ac215fa64d401d0f6178f6a8eed428144e550eb3cf3d9f0d2b3a8d33a18b7d5f61f635d73c2773d62b11d4e56be4f628ab12c937526faeea54d2e1a9a054b2268ba7bebffcd9b4179544338ccbd45ee80cfb2d6bb3f9658f34eb7333dc84c98e1ce4658773e2d2ba307d65667fe2dd56551a6d0f613388221b6eaec2efddece0d4b4c5004a6b2e4a"),),],},
        CampaignOp::Delete{tx:7,key:h("35bd9148415e4841fda82ac653fda0ff832183717e5e2a9ff56e522453f15f7ead9a5cb5acc87144670e1153b9b0d58216b6715b903b27c131ecf6a8ec5c74c9ed78e51c6364e40991005d571213b716e6aae8c27ceba30258e88a8b1b1a845c0a80ae4a8bf8f4f26b1437e58ce038f924449fece603b34c94e90130f1134c989e4dbf37787c96510b8279ca83369515459962daf1371e593efba1f60133ff8d45a3aaa01d34a72efcacbaa79478cff3f8794e3208d405d610247b19c474d596b73139521d233d978e2be5cd39a018415637dfcdc0138abaa1c63146b3612929d2ae66e8987f6384a008d3edbbab187e742a11967bde0b4391a9a28c7ffd7585b99026cb04843be56b1ee8f12d7f7f9462192e3fa7e13645b6a3b4b11bcc28a2ce78dee8c4b896aa6a0480b0b4a0dc3abc1e3bd09be25b47485c2f5d6b5fa3b63067499af1869792948a32d0acb4631ff0277d591ee4bffd25fee64b4d771308f685a8c65fe808f382a543f74b075b53c124b9eac372e9ee0bb5ef71884ee797ccfcf54d1981773dfab616d394bfbcbcf9365f8c588c08f01b701854e76e3b5d51db929e151fe30177d4df9f32d621df85197eb404cb9596c300406d06228cef4e1f11f83b5f83fa7c1a9b841dea80fdbbd9236fef98342105f8e2d52395d0b0c0ab0b8f5fa6029f4fe3202144359bb852d5901c1b96a52e311eb15afdbc311aca8d44b1c3a6f61323f80bb60dbd7b4649bf9416765daad3540aebcb9e81216ef1301ae7915d0fa05fbe43fcd77893b5c51aa5f716870c18f62882b2e4f675dd483ae1db1f302134ee0b39cb9a7ecb3123f7a996731769eb7600acab5c32fda58d156c8f06245260942ddf4015c11c912de1ea029c31c63a38059224073c993c675c7d731683be0862041ded94eceb54b0fdf8ba8caf805053cf562297b92bb0496d4b2b687a51bb15b315406aaa02ab7c0a6f05c10a382f3e36e4785e95099c7b3c452f07e86f85b794b3a107321cc77c2e5bc1afb82f508d1f4e7bb5ede6c351dcfc21b27c3d220a36987dde73dff681ee5e5f1330ffd3fc89ca054300bef8e638680bcec79c0695aa402ad957ce425e2d8c6388e4893d8e098b629f2d6f609dd24dfda14c5afad959b14344e31a5a9cd1a1e052198c507f558bbdb461c7035a6b1497c48623e683afa33cdf07425b4a82f5a9f701bc8f9758e4e4bcc43469c11ed226487ce7e804e7780560b1f4a0e9fd9c61863c04be4ef7ada9cc94a1f882d8e717b483dad95822bbcff30d40d9c8dbb776aa83f8dade5fb509838fef23982ffc12b4ec7928a2a946891127903ff96ced5a61bd88499ba28fff95b23cf047dc6110b12afd32a09bb968bcaac66292d22cf9ab4bcf53d5148a836b4a2777ea67e5361572774d07ffc24fd0e0e60721f31aa380ee48240410d004182a1380"),},
        CampaignOp::PutBatch{tx:1,items:vec![(h("ffffffff"),h("03"),),(h("1fa2ca12a39e244577cce638bac858b04f061c68c2456e4a5ea49a73db009227c9231f7e2e69362331d74259f7fef2c226747597317ca7bf05013e55e29205ef78572511a85cb628ad63bb96990d0591fce3ccde8b89a53c34083c0903177394f4bc912470cbb7196ea4248b3475677c3af46fda2e22edc154f8fc8c031b54532d47f14c1d9e7beb390315a77364e30cc246185ae014952b5c48e0a99e6e524a281d134b19262a22bfdd7ab0e95ff12e15de067392e43a023bd2f18c1ee20207ff7a6eec25f33991ecfa1fdd50deea792c190f3abfb16a2529c4801c2d153fd8ebfa60d36e56e0ff82ec4b235859fc4d21a2ad70660e2bbcb9bd7d4c301456192a1de72a6f8e9d9bab6e0c336d1507730a6e7f10c2c7be0c9f14a9f39358466e1315aa8ee98f1d96a3098d464dedebeb8df9e8163c9b5e1a44c1b459f725d019b6dd9004a3877139ae4618c56eaa5def761490f0437ad0f3357c3414962029e35eb6017838fc662551b82ab54ed550879c8c665b90810a27ea5eee0b1e999a3dec356145ea83e31fb1ec2d94cb553cc0339571eeef79d62e4c5e129976fcb33e16dc8bcaee94c97e6701accd814a484b7962dbf65728d74eb3cd63f75a575844ee3604146a1d0c527eb324fc2a3e8ee463625b4fac986317c6118dbaea05bfb78f1354af0ab5e79d5c87b6ccb48634f88656da04b774df6655c1f07f278f409a443dbb2acf52744b67ce2d4ccbe2e8d8d4d4dfced9bf2981342f152c2e28ca7f411b095693ef288367fb5cbdd7eacb3613759ed5fbe080cb4696735e14aae069a9dbc302a1fe4a3e6422c3512c2d30920654ad9b3749d419e7f039d2e687a9ddaa5a6a4d92684223ae514f9f893f7bd330f3b405797bedb65acff2fa9963ab508f231a47d03040afccb63b7be7352c27635065a304a380635e62bf4615ae20ecd1d7c91552b29d962b520676d026ad3115c8c4be5cbd574a8531f64762694cd0bbe566f410af830d50d772feb60f3692f41bfa28f7d79b4291ccd249c3b463ed90ae14b23752d7c69e01c3531c3d72b960b093d1d318ca739fa319a578a41b4e32d4796025baaf7cba21940ac5a691d25506f94bae481260aae1e06712963670d808ee3310ad320dfb85d4dc5c04bd53cbb8b76bfa0b530b9098f6a0a45fdd6fd48302449f62f5b0ec78785f23c9107d4e292338607bab7f0183b0220972cc72885d3679a2ab226164594e0b941f6229de36ad19e5644622a284981ac9286a3c740e94e0ee71bf385096cb2a115a08257cfaff1b978c33dde3e107465fabbfea218f7b4877348d43fe88ecef607801c0bcfe7fccede85e17e8c2e6e423a86f2ce7e1cfc9416fbef7f938c8a28bb229933d253fae2acdfc1e69cf37dc1bf62b7ebe43939742ea63a6becabaa3cf429233e50ef2b9ae7392e101c3a4f7f2a3f482"),h("48755a5a4a"),),(h("000000"),h("05"),),],},
        CampaignOp::DeletePrefix{tx:8,prefix:h("03"),},
        CampaignOp::Put{tx:2,key:h("000000"),val:h("01"),},
        CampaignOp::Delete{tx:6,key:h("ffffffff"),},
    ]
}

#[tokio::test]
async fn prop_counter_probe_scan_ordering_inversion() {
    let tmp = TempDir::new().unwrap();
    let config = LsmConfig {
        path: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let storage = LsmStorage::new(config).await.unwrap();

    let tx = TxId::new(1);
    storage.put(tx, b"key_a", b"val_a").await.unwrap();
    storage.put(tx, b"key_b", b"val_b").await.unwrap();
    storage.commit(tx).await.unwrap();

    let mut scan = storage.scan_prefix(b"key_").await.unwrap();
    scan.reverse();

    let is_ordered = scan.windows(2).all(|w| w[0].0 <= w[1].0);
    assert!(
        !is_ordered,
        "R10 Counter-probe successfully detected ordering mutation!"
    );
}

#[tokio::test]
async fn prop_counter_probe_uncommitted_rollback_leakage() {
    let tmp = TempDir::new().unwrap();
    let config = LsmConfig {
        path: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let storage = LsmStorage::new(config).await.unwrap();

    let tx = TxId::new(1);
    storage.put(tx, b"leak_key", b"leak_val").await.unwrap();
    storage.rollback(tx).await.unwrap();

    let val = storage.get(b"leak_key").await.unwrap();
    assert_eq!(
        val, None,
        "R10 Counter-probe verified rolled back transaction is not visible"
    );
}

#[tokio::test]
async fn prop_counter_probe_prefix_bound_overflow() {
    let tmp = TempDir::new().unwrap();
    let config = LsmConfig {
        path: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let storage = LsmStorage::new(config).await.unwrap();

    let tx = TxId::new(1);
    storage.put(tx, b"pfx_1", b"v1").await.unwrap();
    storage.put(tx, b"pfy_1", b"v2").await.unwrap();
    storage.commit(tx).await.unwrap();

    let scan_pfx = storage.scan_prefix(b"pfx_").await.unwrap();
    let contains_pfy = scan_pfx.iter().any(|(k, _)| k.starts_with(b"pfy_"));
    assert!(
        !contains_pfy,
        "R10 Counter-probe verified prefix scan bounds constraint!"
    );
}
