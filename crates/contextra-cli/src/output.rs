//! Ausgabeformatierung (JSON und Text) für `ingest`, `search` und `delete`.

use contextra::{
    BatchEraseReport, ByteScanReport, ErasePreview, EraseReport, EraseStage, ErasureBacklog,
    ErasureEvidence, HoldState, IngestReport, PurgeBasis, SearchResponse, VerifyReport,
};
use contextra::{DoctorReport, WalSegment};
use contextra_mcp::runtime_helpers::{
    disk_check_label, exception_labels, report_exceptions, shown_stage, stage_label,
};
use serde::Serialize;

use crate::error::CliError;

#[derive(Serialize)]
struct SearchJson<'a> {
    results: &'a [SearchHitJson<'a>],
    degraded: Vec<&'static str>,
}

#[derive(Serialize)]
struct SearchHitJson<'a> {
    source: &'a str,
    text: &'a str,
    score: f64,
    chunk_index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<u32>,
}

#[derive(Serialize)]
struct IngestJson<'a> {
    added: u32,
    updated: u32,
    unchanged: u32,
    removed: u32,
    skipped: Vec<SkippedJson<'a>>,
    warnings: Vec<WarningJson<'a>>,
}

#[derive(Serialize)]
struct WarningJson<'a> {
    path: &'a str,
    detail: &'a str,
}

#[derive(Serialize)]
struct SkippedJson<'a> {
    path: &'a str,
    reason: &'a str,
}

#[derive(Serialize)]
struct DeleteJson {
    stage: String,
    chunks: usize,
    files_scanned: usize,
    occurrences: usize,
    exceptions: Vec<String>,
    derived_erased: usize,
    derived_kept: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_check: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unreadable: Vec<String>,
}

#[derive(Serialize)]
struct DeleteReportJson {
    stage: &'static str,
    chunks: usize,
    files_scanned: usize,
    bytes_scanned: u64,
    hits: usize,
    timestamp: u64,
    exceptions: Vec<String>,
    derived_erased: usize,
    derived_kept: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_check: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unreadable: Vec<String>,
}

/// Fremdtext für das Terminal: Steuerzeichen außer Zeilenumbruch und Tabulator könnten die
/// Anzeige umschreiben. JSON maskiert sie selbst.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}

/// Gesamtstufe; `none`, wenn mindestens eine Quelle gescheitert ist.
fn stage_or_none(stage: Option<EraseStage>) -> &'static str {
    stage.map_or("none", stage_label)
}

pub(crate) fn to_json<T: Serialize>(value: &T) -> Result<String, CliError> {
    serde_json::to_string(value).map_err(|e| {
        CliError::internal(
            format!("JSON-Serialisierung fehlgeschlagen: {e}"),
            "Ausgabe prüfen".into(),
        )
    })
}

/// Formatiert eine [`SearchResponse`] als JSON oder lesbare Textliste.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_search(response: &SearchResponse, json: bool) -> Result<String, CliError> {
    let hits: Vec<SearchHitJson<'_>> = response
        .hits
        .iter()
        .map(|hit| SearchHitJson {
            source: &hit.source,
            text: &hit.text,
            score: hit.score,
            chunk_index: hit.chunk_index,
            page: hit.page,
        })
        .collect();
    format_search_hits(&hits, response.degraded, json)
}

