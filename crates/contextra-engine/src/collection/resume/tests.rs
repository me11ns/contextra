use super::*;
use contextra_store::record::{ManifestSource, RecordFlags};
use contextra_store::LsmConfig;
use contextra_types::{AwaitLevel, CollectionName};

use crate::{DocumentWrite, Engine, EngineConfig, ExpectedVersion, IngestChunk};

async fn open_test_collection() -> (tempfile::TempDir, Engine, CollectionHandle, CollectionName) {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::new(LsmConfig {
        path: dir.path().to_path_buf(),
        ..LsmConfig::default()
    }))
    .await
    .unwrap();
    let name = CollectionName::try_new("default").unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
        .await
        .unwrap();
    (dir, engine, col, name)
}

fn test_write(name: &CollectionName, key: &str, text: &str, uri: &str) -> DocumentWrite {
    DocumentWrite {
        collection: name.clone(),
        doc_key: DocKey::try_new(key.as_bytes().to_vec()).unwrap(),
        chunks: vec![IngestChunk {
            chunk_index: 0,
            section_id: "s0".to_string(),
            text: text.to_string(),
            vector: None,
            metadata: BTreeMap::new(),
            flags: RecordFlags::new(false, 0),
        }],
        source: ManifestSource {
            uri: uri.to_string(),
            mime: "text/plain".to_string(),
            pages: 1,
        },
        acl_labels: BTreeSet::new(),
        expected_version: ExpectedVersion::Any,
        embedding_fingerprint: Vec::new(),
        ingested_at_ms: 0,
    }
}

/// `B-748` (1): Nach `erase(Purged)` vergisst `retired_uris` die URI eines weich gelöschten
/// Dokuments, sodass kein Memory-Leak und kein URI-Klartext im RAM verbleibt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retired_uris_wird_nach_purged_geleert() {
    let (_dir, _engine, col, name) = open_test_collection().await;
    let doc = test_write(
        &name,
        "eigener-schluessel",
        "vertraulicher inhalt fuer b748 test",
        "mem://geheime-uri-b748",
    );
    col.insert(doc).await.unwrap();
    let doc_key = DocKey::try_new(b"eigener-schluessel".to_vec()).unwrap();

    col.delete(&doc_key, ExpectedVersion::Any).await.unwrap();
    assert_eq!(col.erasure.retired_uris.lock().len(), 1);

    let (_out, _marks) = col
        .erase_with_marks(doc_key, AwaitLevel::Purged)
        .await
        .unwrap();
    assert!(
        col.erasure.retired_uris.lock().is_empty(),
        "retired_uris muss nach Purged leer sein"
    );
}

/// `B-748` (2): Wellen-Resume verarbeitet mehr Dokumente als `wave_limit` (hier 6 bei Limit 4)
/// in getrennten Wellen, sodass jedes Dokument per `PurgeBasis::ContentScan` belegt wird.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wellen_wiederaufnahme_belegt_alle_dokumente_ueber_limit_per_content_scan() {
    let (_dir, engine, col, name) = open_test_collection().await;
    // Anfangslauf des Hintergrund-Workers abwarten, damit er auf `wake` wartet.
    engine.resume_erasures().await.unwrap();

    let mut docs = Vec::new();
    for i in 0..6u32 {
        let key_str = format!("welle-doc-{i:02}");
        let text = format!("eindeutiger wellen inhalt dokument nummer {i:02}");
        let uri = format!("mem://welle/{i:02}");
        col.insert(test_write(&name, &key_str, &text, &uri))
            .await
            .unwrap();
        docs.push(DocKey::try_new(key_str.into_bytes()).unwrap());
    }

    // Wie nach Abbruch vor dem Löschlauf und Neustart: Absichten stehen, `awaiting_scan` leer.
    let run = col.erasure.run.lock().await;
    col.retire_documents(&docs, AwaitLevel::Purged, &EraseOptions::default())
        .await
        .unwrap();
    col.erasure.awaiting_scan.lock().clear();
    drop(run);

    assert_eq!(col.pending_documents().await.unwrap(), 6);
    let (w1, next1) = col.next_intent_wave(None, 4).await.unwrap();
    assert_eq!(w1.len(), 4);
    assert!(next1.is_some());
    let (w2, next2) = col.next_intent_wave(next1, 4).await.unwrap();
    assert_eq!(w2.len(), 2);
    assert!(next2.is_none());

    col.resume_erasures_with_wave_limit(4).await.unwrap();
    assert_eq!(col.pending_documents().await.unwrap(), 0);

    for doc in &docs {
        let evidence = col.erasure_evidence(doc).await.unwrap();
        assert!(
            matches!(
                evidence,
                ErasureEvidence::Purged {
                    basis: PurgeBasis::ContentScan,
                    ..
                }
            ),
            "Dokument {doc:?} muss per ContentScan belegt sein, bekam {evidence:?}"
        );
    }
}

