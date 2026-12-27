//! MCP-Handler für das Löschen über die Löschkette der Fassade (`Contextra::erase_batch`,
//! `contextra::drop_collection`, `contextra::erase_tenant`, `Contextra::purge`).
//!
//! `contextra_erase` entfernt Dokumente, Collections oder den gesamten Mandanten:
//! `await = accepted|gated` blendet Dokumente aus, `await = crypto_erased` vernichtet
//! Schlüssel in verschlüsselten Stores, `await = purged` (Standard, Art. 25 Abs. 2 DSGVO)
//! entfernt sie physisch. `contextra_purge` bereinigt alle zuvor logisch gelöschten Daten
//! und abgelaufene Löschbelege (`B-810`). Das logische Löschen ohne Bestätigung ist
//! `contextra_delete`, der Zustand je Dokument `contextra_erase_status`, die Vorschau
//! `contextra_erase_dry_run`.

use crate::store_access::{collection_name, doc_key, key_to_string};
use crate::validation::{optional_str, validate_collection_name};
use crate::{protocol::McpError, server::McpServer};
use contextra::{
    CollectionHandle, Contextra, DerivedPolicy, DiskCheck, EraseOptions, EraseReport, EraseStage,
    ErasureEvidence, ErasureException, ErasureReason, NotCheckable, PurgeBasis, SourceEraseOptions,
};
use contextra_types::AwaitLevel;
use serde_json::{json, Value};

/// Höchstzahl der `ids` je Aufruf.
const MAX_ERASE_IDS: usize = 256;

/// Validierter Dokument-Löschauftrag.
struct DocumentErase<'a> {
    collection: &'a str,
    ids: Vec<&'a str>,
    /// `true`, wenn `ids` statt `id` angegeben war; die Antwort trägt dann `results`.
    batch: bool,
}

/// Validiertes Löschziel nach Scope (`document`, `collection` oder `tenant`).
enum EraseScopeTarget<'a> {
    Document(DocumentErase<'a>),
    Collection(&'a str),
    Tenant,
}

fn check_id(id: &str) -> Result<&str, McpError> {
    if id.is_empty() || id.len() > 4096 || id.as_bytes().contains(&0) {
        return Err(McpError::invalid_params(
            "id must be 1..4096 bytes without NUL",
        ));
    }
    Ok(id)
}

fn target(args: &Value) -> Result<EraseScopeTarget<'_>, McpError> {
    let scope = args
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::invalid_params("missing or invalid scope"))?;
    let collection = optional_str(args, "collection")?.unwrap_or("default");
    match scope {
        "document" => {
            validate_collection_name(collection)?;
            let (ids, batch) = match (args.get("id"), args.get("ids")) {
                (Some(_), Some(_)) => {
                    return Err(McpError::invalid_params("use either id or ids, not both"))
                }
                (_, Some(list)) => {
                    let list = list
                        .as_array()
                        .filter(|l| !l.is_empty() && l.len() <= MAX_ERASE_IDS)
                        .ok_or_else(|| {
                            McpError::invalid_params("ids must be an array of 1..256 strings")
                        })?;
                    let ids = list
                        .iter()
                        .map(|v| {
                            v.as_str()
                                .ok_or_else(|| McpError::invalid_params("ids must be strings"))
                                .and_then(check_id)
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    (ids, true)
                }
                (id, None) => {
                    let id = id
                        .and_then(Value::as_str)
                        .ok_or_else(|| McpError::invalid_params("document scope requires id"))?;
                    (vec![check_id(id)?], false)
                }
            };
            Ok(EraseScopeTarget::Document(DocumentErase {
                collection,
                ids,
                batch,
            }))
        }
        "collection" => {
            validate_collection_name(collection)?;
            if collection == "default" {
                return Err(McpError::invalid_params(
                    "default collection cannot be erased as collection",
                ));
            }
            Ok(EraseScopeTarget::Collection(collection))
        }
        "tenant" => Ok(EraseScopeTarget::Tenant),
        _ => Err(McpError::invalid_params(
            "scope must be document, collection, or tenant",
        )),
    }
}

pub(crate) fn stage_label(stage: EraseStage) -> &'static str {
    match stage {
        EraseStage::Retired => "retired",
        EraseStage::Gated => "gated",
        EraseStage::CryptoErased => "crypto_erased",
        EraseStage::Purging => "purging",
        EraseStage::Purged => "purged",
        EraseStage::Restricted => "restricted",
    }
}