fn format_search_hits(
    hits: &[SearchHitJson<'_>],
    degraded: bool,
    json: bool,
) -> Result<String, CliError> {
    if json {
        let payload = SearchJson {
            results: hits,
            degraded: if degraded { vec!["vector"] } else { Vec::new() },
        };
        return to_json(&payload);
    }

    if hits.is_empty() {
        return Ok("Keine Treffer.\n".to_string());
    }
    let mut out = String::new();
    for (idx, hit) in hits.iter().enumerate() {
        format_hit_text(&mut out, idx + 1, hit);
    }
    if degraded {
        out.push_str("Hinweis: Suche degradiert (ohne Vektorsignal).\n");
    }
    Ok(out)
}

fn format_hit_text(out: &mut String, rank: usize, hit: &SearchHitJson<'_>) {
    let page = hit
        .page
        .map_or_else(String::new, |p| format!(", Seite {p}"));
    out.push_str(&format!(
        "{rank}. {} (Chunk {}{page}, Score {:.4})\n{}\n\n",
        printable(hit.source),
        hit.chunk_index,
        hit.score,
        printable(hit.text)
    ));
}

/// Formatiert einen [`IngestReport`] als JSON oder Zusammenfassung.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_ingest(report: &IngestReport, json: bool) -> Result<String, CliError> {
    if json {
        let payload = IngestJson {
            added: report.added,
            updated: report.updated,
            unchanged: report.unchanged,
            removed: report.removed,
            skipped: report
                .skipped
                .iter()
                .map(|s| SkippedJson {
                    path: &s.path,
                    reason: &s.reason,
                })
                .collect(),
            warnings: report
                .warnings
                .iter()
                .map(|w| WarningJson {
                    path: &w.path,
                    detail: &w.detail,
                })
                .collect(),
        };
        return to_json(&payload);
    }

    let mut out = format!(
        "added={} updated={} unchanged={} removed={} skipped={} warnings={}",
        report.added,
        report.updated,
        report.unchanged,
        report.removed,
        report.skipped.len(),
        report.warnings.len()
    );
    for skipped in &report.skipped {
        out.push_str(&format!(
            "\n  skipped: {} ({})",
            printable(&skipped.path),
            printable(&skipped.reason)
        ));
    }
    for warning in &report.warnings {
        out.push_str(&format!(
            "\n  warning: {} ({})",
            printable(&warning.path),
            printable(&warning.detail)
        ));
    }
    Ok(out)
}

/// Formatiert einen [`EraseReport`] als JSON oder Zusammenfassung.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_delete(report: &EraseReport, json: bool) -> Result<String, CliError> {
    let disk_check = report.disk_check.map(disk_check_label);
    let stage = shown_stage(report.stage, Some(&report.exceptions))
        .map_or_else(|| "None".to_string(), |s| format!("{s:?}"));
    if json {
        let payload = DeleteJson {
            stage,
            chunks: report.chunks,
            files_scanned: report.files_scanned,
            occurrences: report.occurrences,
            exceptions: report_exceptions(report, "unknown"),
            derived_erased: report.derived_erased,
            derived_kept: report.derived_kept,
            disk_check,
            unreadable: unreadable_names(report),
        };
        return to_json(&payload);
    }

    let suffix = disk_check.map_or_else(String::new, |label| format!(" disk_check={label}"));
    Ok(format!(
        "stage={stage} chunks={} files_scanned={} occurrences={}{suffix}{}",
        report.chunks,
        report.files_scanned,
        report.occurrences,
        notes(report)
    ))
}

fn unreadable_names(report: &EraseReport) -> Vec<String> {
    report
        .unreadable
        .iter()
        .map(|p| p.display().to_string())
        .collect()
}

/// Ausnahmen und Ableitungen als Textzusatz, leer ohne Befund.
fn notes(report: &EraseReport) -> String {
    let mut out = String::new();
    for name in unreadable_names(report) {
        out.push_str(&format!(" unreadable={}", printable(&name)));
    }
    if report.derived_erased > 0 {
        out.push_str(&format!(" derived_erased={}", report.derived_erased));
    }
    if report.derived_kept > 0 {
        out.push_str(&format!(" derived_kept={}", report.derived_kept));
    }
    let exceptions = report_exceptions(report, "unbekannt");
    if !exceptions.is_empty() {
        out.push_str(&format!(" exceptions={}", exceptions.join(",")));
    }
    out
}