/// `B-764`: Abgelaufene Löschbelege werden über den Löschkern physisch entfernt; danach
/// ist `erasure_receipt` leer und `erasure_evidence` meldet `Unknown`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b764_abgelaufene_belege_werden_physisch_entfernt() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::at_path(dir.path()).with_passphrase("b764-ttl-pass".into());
    cfg.erasure.receipt_retention = Some(Duration::from_secs(60));
    let engine = Engine::open(cfg).await.unwrap();
    engine.resume_erasures().await.unwrap();

    let name = CollectionName::try_new("default").unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
        .await
        .unwrap();

    let clock = std::sync::Arc::new(contextra_testkit::sim_clock::SimClock::new(
        1_700_000_000_000_000_000,
        1,
    ));
    col.storage
        .set_clock(std::sync::Arc::clone(&clock) as std::sync::Arc<dyn contextra_ports::Clock>);

    let doc = test_write(
        &name,
        "ttl-beleg-doc",
        "inhalt fuer ablaufenden loeschbeleg",
        "mem://ttl-beleg-doc",
    );
    let doc_key = DocKey::try_new(b"ttl-beleg-doc".to_vec()).unwrap();
    col.insert(doc).await.unwrap();
    let (_out, _marks) = col
        .erase_with_marks(doc_key.clone(), AwaitLevel::Purged)
        .await
        .unwrap();

    assert!(col.erasure_receipt(&doc_key).await.unwrap().is_some());
    assert_eq!(
        col.purge_expired_receipts().await.unwrap(),
        0,
        "vor Ablauf der 60-Sekunden-Frist darf nichts entfernt werden"
    );

    clock.advance(Duration::from_secs(120));
    assert_eq!(col.purge_expired_receipts().await.unwrap(), 1);
    assert!(col.erasure_receipt(&doc_key).await.unwrap().is_none());
    assert_eq!(
        col.erasure_evidence(&doc_key).await.unwrap(),
        ErasureEvidence::Unknown
    );
    assert_eq!(col.erasure_backlog().await.unwrap().open_jobs, 0);

    drop(col);
    engine.close().await.unwrap();
}

