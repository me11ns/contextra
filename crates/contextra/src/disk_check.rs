//! # Modul: disk_check
//!
//! **Zweck:** Plattenprüfung nach dem physischen Löschen: Marken suchen, die gemeldete Stufe
//! begrenzen und den Befund in den Löschbelegen festhalten.

use std::num::NonZeroUsize;
use std::path::Path;

use contextra_engine::{CollectionHandle, DiskFinding, EraseStage, ErasureEvidence, ErasureMarks};
use contextra_types::{ContextraError, DocKey};

use crate::erase::{is_encrypted_dir, lower_stage, DiskCheck, NotCheckable, ScanContext};
use crate::EraseReport;

/// Hält den Befund des Plattenscans in den Löschbelegen fest (`B-744`, `B-747`). Bis dahin,
/// auch wenn der Ablauf vorher abbricht, steht der Beleg auf „Scan offen“. Welche Belege der
/// Befund trifft, entscheiden die Marken (`B-767`, [`CollectionHandle::record_scan`]).
pub(crate) async fn record_check(
    col: &CollectionHandle,
    marks: &ErasureMarks,
    keys: &[DocKey],
    report: &EraseReport,
) -> Result<(), ContextraError> {
    let finding = match report.disk_check {
        Some(DiskCheck::Clean { .. }) => DiskFinding::Clean,
        Some(DiskCheck::Residue { .. }) => DiskFinding::Residue,
        // Verschlüsselt sagt keine Bytesuche etwas; es bleibt das Siegel (`D-226`).
        Some(DiskCheck::NotPossible(NotCheckable::Encrypted)) => DiskFinding::SealOnly,
        // Unvollständiger Scan ist kein Befund über das Dokument: Der Beleg bleibt „Scan offen“,
        // sonst hielte er auch nach Behebung der Sperre nie mehr `Purged`.
        Some(DiskCheck::NotPossible(NotCheckable::Unreadable)) | None => return Ok(()),
        Some(DiskCheck::NotPossible(_)) => DiskFinding::NotCheckable,
    };
    col.record_scan(marks, keys, finding).await
}

/// `true`: Der Beleg trägt kein `Purged`, weil ein Rest gefunden wurde oder nach dem Dokument
/// nicht gesucht werden konnte. Verschlüsselt trägt ihn das Siegel (`D-226`).
pub(crate) async fn receipt_unproven(
    col: &CollectionHandle,
    key: &DocKey,
) -> Result<bool, ContextraError> {
    Ok(matches!(
        col.erasure_evidence(key).await?,
        ErasureEvidence::Pending | ErasureEvidence::Unscanned
    ))
}

/// Zweite, unabhängige Prüfung nach dem Purge: Stehen Marken der gelöschten Texte noch auf der
/// Platte? Der strukturelle Nachweis (`report.stage`) hängt nicht davon ab. Liefert die Marken,
/// nach denen zuletzt gesucht wurde (ohne die geteilten).
pub(crate) async fn check_disk(
    scan: &ScanContext<'_>,
    mut marks: ErasureMarks,
    report: &mut EraseReport,
) -> Result<ErasureMarks, ContextraError> {
    let not_possible = |why| Some(DiskCheck::NotPossible(why));
    if scan.encrypted || is_encrypted_dir(scan.data_dir) {
        report.disk_check = not_possible(NotCheckable::Encrypted);
        return Ok(marks);
    }
    if marks.is_empty() {
        report.disk_check = not_possible(if marks.unconfirmed_count() > 0 {
            NotCheckable::NotConfirmed
        } else {
            NotCheckable::TextTooShort
        });
        return Ok(marks);
    }
    marks = scan_marks(scan.data_dir, marks, report).await?;
    if report.occurrences > 0 {
        // Gleicher Text in einer gespeicherten Quelle ist kein Rest. Erst jetzt prüfen: Der
        // Abgleich liest den Bestand und ist ohne Treffer überflüssig.
        for col in &scan.collections {
            let shared = col.exclude_stored_texts(&mut marks).await?;
            report.shared_marks = report.shared_marks.saturating_add(shared);
        }
        if marks.is_empty() {
            report.occurrences = 0;
            report.disk_check = not_possible(if report.unreadable.is_empty() {
                NotCheckable::SharedText
            } else {
                NotCheckable::Unreadable
            });
            cap_unproven(report);
            return Ok(marks);
        }
        marks = scan_marks(scan.data_dir, marks, report).await?;
    }
    // Nur Namensmarken ergeben nie `Clean`: Dann wurde kein Text geprüft (`B-745`).
    report.disk_check = match (
        NonZeroUsize::new(report.occurrences),
        NonZeroUsize::new(marks.len()).filter(|_| marks.text_len() > 0),
    ) {
        (Some(occurrences), _) => Some(DiskCheck::Residue { occurrences }),
        _ if !report.unreadable.is_empty() => not_possible(NotCheckable::Unreadable),
        (None, Some(marks)) => Some(DiskCheck::Clean {
            files: report.files_scanned,
            marks,
        }),
        (None, None) if report.shared_marks > 0 => not_possible(NotCheckable::SharedText),
        (None, None) if marks.unconfirmed_count() > 0 => not_possible(NotCheckable::NotConfirmed),
        (None, None) => not_possible(NotCheckable::TextTooShort),
    };
    cap_unproven(report);
    Ok(marks)
}

/// Bei gefundenem Rest oder ungeprüfter Datei nie `Purged` melden (`D-222` Nr. 9).
fn cap_unproven(report: &mut EraseReport) {
    if report.occurrences > 0 || !report.unreadable.is_empty() {
        report.stage = report.stage.map(|s| lower_stage(s, EraseStage::Purging));
    }
}

async fn scan_marks(
    data_dir: &Path,
    marks: ErasureMarks,
    report: &mut EraseReport,
) -> Result<ErasureMarks, ContextraError> {
    let root = data_dir.to_path_buf();
    let (marks, scan) = crate::ingest::blocking(move || {
        let scan = marks.scan_dir_with_unreadable(&root);
        (marks, scan)
    })
    .await?;
    (
        report.files_scanned,
        report.bytes_scanned,
        report.occurrences,
        report.unreadable,
    ) = scan?;
    Ok(marks)
}