/// Eine Sperre in den Ausnahmen ist nie `purged` (`L-8`, `D-230`), auch wenn die Stufe es
/// behauptet.
pub(crate) fn held_stage(
    stage: Option<EraseStage>,
    exceptions: &[ErasureException],
) -> Option<EraseStage> {
    if exceptions
        .iter()
        .any(|e| matches!(e, ErasureException::LegalHold { .. }))
    {
        Some(EraseStage::Restricted)
    } else {
        stage
    }
}

/// `true` nur, wenn die verlangte Stufe belegt erreicht ist (wie CLI `erase_exit`): keine
/// Sperre, kein Rest und keine Kopie unter einem zweiten Dateinamen (`D-222` Nr. 6).
pub(crate) fn level_reached(
    stage: Option<EraseStage>,
    exceptions: &[ErasureException],
    residue_hits: usize,
    level: AwaitLevel,
) -> bool {
    let external = exceptions
        .iter()
        .any(|e| matches!(e, ErasureException::ExternalHardlink { .. }));
    if residue_hits > 0 || external {
        return false;
    }
    match held_stage(stage, exceptions) {
        None | Some(EraseStage::Restricted) => false,
        Some(stage) => match level {
            AwaitLevel::Accepted => true,
            AwaitLevel::Gated => stage != EraseStage::Retired,
            AwaitLevel::CryptoErased => {
                matches!(stage, EraseStage::CryptoErased | EraseStage::Purged)
            }
            // `AwaitLevel` ist `non_exhaustive`: Unbekanntes verlangt die höchste Stufe.
            _ => stage == EraseStage::Purged,
        },
    }
}

fn report_reached(report: &EraseReport, level: AwaitLevel) -> bool {
    level_reached(report.stage, &report.exceptions, report.occurrences, level)
}

/// Zustand aus Beleg und Ausnahmen: Eine Sperre macht aus `purged` `restricted` (`L-8`).
fn status_state<'a>(state: &'a str, exceptions: Option<&[ErasureException]>) -> &'a str {
    if state == "purged"
        && held_stage(None, exceptions.unwrap_or_default()) == Some(EraseStage::Restricted)
    {
        "restricted"
    } else {
        state
    }
}

/// Ergebnis des Plattenscans. Er sucht nur Stichproben der gelöschten Texte, deshalb nie
/// ein bloßes `clean`.
pub(crate) fn disk_check_label(check: DiskCheck) -> &'static str {
    match check {
        DiskCheck::NotPossible(NotCheckable::Encrypted) => "not_possible:encrypted",
        DiskCheck::NotPossible(NotCheckable::TextTooShort) => "not_possible:text_too_short",
        DiskCheck::NotPossible(NotCheckable::NotConfirmed) => "not_possible:not_confirmed",
        DiskCheck::NotPossible(NotCheckable::SharedText) => "not_possible:shared_text",
        DiskCheck::Clean { .. } => "sample_clean",
        DiskCheck::Residue { .. } => "residue",
    }
}

fn parse_reason_str(raw: &str) -> Result<ErasureReason, McpError> {
    match raw {
        "user_request" => Ok(ErasureReason::UserRequest),
        "legal_request" => Ok(ErasureReason::LegalRequest),
        "retention_expiry" => Ok(ErasureReason::RetentionExpiry),
        "operator_action" => Ok(ErasureReason::OperatorAction),
        "tenant_offboarding" => Ok(ErasureReason::TenantOffboarding),
        _ => Err(McpError::invalid_params("invalid or missing reason")),
    }
}

fn reason(args: &Value) -> Result<ErasureReason, McpError> {
    match args.get("reason").and_then(Value::as_str) {
        Some(raw) => parse_reason_str(raw),
        None => Err(McpError::invalid_params("invalid or missing reason")),
    }
}