/// `B-734`: Neustart nach `destroy_keys` vor `begin_purge`/Compaction — `Engine::open`
/// überspringt den widerrufenen retired Datensatz kontrolliert, das Dokument bleibt
/// unsichtbar und `resume_erasures()` vollendet bis `Purged`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b734_neustart_nach_destroy_keys_vor_compaction_oeffnet_und_beendet_loeschung() {
    const PASS: &str = "b734-restart-after-destroy-keys-pass";

    let dir = tempfile::tempdir().unwrap();
    let name = CollectionName::try_new("default").unwrap();
    let doc_a = DocKey::try_new(b"b734-ziel-a".to_vec()).unwrap();
    let doc_b = DocKey::try_new(b"b734-nachbar-b".to_vec()).unwrap();

    {
        let engine = Engine::open(EngineConfig::at_path(dir.path()).with_passphrase(PASS.into()))
            .await
            .unwrap();
        engine.resume_erasures().await.unwrap();
        assert!(engine.supports_crypto_erased());

        let col = engine
            .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
            .await
            .unwrap();
        // Zwei Fassungen von `doc_a`, damit neben dem aktuellen Slot auch ein bereits
        // retirter Alt-Slot unter demselben widerrufenen DEK im Store liegt.
        col.insert(test_write(
            &name,
            "b734-ziel-a",
            "erste fassung b734 kanarie",
            "mem://b734-a",
        ))
        .await
        .unwrap();
        col.upsert(test_write(
            &name,
            "b734-ziel-a",
            "zweite fassung b734 kanarie",
            "mem://b734-a",
        ))
        .await
        .unwrap();
        col.insert(test_write(
            &name,
            "b734-nachbar-b",
            "nachbar b734 bleibt erhalten",
            "mem://b734-b",
        ))
        .await
        .unwrap();

        // Retire + accept_job_with_keys + publish_gate + destroy_keys OHNE begin_purge/Compaction.
        let _run = col.erasure.run.lock().await;
        col.retire_documents(
            std::slice::from_ref(&doc_a),
            AwaitLevel::Purged,
            &EraseOptions::default(),
        )
        .await
        .unwrap();
        let records = col.current_records(&doc_a).await.unwrap();
        assert!(!records.keys.is_empty());
        let exact = vec![
            manifest_key(col.tenant, col.col, &doc_a),
            intent_key(col.tenant, col.col, &doc_a),
        ];
        let patterns = kernel::scope_patterns(&records.keys, exact);
        let id = kernel::erasure_id(&col.install_key, col.tenant, 91, &patterns).unwrap();
        let key_targets = [contextra_ports::erasure::KeyRevocationTarget {
            kind: contextra_ports::erasure::KeyRevocationTarget::KIND_DOCUMENT,
            id_hash: col
                .storage
                .document_key_hash(col.tenant, col.col, &doc_a)
                .unwrap(),
        }];
        let opts = EraseOptions::default();
        let job = kernel::NewJob {
            id,
            target: PortEraseTarget::Document {
                tenant: col.tenant,
                collection: name.as_str().to_string(),
                key: encode_hex(doc_a.as_bytes()),
            },
            patterns,
            options: &opts,
        };
        kernel::accept_job_with_keys(&col.storage, job, &key_targets)
            .await
            .unwrap();
        let epoch = kernel::drive_job_until_crypto_erased(&col.storage, id)
            .await
            .unwrap();
        assert!(epoch >= 1, "DEK-Widerruf muss Schlüssel-Epoche erhöhen");
        assert_eq!(
            col.storage.erasure_kernel().status(id).unwrap().state,
            contextra_types::ErasureState::KeysDestroying
        );
        assert!(
            col.storage.completed_erasures().await.is_empty(),
            "vor Neustart darf noch kein Purged/Completed erfolgt sein"
        );

        drop(_run);
        drop(col);
        engine.close().await.unwrap();
    };

    // Neustart nach `destroy_keys` vor Compaction: `Engine::open` muss gelingen.
    let engine = Engine::open(EngineConfig::at_path(dir.path()).with_passphrase(PASS.into()))
        .await
        .expect("Engine::open darf nach destroy_keys vor Compaction nicht abbrechen");
    let col = engine.collection(TenantId::SYSTEM, &name).await.unwrap();
    let principal = crate::Principal::for_tenant(TenantId::SYSTEM);

    // Gelöschtes Dokument ist nicht sichtbar, Nachbar bleibt lesbar.
    let get_a = col
        .get(&doc_a, &principal, crate::ScopeOpts::default())
        .await;
    assert!(
        matches!(get_a, Err(ContextraError::NotFound(_))),
        "widerrufenes Dokument darf nach Neustart nicht sichtbar sein: {get_a:?}"
    );
    let loaded_b = col
        .get(&doc_b, &principal, crate::ScopeOpts::default())
        .await
        .unwrap();
    assert_eq!(loaded_b.chunks[0].text, "nachbar b734 bleibt erhalten");

    // `resume_erasures()` vollendet die physische Bereinigung bis `Purged`.
    let backlog = engine.resume_erasures().await.unwrap();
    assert!(
        backlog.is_empty(),
        "nach resume_erasures muss der Löschrückstand leer sein: {backlog:?}"
    );
    let evidence = col.erasure_evidence(&doc_a).await.unwrap();
    assert!(
        matches!(evidence, ErasureEvidence::Purged { .. }),
        "nach resume_erasures muss ErasureEvidence::Purged gelten, bekam {evidence:?}"
    );

    drop(col);
    engine.close().await.unwrap();
}