/// Formatiert den Bericht von `erase` je Quelle. Ohne `plain` steht statt der Quelle ihre
/// Position im Aufruf (für `--report`, ohne Klartext und ohne Hash, `D-222` Nr. 8).
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_erase_batch(
    batch: &BatchEraseReport,
    json: bool,
    plain: bool,
    timestamp: u64,
) -> Result<String, CliError> {
    let report = &batch.report;
    if json {
        let sources: Vec<_> = batch
            .sources
            .iter()
            .enumerate()
            .map(|(index, s)| {
                let mut entry = match &s.outcome {
                    Ok(chunks) => serde_json::json!({ "ok": true, "chunks": chunks }),
                    Err(e) => serde_json::json!({
                        "ok": false, "error": format!("{:?}", e.class())
                    }),
                };
                if let Some(map) = entry.as_object_mut() {
                    let (key, value) = if plain {
                        ("source", serde_json::json!(s.source))
                    } else {
                        ("position", serde_json::json!(index.saturating_add(1)))
                    };
                    map.insert(key.to_string(), value);
                }
                entry
            })
            .collect();
        return to_json(&serde_json::json!({
            "stage": shown_stage(report.stage, Some(&report.exceptions)).map(stage_label),
            "chunks": report.chunks,
            "files_scanned": report.files_scanned,
            "bytes_scanned": report.bytes_scanned,
            "hits": report.occurrences,
            "timestamp": timestamp,
            "disk_check": report.disk_check.map(disk_check_label),
            "shared_marks": report.shared_marks,
            "unreadable": unreadable_names(report),
            "derived_erased": report.derived_erased,
            "derived_kept": report.derived_kept,
            "exceptions": report_exceptions(report, "unknown"),
            "sources": sources,
        }));
    }
    let mut lines: Vec<String> = batch
        .sources
        .iter()
        .enumerate()
        .map(|(index, s)| {
            let name = if plain {
                s.source.clone()
            } else {
                format!("#{}", index.saturating_add(1))
            };
            match &s.outcome {
                Ok(chunks) => format!("ok chunks={chunks} {name}"),
                // Die Meldung kann den Schlüssel nennen: ohne Klartext nur die Klasse.
                Err(e) if !plain => format!("fehler {name} ({:?})", e.class()),
                Err(e) => format!("fehler {name} ({e})"),
            }
        })
        .collect();
    lines.push(format!(
        "stage={} chunks={} files_scanned={} occurrences={}{}",
        stage_or_none(shown_stage(report.stage, Some(&report.exceptions))),
        report.chunks,
        report.files_scanned,
        report.occurrences,
        notes(report)
    ));
    if let Some(check) = report.disk_check {
        lines.push(format!("disk_check={}", disk_check_label(check)));
    }
    Ok(lines.join("\n"))
}

/// Formatiert den Löschbericht für `--report` als JSON ohne Klartext (WP4).
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_delete_report(report: &EraseReport, timestamp: u64) -> Result<String, CliError> {
    let payload = DeleteReportJson {
        stage: stage_or_none(shown_stage(report.stage, Some(&report.exceptions))),
        chunks: report.chunks,
        files_scanned: report.files_scanned,
        bytes_scanned: report.bytes_scanned,
        hits: report.occurrences,
        timestamp,
        exceptions: report_exceptions(report, "unknown"),
        derived_erased: report.derived_erased,
        derived_kept: report.derived_kept,
        disk_check: report.disk_check.map(disk_check_label),
        unreadable: unreadable_names(report),
    };
    serde_json::to_string_pretty(&payload).map_err(|e| {
        CliError::internal(
            format!("JSON-Serialisierung fehlgeschlagen: {e}"),
            "Ausgabe prüfen".into(),
        )
    })
}

/// Name der Belegart (`D-226`).
fn basis_label(basis: PurgeBasis) -> &'static str {
    match basis {
        PurgeBasis::ContentScan => "content_scan",
        PurgeBasis::Seal => "seal",
        _ => "unbekannt",
    }
}