/// Optionales `reason`-Feld mit vorgegebenem Standard (für `contextra_drop_collection`).
pub(crate) fn parse_reason_opt(
    args: &Value,
    default: ErasureReason,
) -> Result<ErasureReason, McpError> {
    match args.get("reason") {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(raw)) => parse_reason_str(raw),
        Some(_) => Err(McpError::invalid_params("invalid or missing reason")),
    }
}

/// `derived`: Umgang mit Dokumenten, die aus dem gelöschten abgeleitet sind.
pub(crate) fn derived_policy(args: &Value) -> Result<DerivedPolicy, McpError> {
    match args.get("derived").map(Value::as_str) {
        None | Some(Some("reject")) => Ok(DerivedPolicy::Reject),
        Some(Some("cascade")) => Ok(DerivedPolicy::Cascade),
        Some(Some("keep")) => Ok(DerivedPolicy::Keep),
        Some(_) => Err(McpError::invalid_params(
            "derived must be reject, cascade, or keep",
        )),
    }
}

/// `confirm_keep_derived`: Ausdrückliche Bestätigung bei `derived = "keep"` (`B-765`).
pub(crate) fn confirm_keep_derived(args: &Value) -> Result<bool, McpError> {
    match args.get("confirm_keep_derived") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(McpError::invalid_params(
            "confirm_keep_derived must be a boolean",
        )),
    }
}

/// Ausnahmen eines Löschberichts (wie CLI `output.rs`): Ein Beleg ohne Liste macht die
/// Aufzählung unvollständig, sodass `"unknown"` enthalten ist statt einer leeren Liste (`B-742`,
/// `B-813`).
pub(crate) fn report_exceptions(report: &EraseReport) -> Vec<String> {
    let mut labels: Vec<String> = report.exceptions.iter().map(|e| format!("{e:?}")).collect();
    if report.exceptions_unknown {
        labels.push("unknown".to_string());
    }
    labels
}

/// Formatiert den [`EraseReport`] eines Löschauftrags als JSON-Antwort.
pub(crate) fn format_erase_response(
    report: &EraseReport,
    level: AwaitLevel,
    all_ok: bool,
    results: Option<Vec<Value>>,
) -> Value {
    let stage = held_stage(report.stage, &report.exceptions);
    let label = stage.map(stage_label);
    let mut response = json!({
        "ok": all_ok && report_reached(report, level),
        "state": label,
        "guarantee": label,
        "gated": matches!(
            stage,
            Some(
                EraseStage::Gated
                    | EraseStage::Restricted
                    | EraseStage::Purging
                    | EraseStage::Purged
                    | EraseStage::CryptoErased
            )
        ),
        "restricted": stage == Some(EraseStage::Restricted),
        "purged": stage == Some(EraseStage::Purged),
        "crypto_erased": stage == Some(EraseStage::CryptoErased),
        "affected_slots": report.chunks,
        "derived_erased": report.derived_erased,
        "derived_kept": report.derived_kept,
        "residue_hits": report.occurrences,
        "disk_check": report.disk_check.map(disk_check_label),
        "exceptions": report_exceptions(report),
        "exceptions_unknown": report.exceptions_unknown
    });
    if let (Some(results), Some(map)) = (results, response.as_object_mut()) {
        map.insert("results".to_string(), Value::Array(results));
    }
    response
}

/// Führt den Auftrag über den geprüften Weg der Fassade aus (wie die CLI, samt Plattenscan).
/// Die gemeldete Stufe ist die niedrigste aller Dokumente und `null`, sobald eines gescheitert
/// ist: Teilerfolg heißt nie `purged`, ein gefundener Rest auch nicht.
async fn erase_documents(
    db: &Contextra,
    target: &DocumentErase<'_>,
    options: SourceEraseOptions,
) -> Result<Value, McpError> {
    let keys = target
        .ids
        .iter()
        .map(|id| doc_key(id))
        .collect::<Result<Vec<_>, _>>()?;
    let level = options.await_level;
    let batch = db
        .erase_batch(&collection_name(target.collection)?, keys, options)
        .await
        .map_err(McpError::from)?;
    let mut all_ok = true;
    let mut results = Vec::with_capacity(batch.sources.len());
    for entry in batch.sources {
        let id = entry.source;
        match entry.outcome {
            // Ein einzelnes `id` meldet seinen Fehler direkt.
            Err(e) if !target.batch => return Err(McpError::from(e)),
            Err(e) => {
                all_ok = false;
                results
                    .push(json!({ "id": id, "ok": false, "error": McpError::from(e).to_string() }));
            }
            Ok(affected) => {
                // Ohne Einzelbefund gilt die Stufe des Gesamtberichts.
                let (stage, exceptions) = entry
                    .detail
                    .as_ref()
                    .map_or((batch.report.stage, &batch.report.exceptions), |d| {
                        (Some(d.stage), &d.exceptions)
                    });
                results.push(json!({
                    "id": id,
                    "ok": level_reached(stage, exceptions, 0, level),
                    "state": held_stage(stage, exceptions).map(stage_label),
                    "affected_slots": affected,
                    "derived": entry.derived
                }));
            }
        }
    }
    Ok(format_erase_response(
        &batch.report,
        level,
        all_ok,
        target.batch.then_some(results),
    ))
}