/// `AP5`: Unverschlüsselter Store lehnt `AwaitLevel::CryptoErased` fail-closed mit
/// `CapabilityUnsupported` ab und lässt das Dokument vollständig unberührt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ap5_await_crypto_erased_unverschluesselt_ist_capability_unsupported() {
    let (_dir, engine, col, name) = open_test_collection().await;
    assert!(!engine.supports_crypto_erased());

    let doc_a = DocKey::try_new(b"unverschluesselt-doc".to_vec()).unwrap();
    col.insert(test_write(
        &name,
        "unverschluesselt-doc",
        "inhalt bleibt bei CapabilityUnsupported unberuehrt",
        "mem://unverschluesselt-doc",
    ))
    .await
    .unwrap();

    let err = col
        .erase(
            crate::EraseTarget::Document {
                doc_key: doc_a.clone(),
            },
            AwaitLevel::CryptoErased,
        )
        .await
        .expect_err("unverschlüsselter Store muss AwaitLevel::CryptoErased ablehnen");
    assert!(
        matches!(err, ContextraError::CapabilityUnsupported(_)),
        "erwartet CapabilityUnsupported, bekam {err:?}"
    );

    let batch_err = col
        .erase_batch_with_options(
            vec![doc_a.clone()],
            AwaitLevel::CryptoErased,
            &EraseOptions::default(),
        )
        .await
        .expect_err("erase_batch_with_options muss CryptoErased ebenfalls fail-closed ablehnen");
    assert!(
        matches!(batch_err, ContextraError::CapabilityUnsupported(_)),
        "erwartet CapabilityUnsupported, bekam {batch_err:?}"
    );

    // Dokument wurde weder zurückgezogen noch verändert.
    let principal = crate::Principal::for_tenant(TenantId::SYSTEM);
    let loaded = col
        .get(&doc_a, &principal, crate::ScopeOpts::default())
        .await
        .unwrap();
    assert_eq!(
        loaded.chunks[0].text,
        "inhalt bleibt bei CapabilityUnsupported unberuehrt"
    );
    assert_eq!(
        col.erasure_evidence(&doc_a).await.unwrap(),
        ErasureEvidence::Active
    );
    assert!(engine.erasure_backlog().await.unwrap().is_empty());

    drop(col);
    engine.close().await.unwrap();
}

