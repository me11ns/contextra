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
// ZWECK: AsciiDoc Extractor (WP M4).
// INVARIANTEN: Zero-Panic, '=' Überschriften, '----'/'....' Code-Blöcke, '|===' Tabellen.
// STAND: TS:2026-10-31T00:00:00Z

use crate::format::FormatId;
use crate::ir::{BlockKind, DocumentIr, Locator, Table};

/// Extrahiert AsciiDoc Dokumente.
pub fn parse_asciidoc(text: &str) -> DocumentIr {
    let mut ir = DocumentIr::new(FormatId::AsciiDoc);

    let mut lines = text.lines();
    let mut pending_lang: Option<String> = None;

    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Source block header [source,lang]
        if let Some(inner) = line
            .strip_prefix('[')
            .and_then(|l| l.strip_suffix(']'))
            .filter(|l| l.starts_with("source"))
        {
            if let Some(lang) = inner.split(',').nth(1) {
                pending_lang = Some(lang.trim().to_string());
            }
            continue;
        }

        let kind = if line == "----" || line == "...." {
            // Ein nicht geschlossener Block reicht bis zum Textende.
            let code: Vec<&str> = lines.by_ref().take_while(|l| l.trim() != line).collect();
            BlockKind::Code {
                lang: pending_lang.take(),
                text: code.join("\n"),
            }
        } else if line == "|===" {
            let rows = parse_table_rows(&mut lines);
            if rows.is_empty() {
                continue;
            }
            BlockKind::Table(Table {
                caption: None,
                header_rows: 1,
                rows,
                origin: (0, 0),
            })
        } else if let Some((level, title)) = heading(line) {
            if ir.meta.title.is_none() && level == 1 {
                ir.meta.title = Some(title.to_string());
            }
            BlockKind::Heading {
                level,
                text: title.to_string(),
            }
        } else if let Some(rest) = strip_admonition(line) {
            BlockKind::Quote {
                text: rest.to_string(),
            }
        } else if line.starts_with("* ") || line.starts_with("** ") || line.starts_with("- ") {
            list_item(false, line.trim_start_matches('*').trim_start_matches('-'))
        } else if line.starts_with(". ") || line.starts_with(".. ") {
            list_item(true, line.trim_start_matches('.'))
        } else {
            BlockKind::Paragraph {
                text: line.to_string(),
            }
        };
        ir.push(kind, Locator::default());
    }

    ir
}

/// Überschrift `= ` bis `====== `.
fn heading(line: &str) -> Option<(u8, &str)> {
    let title = line.trim_start_matches('=');
    let Ok(level) = u8::try_from(line.len().saturating_sub(title.len())) else {
        return None;
    };
    (1..=6).contains(&level).then(|| (level, title.trim()))
}

fn list_item(ordered: bool, text: &str) -> BlockKind {
    BlockKind::ListItem {
        depth: 0,
        ordered,
        text: text.trim().to_string(),
    }
}

/// Zeilen bis zum schließenden `|===`. Eine Zeile ohne `|` setzt die letzte Zelle fort.
fn parse_table_rows(lines: &mut std::str::Lines<'_>) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in lines.map(str::trim).take_while(|&l| l != "|===") {
        if line.starts_with('|') {
            let cells: Vec<String> = line.split('|').skip(1).map(|c| c.trim().into()).collect();
            if !cells.is_empty() {
                rows.push(cells);
            }
        } else if !line.is_empty() {
            match rows.last_mut().and_then(|row| row.last_mut()) {
                Some(cell) => {
                    cell.push(' ');
                    cell.push_str(line);
                }
                None => rows.push(vec![line.to_string()]),
            }
        }
    }
    rows
}

fn strip_admonition(line: &str) -> Option<&str> {
    for prefix in &["NOTE:", "WARNING:", "TIP:", "IMPORTANT:", "CAUTION:"] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Some(rest.trim());
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_asciidoc() {
        let adoc = "= Document Title\n\n== Section 1\n\nNOTE: Important notice.\n\n[source,rust]\n----\nfn main() {}\n----\n";
        let ir = parse_asciidoc(adoc);

        assert_eq!(ir.meta.title.as_deref(), Some("Document Title"));
        assert!(ir
            .blocks
            .iter()
            .any(|b| matches!(b.kind, BlockKind::Quote { .. })));
        assert!(ir.blocks.iter().any(|b| matches!(b.kind, BlockKind::Code { ref lang, .. } if lang.as_deref() == Some("rust"))));
    }
}