/// Formatiert die Bestätigung von `hold set`.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_hold_set(
    collection: &str,
    source: &str,
    hold_id: &str,
    reason: &str,
    json: bool,
) -> Result<String, CliError> {
    if json {
        return to_json(&serde_json::json!({
            "action": "set",
            "collection": collection,
            "source": source,
            "hold_id": hold_id,
            "reason": reason,
            "ok": true,
        }));
    }
    Ok(format!(
        "hold=set collection={} source={} hold_id={} reason={}",
        printable(collection),
        printable(source),
        printable(hold_id),
        printable(reason),
    ))
}

/// Formatiert den [`HoldState`] von `hold release` oder `hold state`.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_hold_state(
    action: &str,
    collection: &str,
    source: &str,
    state: &HoldState,
    json: bool,
) -> Result<String, CliError> {
    if json {
        return to_json(&serde_json::json!({
            "action": action,
            "collection": collection,
            "source": source,
            "restricted": state.restricted,
            "holds": state.holds,
        }));
    }
    let holds = if state.holds.is_empty() {
        "-".to_string()
    } else {
        state
            .holds
            .iter()
            .map(|h| printable(h))
            .collect::<Vec<_>>()
            .join(",")
    };
    Ok(format!(
        "hold={} collection={} source={} restricted={} holds={holds}",
        printable(action),
        printable(collection),
        printable(source),
        state.restricted,
    ))
}

/// Formatiert einen [`VerifyReport`] als JSON oder Zusammenfassung.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_verify_erased(report: &VerifyReport, json: bool) -> Result<String, CliError> {
    let stage = shown_stage(report.stage, report.exceptions.as_deref());
    let mut basis = None;
    let (evidence, records, receipt) = match &report.evidence {
        ErasureEvidence::Unknown => ("unknown", None, None),
        ErasureEvidence::Active => ("active", None, None),
        ErasureEvidence::Retired { records } => ("retired", Some(*records), None),
        ErasureEvidence::Pending => ("pending", None, None),
        // Gelöscht, aber der Plattenscan steht aus oder konnte nichts prüfen: nie `purged`.
        ErasureEvidence::Unscanned => ("unscanned", None, None),
        ErasureEvidence::Restricted => ("restricted", None, None),
        ErasureEvidence::Purged {
            erasure_id,
            completed_at_ms,
            basis: found,
        } => {
            basis = Some(basis_label(*found));
            ("purged", Some(0), Some((erasure_id, *completed_at_ms)))
        }
        other => {
            return Err(CliError::internal(
                format!("Unbekannter Löschbeleg {other:?}"),
                "CLI und Bibliothek auf denselben Stand bringen".into(),
            ))
        }
    };
    // Nur ein Beleg sagt etwas über Ausnahmen; fehlt die Angabe darin, heißt sie unbekannt.
    let purged = receipt.is_some();
    let exceptions = report.exceptions.as_deref().map(exception_labels);
    if json {
        let known = |value: Option<serde_json::Value>| {
            purged.then(|| value.unwrap_or_else(|| serde_json::json!("unknown")))
        };
        return to_json(&serde_json::json!({
            "exceptions": known(exceptions.map(Into::into)),
            "derived_kept": known(report.derived_kept.map(Into::into)),
            "evidence": evidence,
            "basis": basis,
            "stage": stage.map(stage_label),
            "remaining_records": records,
            "erasure_id": receipt.map(|(id, _)| id),
            "completed_at_ms": receipt.map(|(_, at)| at),
            "timestamp": report.timestamp,
            "hardlinked_files": report.hardlinked_files.len(),
            "unchecked_own_keys": report.unchecked_own_keys,
        }));
    }
    let mut out = format!(
        "evidence={evidence} stage={} timestamp={}",
        stage_or_none(stage),
        report.timestamp
    );
    if let Some(records) = records {
        out.push_str(&format!(" remaining_records={records}"));
    }
    if let Some(basis) = basis {
        out.push_str(&format!(" basis={basis}"));
    }
    if let Some((id, at)) = receipt {
        out.push_str(&format!(" erasure_id={id} completed_at_ms={at}"));
        let unknown = || "unbekannt".to_string();
        out.push_str(&format!(
            " exceptions={} derived_kept={}",
            exceptions.map_or_else(unknown, |e| e.join(",")),
            report.derived_kept.map_or_else(unknown, |n| n.to_string())
        ));
    }
    if !report.hardlinked_files.is_empty() {
        out.push_str(&format!(
            " hardlinked_files={}",
            report.hardlinked_files.len()
        ));
    }
    if report.unchecked_own_keys {
        out.push_str(
            " unchecked_own_keys=true (Dokumente mit eigenem Schlüssel sind über die Quelle nicht \
             auffindbar; den Schlüssel als Quelle prüfen)",
        );
    }
    Ok(out)
}