impl McpServer {
    pub(crate) async fn handle_erase(&self, args: &Value) -> Result<Value, McpError> {
        if !self.sandbox.policy().allow_db_writes || !self.allow_erase {
            return Err(McpError::invalid_params("erase disabled"));
        }
        if args.get("confirm").and_then(Value::as_bool) != Some(true) {
            return Err(McpError::invalid_params("confirm must be explicitly true"));
        }
        let target = target(args)?;
        let reason = reason(args)?;
        let derived = derived_policy(args)?;
        let confirm_keep = confirm_keep_derived(args)?;
        // Privacy by Default (Art. 25 Abs. 2 DSGVO): ohne Angabe physisch bereinigen (`#A1`).
        let level = match args.get("await").map(Value::as_str) {
            None | Some(Some("purged")) => AwaitLevel::Purged,
            Some(Some("accepted")) => AwaitLevel::Accepted,
            Some(Some("gated")) => AwaitLevel::Gated,
            Some(Some("crypto_erased")) => AwaitLevel::CryptoErased,
            Some(_) => {
                return Err(McpError::invalid_params(
                    "await must be accepted, gated, crypto_erased, or purged",
                ))
            }
        };
        let options = SourceEraseOptions {
            reason,
            derived,
            confirm_keep_derived: confirm_keep,
            await_level: level,
            ..SourceEraseOptions::default()
        };
        match target {
            EraseScopeTarget::Document(doc_target) => {
                erase_documents(&self.db, &doc_target, options).await
            }
            EraseScopeTarget::Collection(col) => {
                let col_name = collection_name(col)?;
                let report = contextra::drop_collection(&self.db, &col_name, options)
                    .await
                    .map_err(McpError::from)?;
                let mut resp = format_erase_response(&report, level, true, None);
                if let Some(map) = resp.as_object_mut() {
                    map.insert("collection".to_string(), json!(col));
                }
                Ok(resp)
            }
            EraseScopeTarget::Tenant => {
                let report = contextra::erase_tenant(&self.db, options)
                    .await
                    .map_err(McpError::from)?;
                Ok(format_erase_response(&report, level, true, None))
            }
        }
    }

    /// Handler für `contextra_purge` (`B-810`): bereinigt alle zuvor logisch gelöschten
    /// Dokumente, überschriebenen Fassungen und abgelaufenen Löschbelege physisch.
    pub(crate) async fn handle_purge(&self, args: &Value) -> Result<Value, McpError> {
        if !self.sandbox.policy().allow_db_writes || !self.allow_erase {
            return Err(McpError::invalid_params("erase disabled"));
        }
        if args.get("confirm").and_then(Value::as_bool) != Some(true) {
            return Err(McpError::invalid_params("confirm must be explicitly true"));
        }
        let report = self.db.purge().await.map_err(McpError::from)?;
        Ok(json!({
            "ok": report_reached(&report, AwaitLevel::Purged),
            "stage": held_stage(report.stage, &report.exceptions).map(stage_label),
            "chunks": report.chunks,
            "derived_erased": report.derived_erased,
            "derived_kept": report.derived_kept,
            "residue_hits": report.occurrences,
            "exceptions": report_exceptions(&report),
            "exceptions_unknown": report.exceptions_unknown,
            "disk_check": report.disk_check.map(disk_check_label),
        }))
    }

