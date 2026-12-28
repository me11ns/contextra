//! Modul
//!
//! # Zweck & Architektur
//! Komponente von `contextra-ingest` (Ring 2).
//! Stellt Parser-, Extraktions- oder Hilfsfunktionen fuer die strukturierte Dokumentverarbeitung bereit.
//!
//! # Invarianten
//! - Zero-Panic: Alle Operationen sind defensiv aufgebaut.
//! - Fail-Closed: Fehlerhafte oder unvollstaendige Daten fuehren zu typisierten Fehlern.
//! - Kein externer I/O ueber Netzwerk oder unkontrollierte Dateisystempfade.

// FILE-CONTEXT
// ZWECK: MBOX (RFC 4155) Extractor-Implementierung.
// INVARIANTEN: Zero-Panic, isolierte Nachrichtenverarbeitung, max_archive_entries Limitierung.
// STAND: TS:2026-10-31T00:00:00Z

use crate::error::{IngestError, LimitKind};
use crate::extractor::ExtractContext;
use crate::format::FormatId;
use crate::formats::email::eml::extract_eml;
use crate::ir::{DocumentIr, ExtractWarning, WarningCode};

/// Extrahiert eine MBOX-Datei mit mehreren Nachrichten.
pub fn extract_mbox(input: &[u8], ctx: &ExtractContext<'_>) -> Result<DocumentIr, IngestError> {
    // Message-Grenzen in der MBOX ermitteln
    let raw_messages = split_mbox_messages(input);

    let count = raw_messages.len() as u64;
    let max_entries = u64::from(ctx.limits.max_archive_entries);

    if count > max_entries {
        return Err(IngestError::LimitExceeded {
            kind: LimitKind::ArchiveEntries,
            limit: max_entries,
            observed: count,
        });
    }

    if raw_messages.is_empty() {
        return Err(IngestError::Corrupt {
            format: Some(FormatId::Mbox),
            detail: "MBOX enthält keine Nachrichten".into(),
        });
    }

    let mut doc = DocumentIr::new(FormatId::Mbox);
    let mut success_count = 0u32;
    let mut corrupt_count = 0u32;

    for (idx, raw_msg) in raw_messages.into_iter().enumerate() {
        let msg_number = u32::try_from(idx).unwrap_or(u32::MAX).saturating_add(1);

        // ">From "-Escaping zurückübersetzen
        let unescaped_msg = unescape_mbox_from(raw_msg);

        match extract_eml(&unescaped_msg, ctx, Some(msg_number)) {
            Ok(mut msg_ir) => {
                success_count = success_count.saturating_add(1);

                // meta.title = Betreff der ersten erfolgreich geparsten Nachricht
                if doc.meta.title.is_none() && msg_ir.meta.title.is_some() {
                    doc.meta.title = msg_ir.meta.title.take();
                }

                doc.blocks.append(&mut msg_ir.blocks);
                doc.warnings.append(&mut msg_ir.warnings);
            }
            Err(e @ IngestError::LimitExceeded { .. }) => return Err(e),
            Err(err) => {
                corrupt_count = corrupt_count.saturating_add(1);
                doc.warnings.push(ExtractWarning {
                    code: WarningCode::FeatureLimited,
                    detail: format!("Nachricht {} beschädigt: {}", msg_number, err),
                });
            }
        }
    }

    // Wenn alle Nachrichten defekt sind => Corrupt
    if corrupt_count > 0 && success_count == 0 {
        return Err(IngestError::Corrupt {
            format: Some(FormatId::Mbox),
            detail: "Alle Nachrichten in der MBOX sind beschädigt".into(),
        });
    }

    Ok(doc)
}

fn split_mbox_messages(input: &[u8]) -> Vec<&[u8]> {
    let mut messages = Vec::new();
    let (mut start, mut offset) = (0usize, 0usize);
    let mut blank_line_preceding = true;

    for line in input.split_inclusive(|&b| b == b'\n') {
        if blank_line_preceding && line.starts_with(b"From ") && offset > start {
            messages.extend(input.get(start..offset));
            start = offset;
        }
        blank_line_preceding = line
            .strip_suffix(b"\n")
            .is_some_and(|content| content.iter().all(|&b| b == b'\r'));
        offset = offset.saturating_add(line.len());
    }

    messages.extend(input.get(start..).filter(|rest| !rest.is_empty()));
    messages
}

/// Macht `>From ` am Zeilenanfang wieder zu `From `; führende `\r` zählen nicht.
fn unescape_mbox_from(msg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(msg.len());
    for line in msg.split_inclusive(|&b| b == b'\n') {
        let returns = line.iter().take_while(|&&b| b == b'\r').count();
        let (head, rest) = line.split_at(returns);
        out.extend_from_slice(head);
        let escaped = rest.starts_with(b">From ");
        out.extend_from_slice(rest.get(usize::from(escaped)..).unwrap_or(rest));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mbox_unescape() {
        let input = b"From sender@test.com\n>From escaped line\nNormal line";
        let unescaped = unescape_mbox_from(input);
        let s = String::from_utf8_lossy(&unescaped);
        assert!(s.contains("From escaped line"));
        assert!(!s.contains(">From escaped line"));
    }

    #[test]
    fn test_mbox_split_only_after_empty_line() {
        let input = b"From sender1@test.com Mon Jan 1 10:00:00 2026\n\
From: sender1@test.com\n\
Header: From not a split line\n\
\n\
Body line 1\n\
\n\
From sender2@test.com Mon Jan 1 11:00:00 2026\n\
From: sender2@test.com\n";

        let messages = split_mbox_messages(input);
        assert_eq!(messages.len(), 2);
    }
}