/// Formatiert die Bytesuche von `verify-erased --bytes`. Nennt bewusst keine Löschstufe.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_byte_scan(report: &ByteScanReport, json: bool) -> Result<String, CliError> {
    if json {
        return to_json(&serde_json::json!({
            "files_scanned": report.files_scanned,
            "bytes_scanned": report.bytes_scanned,
            "hits": report.hits,
            "encrypted": report.encrypted,
            "timestamp": report.timestamp,
            "hardlinked_files": report.hardlinked_files.len(),
        }));
    }
    Ok(format!(
        "bytes files_scanned={} bytes_scanned={} hits={} encrypted={} timestamp={} (kein Löschnachweis)",
        report.files_scanned, report.bytes_scanned, report.hits, report.encrypted, report.timestamp
    ))
}

fn backlog_line(backlog: &ErasureBacklog) -> String {
    format!(
        "open_erasures={} pending_documents={} oldest_age_ms={} outstanding_files={} stuck_documents={}",
        backlog.open_jobs,
        backlog.pending_documents,
        backlog
            .oldest_age_ms
            .map_or_else(|| "-".to_string(), |ms| ms.to_string()),
        backlog.outstanding_files,
        backlog.stuck_documents
    )
}

fn backlog_json(backlog: &ErasureBacklog) -> serde_json::Value {
    serde_json::json!({
        "open_erasures": backlog.open_jobs,
        "pending_documents": backlog.pending_documents,
        "oldest_age_ms": backlog.oldest_age_ms,
        "outstanding_files": backlog.outstanding_files,
        "stuck_documents": backlog.stuck_documents,
    })
}