/// `AP5`: Verschlüsselter Store erfüllt `AwaitLevel::CryptoErased` ehrlich mit
/// `EraseStage::CryptoErased` + `crypto_erased == true` (ohne vorzeitiges `Purged`);
/// danach vollendet `resume_erasures()` bis `Purged`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ap5_await_crypto_erased_verschluesselt_widerruft_dek_und_resume_vollendet_purged() {
    const PASS: &str = "ap5-await-crypto-erased-pass";

    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::at_path(dir.path()).with_passphrase(PASS.into()))
        .await
        .unwrap();
    // Ersten Hintergrundlauf abwarten, damit der Worker auf `wake` ruht.
    engine.resume_erasures().await.unwrap();
    assert!(engine.supports_crypto_erased());

    let name = CollectionName::try_new("default").unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
        .await
        .unwrap();
    let doc_a = DocKey::try_new(b"crypto-erased-doc-a".to_vec()).unwrap();
    let doc_b = DocKey::try_new(b"crypto-erased-nachbar-b".to_vec()).unwrap();
    col.insert(test_write(
        &name,
        "crypto-erased-doc-a",
        "streng vertraulicher text fuer crypto erased",
        "mem://crypto-a",
    ))
    .await
    .unwrap();
    col.insert(test_write(
        &name,
        "crypto-erased-nachbar-b",
        "nachbar bleibt nach crypto erased sichtbar",
        "mem://crypto-b",
    ))
    .await
    .unwrap();

    let outcome = col
        .erase(
            crate::EraseTarget::Document {
                doc_key: doc_a.clone(),
            },
            AwaitLevel::CryptoErased,
        )
        .await
        .unwrap();
    assert_eq!(outcome.stage, crate::EraseStage::CryptoErased);
    assert!(outcome.crypto_erased);
    assert!(outcome.affected_slots >= 1);

    // Sofort unsichtbar, noch NICHT `Purged`, kein verfrühter Beleg.
    let principal = crate::Principal::for_tenant(TenantId::SYSTEM);
    assert!(matches!(
        col.get(&doc_a, &principal, crate::ScopeOpts::default())
            .await,
        Err(ContextraError::NotFound(_))
    ));
    assert_eq!(
        col.erasure_evidence(&doc_a).await.unwrap(),
        ErasureEvidence::Pending
    );
    assert!(col.erasure_receipt(&doc_a).await.unwrap().is_none());

    let open_jobs = col.storage.erasure_kernel().open_jobs();
    assert_eq!(open_jobs.len(), 1);
    let open_status = col
        .storage
        .erasure_kernel()
        .status(open_jobs[0].id)
        .unwrap();
    assert_eq!(
        open_status.state,
        contextra_types::ErasureState::KeysDestroying
    );

    // Nachfolgendes `resume_erasures()` vollendet bis `Purged`.
    let backlog = engine.resume_erasures().await.unwrap();
    assert!(
        backlog.is_empty(),
        "nach resume_erasures muss der Rückstand leer sein: {backlog:?}"
    );
    let evidence = col.erasure_evidence(&doc_a).await.unwrap();
    assert!(
        matches!(evidence, ErasureEvidence::Purged { .. }),
        "nach resume_erasures muss Purged gelten, bekam {evidence:?}"
    );

    // Nachbar B bleibt unberührt und lesbar.
    let loaded_b = col
        .get(&doc_b, &principal, crate::ScopeOpts::default())
        .await
        .unwrap();
    assert_eq!(
        loaded_b.chunks[0].text,
        "nachbar bleibt nach crypto erased sichtbar"
    );

    drop(col);
    engine.close().await.unwrap();
}

/// `B-734`: `purge_retired()` sammelt auch bereits kryptografisch widerrufene retired
/// Datensätze (einschließlich überschriebener Altfassungen) sauber ein und bereinigt sie
/// bis `Purged`, statt an der Entschlüsselung zu scheitern.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b734_purge_retired_bereinigt_widerrufene_retired_records() {
    const PASS: &str = "b734-purge-retired-revoked-pass";

    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::at_path(dir.path()).with_passphrase(PASS.into()))
        .await
        .unwrap();
    engine.resume_erasures().await.unwrap();

    let name = CollectionName::try_new("default").unwrap();
    let col = engine
        .create_collection(TenantId::SYSTEM, name.clone(), 0, &[])
        .await
        .unwrap();
    let doc_a = DocKey::try_new(b"revoked-retired-a".to_vec()).unwrap();
    col.insert(test_write(
        &name,
        "revoked-retired-a",
        "alte fassung die retired wird",
        "mem://revoked-retired-a",
    ))
    .await
    .unwrap();
    col.upsert(test_write(
        &name,
        "revoked-retired-a",
        "neue fassung vor crypto erased",
        "mem://revoked-retired-a",
    ))
    .await
    .unwrap();

    let crypto_out = col
        .erase(
            crate::EraseTarget::Document {
                doc_key: doc_a.clone(),
            },
            AwaitLevel::CryptoErased,
        )
        .await
        .unwrap();
    assert_eq!(crypto_out.stage, crate::EraseStage::CryptoErased);
    assert!(crypto_out.crypto_erased);

    let purge_out = col.purge_retired().await.unwrap();
    assert_eq!(purge_out.stage, crate::EraseStage::Purged);
    assert_eq!(col.retired_backlog().await.unwrap().records, 0);
    let rest = engine.erasure_backlog().await.unwrap();
    assert!(rest.is_empty(), "Rückstand nach purge_retired: {rest:?}");
    assert!(matches!(
        col.erasure_evidence(&doc_a).await.unwrap(),
        ErasureEvidence::Purged { .. }
    ));

    drop(col);
    engine.close().await.unwrap();
}