    async fn require_collection(&self, name: &str) -> Result<CollectionHandle, McpError> {
        self.find_collection(name)
            .await?
            .ok_or_else(|| McpError::invalid_params(format!("collection not found: {name}")))
    }

    /// Löschzustand eines Dokuments aus Journal und Bestand. Bei `purged` kommen Ausnahmen und
    /// behaltene Ableitungen aus dem Beleg; `"unknown"` heißt nicht „keine“.
    pub(crate) async fn handle_erase_status(&self, args: &Value) -> Result<Value, McpError> {
        let id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| McpError::invalid_params("erase_status requires id"))?;
        let collection = optional_str(args, "collection")?.unwrap_or("default");
        validate_collection_name(collection)?;
        let col = self.require_collection(collection).await?;
        let key = doc_key(check_id(id)?)?;
        let evidence = col.erasure_evidence(&key).await.map_err(McpError::from)?;
        let mut basis = None;
        let (state, erasure_id, completed_at_ms) = match evidence {
            ErasureEvidence::Unknown => ("unknown", None, None),
            ErasureEvidence::Active => ("active", None, None),
            ErasureEvidence::Retired { .. } => ("retired", None, None),
            ErasureEvidence::Pending => ("pending", None, None),
            // Gelöscht, aber der Plattenscan steht aus oder konnte nichts prüfen: nie `purged`.
            ErasureEvidence::Unscanned => ("unscanned", None, None),
            ErasureEvidence::Purged {
                erasure_id,
                completed_at_ms,
                basis: found,
            } => {
                basis = Some(match found {
                    PurgeBasis::ContentScan => "content_scan",
                    PurgeBasis::Seal => "seal",
                    _ => "unbekannt",
                });
                ("purged", Some(erasure_id), Some(completed_at_ms))
            }
            other => {
                return Err(McpError::internal_error(format!(
                    "unbekannter Löschbeleg {other:?}"
                )))
            }
        };
        let mut state = state;
        let (mut exceptions, mut derived_kept) = (Value::Null, Value::Null);
        if state == "purged" {
            let receipt = col.erasure_receipt(&key).await.map_err(McpError::from)?;
            let (found, kept) = receipt.map_or((None, None), |r| (r.exceptions, r.derived_kept));
            state = status_state(state, found.as_deref());
            exceptions = found.map_or_else(
                || json!("unknown"),
                |all| json!(all.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>()),
            );
            derived_kept = kept.map_or_else(|| json!("unknown"), |n| json!(n));
        }
        let unchecked_own_keys = if state == "unknown" {
            col.has_erasure_receipts().await.map_err(McpError::from)?
        } else {
            false
        };
        // Hängende Dokumente zählt nur der Rückstand der ganzen Instanz.
        let stuck_documents = if state == "pending" {
            let doctor = self.db.doctor().await.map_err(McpError::from)?;
            Some(doctor.erasures.stuck_documents)
        } else {
            None
        };
        let purge_error = self.purge_failure.lock().await.clone();
        Ok(json!({
            "id": id,
            "state": state,
            "pending": state == "pending",
            "purged": state == "purged",
            "basis": basis,
            "erasure_id": erasure_id,
            "completed_at_ms": completed_at_ms,
            "exceptions": exceptions,
            "derived_kept": derived_kept,
            "unchecked_own_keys": unchecked_own_keys,
            "stuck_documents": stuck_documents,
            "purge_error": purge_error
        }))
    }

    /// Vorschau auf `contextra_erase`: schreibt nichts.
    pub(crate) async fn handle_erase_dry_run(&self, args: &Value) -> Result<Value, McpError> {
        let target = target(args)?;
        match target {
            EraseScopeTarget::Document(doc_target) => {
                let options = EraseOptions {
                    derived: derived_policy(args)?,
                    ..EraseOptions::default()
                };
                let keys = doc_target
                    .ids
                    .iter()
                    .map(|id| doc_key(id))
                    .collect::<Result<Vec<_>, _>>()?;
                let col = self.require_collection(doc_target.collection).await?;
                let previews = col
                    .erase_preview(&keys, &options)
                    .await
                    .map_err(McpError::from)?;
                let results: Vec<_> = previews
                    .iter()
                    .map(|p| {
                        json!({
                            "id": key_to_string(&p.doc_key),
                            "found": p.found,
                            "records": p.records,
                            "derived": p.derived.iter().map(key_to_string).collect::<Vec<_>>(),
                            "rejected": p.rejected
                        })
                    })
                    .collect();
                Ok(json!({ "dry_run": true, "results": results }))
            }
            EraseScopeTarget::Collection(col_name) => match self.find_collection(col_name).await? {
                Some(col) => {
                    let docs = col
                        .sources(&self.principal())
                        .map_err(McpError::from)?
                        .len();
                    Ok(json!({
                        "dry_run": true,
                        "scope": "collection",
                        "collection": col_name,
                        "found": true,
                        "documents": docs
                    }))
                }
                None => Ok(json!({
                    "dry_run": true,
                    "scope": "collection",
                    "collection": col_name,
                    "found": false,
                    "documents": 0
                })),
            },
            EraseScopeTarget::Tenant => {
                let names = self.db.collections().await.map_err(McpError::from)?;
                let principal = self.principal();
                let mut total_docs = 0usize;
                let mut col_names = Vec::with_capacity(names.len());
                for name in names {
                    let col = self.db.collection(&name).await.map_err(McpError::from)?;
                    let count = col.sources(&principal).map_err(McpError::from)?.len();
                    total_docs = total_docs.saturating_add(count);
                    col_names.push(name.as_str().to_string());
                }
                Ok(json!({
                    "dry_run": true,
                    "scope": "tenant",
                    "collections": col_names,
                    "documents": total_docs
                }))
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod level_tests {
    use super::*;

    fn hold() -> ErasureException {
        ErasureException::LegalHold {
            checkpoint: "c".into(),
        }
    }

    /// `B-826`: `ok` gibt es nur mit erreichter Stufe.
    #[test]
    fn b826_erfolg_nur_mit_erreichter_stufe() {
        let ok = |stage, level| level_reached(stage, &[], 0, level);
        assert!(ok(Some(EraseStage::Purged), AwaitLevel::Purged));
        for stage in [
            None,
            Some(EraseStage::Retired),
            Some(EraseStage::Purging),
            Some(EraseStage::CryptoErased),
            Some(EraseStage::Restricted),
        ] {
            assert!(!ok(stage, AwaitLevel::Purged), "{stage:?}");
        }
        assert!(!ok(Some(EraseStage::Purging), AwaitLevel::CryptoErased));
        assert!(!ok(Some(EraseStage::Retired), AwaitLevel::Gated));
        assert!(ok(Some(EraseStage::Gated), AwaitLevel::Gated));
        assert!(!ok(Some(EraseStage::Restricted), AwaitLevel::Accepted));
        let link = [ErasureException::ExternalHardlink { files: 1 }];
        let purged = Some(EraseStage::Purged);
        assert!(!level_reached(purged, &link, 0, AwaitLevel::Purged));
        assert!(!level_reached(purged, &[], 1, AwaitLevel::Purged));
        assert!(!level_reached(purged, &[hold()], 0, AwaitLevel::Purged));
    }

    /// `B-826`: Sperre und unvollständiger Lauf erscheinen in der Antwort nie als Erfolg.
    #[test]
    fn b826_antwort_meldet_sperre_und_teilstand() {
        let mut report = EraseReport::default();
        report.stage = Some(EraseStage::Purging);
        let resp = format_erase_response(&report, AwaitLevel::Purged, true, None);
        assert_eq!(resp["ok"], false, "{resp}");
        assert_eq!(resp["purged"], false, "{resp}");

        report.stage = Some(EraseStage::Purged);
        report.exceptions = vec![hold()];
        let resp = format_erase_response(&report, AwaitLevel::Purged, true, None);
        assert_eq!(resp["ok"], false, "{resp}");
        assert_eq!(resp["purged"], false, "{resp}");
        assert_eq!(resp["restricted"], true, "{resp}");
        assert_eq!(resp["state"], "restricted", "{resp}");

        assert_eq!(status_state("purged", Some(&[hold()])), "restricted");
        assert_eq!(status_state("purged", Some(&[])), "purged");
        assert_eq!(status_state("pending", Some(&[hold()])), "pending");
    }
}