/// Formatiert die Vorschau von `erase --dry-run`.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_preview(previews: &[(String, ErasePreview)], json: bool) -> Result<String, CliError> {
    let derived = |p: &ErasePreview| -> Vec<String> {
        p.derived
            .iter()
            .map(|k| String::from_utf8_lossy(k.as_bytes()).into_owned())
            .collect()
    };
    if json {
        let sources: Vec<_> = previews
            .iter()
            .map(|(source, p)| {
                serde_json::json!({
                    "source": source, "found": p.found, "records": p.records,
                    "derived": derived(p), "rejected": p.rejected
                })
            })
            .collect();
        return to_json(&serde_json::json!({ "dry_run": true, "sources": sources }));
    }
    Ok(previews
        .iter()
        .map(|(source, p)| {
            let mut line = format!(
                "vorschau found={} records={} derived={} rejected={} {source}",
                p.found,
                p.records,
                p.derived.len(),
                p.rejected
            );
            for key in derived(p) {
                line.push_str(&format!("\n  abgeleitet: {}", printable(&key)));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Formatiert den Rückstand der Löschkette (`erase --resume`).
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_backlog(
    backlog: &ErasureBacklog,
    hardlinked_files: usize,
    json: bool,
) -> Result<String, CliError> {
    if json {
        let mut value = backlog_json(backlog);
        if let Some(map) = value.as_object_mut() {
            map.insert("hardlinked_files".to_string(), hardlinked_files.into());
        }
        return to_json(&value);
    }
    Ok(format!(
        "{} hardlinked_files={hardlinked_files}",
        backlog_line(backlog)
    ))
}

#[derive(Serialize)]
struct WalSegmentJson<'a> {
    seg_id: u32,
    path: String,
    encrypted: bool,
    frames_ok: u64,
    tail_issue: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

fn wal_json(segments: &[WalSegment]) -> Vec<WalSegmentJson<'_>> {
    segments
        .iter()
        .map(|s| WalSegmentJson {
            seg_id: s.seg_id,
            path: s.path.display().to_string(),
            encrypted: s.encrypted,
            frames_ok: s.frames_ok,
            tail_issue: s.tail_issue,
            error: s.error.as_deref(),
        })
        .collect()
}

fn wal_line(s: &WalSegment) -> String {
    let mut line = format!(
        "wal segment={} frames_ok={} encrypted={} tail_issue={}",
        s.seg_id, s.frames_ok, s.encrypted, s.tail_issue
    );
    if let Some(e) = &s.error {
        line.push_str(&format!(" error={e}"));
    }
    line
}

/// `true`, wenn ein WAL-Segment Fehler oder einen auffälligen Tail meldet.
pub fn wal_has_findings(segments: &[WalSegment]) -> bool {
    segments.iter().any(|s| s.error.is_some() || s.tail_issue)
}

/// Formatiert den Befund von `wal inspect` (ohne Klartext, nur Metadaten).
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_wal_inspect(segments: &[WalSegment], json: bool) -> Result<String, CliError> {
    if json {
        return to_json(&serde_json::json!({
            "findings": wal_has_findings(segments),
            "segments": wal_json(segments),
        }));
    }
    if segments.is_empty() {
        return Ok("wal segments=0".to_string());
    }
    Ok(segments.iter().map(wal_line).collect::<Vec<_>>().join("\n"))
}

/// Formatiert den Bericht von `doctor`. Nicht geprüfte Punkte stehen ausdrücklich als
/// `nicht_geprueft`, nie als gesund.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_doctor(report: &DoctorReport, json: bool) -> Result<String, CliError> {
    format_doctor_checked(report, report.healthy(), json)
}

/// Wie [`format_doctor`], mit dem Urteil des Befehls: `healthy` darf dem Exit-Code (etwa
/// überfällig Zurückgezogenes) nicht widersprechen.
///
/// # Errors
/// Bei einem Serialisierungsfehler.
pub fn format_doctor_checked(
    report: &DoctorReport,
    healthy: bool,
    json: bool,
) -> Result<String, CliError> {
    let provider = if report.provider_ready {
        "bereit"
    } else if report.provider_unreachable {
        "nicht_erreichbar"
    } else {
        "deaktiviert"
    };
    if json {
        let payload = serde_json::json!({
            "healthy": healthy,
            "store_open": "ok",
            "collections": report.collections,
            "provider": provider,
            "wal_findings": wal_has_findings(&report.wal),
            "wal": wal_json(&report.wal),
            "free_space": "nicht_geprueft",
            "lost_vector_segments": report.lost_vector_segments,
            "documents_without_vector": report.documents_without_vector,
            "erasures": backlog_json(&report.erasures),
            "retired_records": report.retired_records,
            "oldest_retired_at_ms": report.oldest_retired_at_ms,
            "retired_age_unknown": report.retired_age_unknown,
            "store_id": contextra::encode_hex(&report.store_id),
            "storage_fs_class": report.storage_fs_class,
            "storage_env_hints": report.storage_env_hints,
        });
        return to_json(&payload);
    }
    let mut lines = vec![
        format!("healthy={healthy}"),
        "store_open=ok (Format und Schlüsselkopf beim Öffnen geprüft)".to_string(),
        format!("collections={}", report.collections),
        format!("provider={provider}"),
        backlog_line(&report.erasures),
        "free_space=nicht_geprueft (Reserve von der Fassade nicht angeboten)".to_string(),
        format!(
            "storage_fs_class={} storage_env_hints={}",
            report.storage_fs_class.as_deref().unwrap_or("unbekannt"),
            if report.storage_env_hints.is_empty() {
                "keine".to_string()
            } else {
                report.storage_env_hints.join(",")
            }
        ),
        format!(
            "retired_records={} oldest_retired_at_ms={} retired_age_unknown={}",
            report.retired_records,
            report
                .oldest_retired_at_ms
                .map_or_else(|| "-".to_string(), |ms| ms.to_string()),
            report.retired_age_unknown
        ),
    ];
    lines.push(format!(
        "store_id={}",
        contextra::encode_hex(&report.store_id)
    ));
    if report.lost_vector_segments > 0 {
        lines.push(format!(
            "lost_vector_segments={} documents_without_vector={} (Quellen neu einlesen)",
            report.lost_vector_segments, report.documents_without_vector
        ));
    }
    lines.extend(report.wal.iter().map(wal_line));
    Ok(lines.join("\n"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use contextra::{ErasureException, FileWarning, SkippedFile};
    use serde_json::Value;

    fn sample_hit(page: Option<u32>) -> SearchHitJson<'static> {
        SearchHitJson {
            chunk_index: 2,
            text: "Abschnittstext",
            score: 0.75,
            source: "/tmp/docs/kanarie.md",
            page,
        }
    }

    #[test]
    fn search_json_matches_contract() {
        let hits = [sample_hit(None), sample_hit(Some(3))];
        let raw = format_search_hits(&hits, true, true).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["degraded"], serde_json::json!(["vector"]));
        let results = v["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["source"], "/tmp/docs/kanarie.md");
        assert_eq!(results[0]["text"], "Abschnittstext");
        assert_eq!(results[0]["score"], 0.75);
        assert_eq!(results[0]["chunk_index"], 2);
        assert!(results[0].get("page").is_none());
        assert_eq!(results[1]["page"], 3);
    }

    #[test]
    fn unbekannte_ausnahmen_sind_keine_leere_liste() {
        let mut report = EraseReport::default();
        report.exceptions_unknown = true;
        assert!(format_delete(&report, false)
            .unwrap()
            .contains("exceptions=unbekannt"));
        let unknown = serde_json::json!(["unknown"]);
        for raw in [
            format_delete(&report, true).unwrap(),
            format_delete_report(&report, 1).unwrap(),
        ] {
            let v: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["exceptions"], unknown, "{raw}");
        }
    }

    fn seg(tail_issue: bool, error: Option<&str>) -> WalSegment {
        let mut s = WalSegment::default();
        s.seg_id = 1;
        s.path = "/d/wal/1".into();
        s.encrypted = false;
        s.frames_ok = 3;
        s.tail_issue = tail_issue;
        s.error = error.map(str::to_string);
        s
    }

    #[test]
    fn wal_inspect_json_flags_findings() {
        let clean = format_wal_inspect(&[seg(false, None)], true).unwrap();
        let v: Value = serde_json::from_str(&clean).unwrap();
        assert_eq!(v["findings"], false);
        assert_eq!(v["segments"][0]["frames_ok"], 3);
        let bad = format_wal_inspect(&[seg(true, Some("kaputt"))], true).unwrap();
        let v: Value = serde_json::from_str(&bad).unwrap();
        assert_eq!(v["findings"], true);
        assert_eq!(v["segments"][0]["error"], "kaputt");
    }

    #[test]
    fn doctor_never_claims_unchecked_free_space() {
        let mut report = DoctorReport::default();
        report.collections = 2;
        report.provider_ready = false;
        report.provider_unreachable = true;
        report.wal = vec![seg(false, None)];
        let v: Value = serde_json::from_str(&format_doctor(&report, true).unwrap()).unwrap();
        assert_eq!(v["healthy"], false);
        assert_eq!(v["provider"], "nicht_erreichbar");
        assert_eq!(v["free_space"], "nicht_geprueft");
        let text = format_doctor(&report, false).unwrap();
        assert!(text.contains("free_space=nicht_geprueft"));
    }

    #[test]
    fn steuerzeichen_erreichen_das_terminal_nicht() {
        let mut hit = sample_hit(None);
        hit.text = "a\u{1b}[2J\tb\nc\r";
        let text = format_search_hits(&[hit], false, false).unwrap();
        assert!(text.contains("a\u{fffd}[2J\tb\nc\u{fffd}"), "{text:?}");
    }

    #[test]
    fn doctor_healthy_folgt_dem_urteil_des_befehls() {
        let report = DoctorReport::default();
        let raw = format_doctor_checked(&report, false, true).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["healthy"], false);
    }

    #[test]
    fn search_text_is_readable() {
        let hits = [sample_hit(Some(4))];
        let text = format_search_hits(&hits, false, false).unwrap();
        assert!(text.contains("/tmp/docs/kanarie.md"));
        assert!(text.contains("Seite 4"));
        assert!(text.contains("Abschnittstext"));
    }

    #[test]
    fn ingest_json_matches_contract() {
        let mut skip = SkippedFile::default();
        skip.path = "/tmp/a.bin".to_string();
        skip.reason = "Dateityp wird nicht unterstützt".to_string();
        let mut report = IngestReport::default();
        report.added = 2;
        report.updated = 1;
        report.unchanged = 3;
        report.removed = 1;
        report.skipped = vec![skip];
        let mut warning = FileWarning::default();
        warning.path = "/tmp/b.eml".to_string();
        warning.detail = "Anhang übersprungen".to_string();
        report.warnings = vec![warning];
        let text = format_ingest(&report, false).unwrap();
        assert!(text.contains("warning: /tmp/b.eml (Anhang übersprungen)"));
        let raw = format_ingest(&report, true).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["added"], 2);
        assert_eq!(v["updated"], 1);
        assert_eq!(v["unchanged"], 3);
        assert_eq!(v["removed"], 1);
        assert_eq!(v["skipped"][0]["path"], "/tmp/a.bin");
        assert_eq!(v["skipped"][0]["reason"], "Dateityp wird nicht unterstützt");
        assert_eq!(v["warnings"][0]["path"], "/tmp/b.eml");
        assert_eq!(v["warnings"][0]["detail"], "Anhang übersprungen");
    }

    #[test]
    fn b872_sperre_zeigt_nie_purged() {
        let hold = [ErasureException::LegalHold {
            checkpoint: "c".into(),
        }];
        let purged = Some(EraseStage::Purged);
        assert_eq!(
            shown_stage(purged, Some(&hold)),
            Some(EraseStage::Restricted)
        );
        assert_eq!(shown_stage(purged, Some(&[])), purged);
        assert_eq!(shown_stage(purged, None), purged);

        let mut report = EraseReport::default();
        report.stage = purged;
        report.exceptions = hold.to_vec();
        for out in [
            format_delete(&report, true).unwrap(),
            format_delete(&report, false).unwrap(),
            format_delete_report(&report, 1).unwrap(),
        ] {
            assert!(!out.to_ascii_lowercase().contains("purged"), "{out}");
            assert!(out.to_ascii_lowercase().contains("restricted"), "{out}");
        }
        // `BatchEraseReport` ist `#[non_exhaustive]` ohne `Default`; JSON/Text von
        // `format_erase_batch` nutzen denselben `shown_stage`-Pfad.
        assert_eq!(
            shown_stage(report.stage, Some(&report.exceptions)).map(stage_label),
            Some("restricted")
        );
    }

    /// `B-870`: Fremdtext schreibt die Terminalanzeige nicht um.
    #[test]
    fn b870_steuerzeichen_werden_maskiert() {
        assert_eq!(
            printable("a\u{1b}[2J\r\u{7}b\n\tc"),
            "a\u{fffd}[2J\u{fffd}\u{fffd}b\n\tc"
        );
    }
}
