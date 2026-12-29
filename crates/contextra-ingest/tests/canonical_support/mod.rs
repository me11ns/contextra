//! Kanonischer Text einer `DocumentIr` für Zusicherungen über ganze Dokumente. Das Produkt
//! schneidet Abschnitte (`sections`) und braucht diese Darstellung nicht.
#![allow(dead_code, clippy::panic)] // Nicht jede Testdatei liest die Block-Spans.

use contextra_ingest::canonical::{render_message, sanitize_text};
use contextra_ingest::ir::{BlockKind, Boundary, DocumentIr, NoteKind};
use std::ops::Range;

pub(crate) struct CanonicalText {
    pub(crate) text: String,
    pub(crate) block_spans: Vec<Range<usize>>,
}

/// Blöcke durch "\n\n" getrennt; der Trenner gehört zu keinem Block-Span.
pub(crate) fn canonical(ir: &DocumentIr) -> CanonicalText {
    let mut text = String::new();
    let mut block_spans = Vec::with_capacity(ir.blocks.len());
    for (i, block) in ir.blocks.iter().enumerate() {
        if i > 0 {
            text.push_str("\n\n");
        }
        let start = text.len();
        render_block(&block.kind, &mut text);
        block_spans.push(start..text.len());
    }
    CanonicalText { text, block_spans }
}

fn clean(text: &str) -> String {
    sanitize_text(text).0
}

fn render_block(kind: &BlockKind, out: &mut String) {
    match kind {
        BlockKind::Heading { level, text } => {
            let clean_text = clean(text);
            let hashes = "#".repeat((*level as usize).clamp(1, 6));
            out.push_str(&hashes);
            out.push(' ');
            out.push_str(&clean_text);
        }
        BlockKind::Paragraph { text } => {
            let clean_text = clean(text);
            out.push_str(&clean_text);
        }
        BlockKind::ListItem {
            depth,
            ordered,
            text,
        } => {
            let clean_text = clean(text);
            let indent = "  ".repeat(*depth as usize);
            let prefix = if *ordered { "1. " } else { "- " };
            out.push_str(&indent);
            out.push_str(prefix);
            out.push_str(&clean_text);
        }
        BlockKind::Table(table) => {
            if let Some(ref cap) = table.caption {
                let clean_cap = clean(cap);
                out.push_str("Table: ");
                out.push_str(&clean_cap);
                out.push('\n');
            }
            if table.rows.is_empty() {
                return;
            }
            // GFM-Pipetabelle
            for (row_idx, row) in table.rows.iter().enumerate() {
                out.push('|');
                for cell in row {
                    out.push(' ');
                    let clean_cell = clean(cell);
                    let escaped = clean_cell.replace('|', "\\|").replace('\n', " ");
                    out.push_str(&escaped);
                    out.push_str(" |");
                }
                out.push('\n');

                // Nach Kopfzeile Trennzeile einfügen
                if row_idx == 0 {
                    out.push('|');
                    for _ in row {
                        out.push_str("---|");
                    }
                    out.push('\n');
                }
            }
            // Letzten Zeilenumbruch entfernen falls vorhanden
            if out.ends_with('\n') {
                out.pop();
            }
        }
        BlockKind::Code { lang, text } => {
            let clean_text = clean(text);
            out.push_str("```");
            if let Some(l) = lang {
                out.push_str(l.trim());
            }
            out.push('\n');
            out.push_str(&clean_text);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("```");
        }
        BlockKind::Quote { text } => {
            let clean_text = clean(text);
            for line in clean_text.lines() {
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
            if out.ends_with('\n') {
                out.pop();
            }
        }
        BlockKind::Caption { text } => {
            let clean_text = clean(text);
            out.push_str(&clean_text);
        }
        BlockKind::Note { kind, text } => {
            let clean_text = clean(text);
            let tag = match kind {
                NoteKind::Footnote => "footnote",
                NoteKind::Endnote => "endnote",
                NoteKind::Comment => "comment",
                NoteKind::SpeakerNotes => "speaker_notes",
                NoteKind::Header => "header",
                NoteKind::Footer => "footer",
                other => panic!("unbekannte Notiz: {other:?}"),
            };
            out.push('[');
            out.push_str(tag);
            out.push_str("] ");
            out.push_str(&clean_text);
        }
        BlockKind::Boundary(boundary) => match boundary {
            Boundary::Page { number } => {
                out.push_str(&format!("[page {}]", number));
            }
            Boundary::Slide { number, title } => {
                if let Some(t) = title {
                    let clean_title = clean(t);
                    out.push_str(&format!("[slide {}: {}]", number, clean_title));
                } else {
                    out.push_str(&format!("[slide {}]", number));
                }
            }
            Boundary::Sheet { name, .. } => {
                let clean_name = clean(name);
                out.push_str(&format!("[sheet {}]", clean_name));
            }
            Boundary::Section { title } => {
                if let Some(t) = title {
                    let clean_title = clean(t);
                    out.push_str(&format!("[section {}]", clean_title));
                }
            }
            Boundary::Attachment { name, .. } => {
                let clean_name = clean(name);
                out.push_str(&format!("[attachment {}]", clean_name));
            }
            other => panic!("unbekannte Grenze: {other:?}"),
        },
        BlockKind::Record { path, value } => {
            let clean_path = clean(path);
            let clean_val = clean(value);
            out.push_str(&clean_path);
            out.push_str(": ");
            out.push_str(&clean_val);
        }
        BlockKind::Message(msg) => out.push_str(&render_message(msg)),
        BlockKind::Raw { text } => {
            // Raw = verbatim durchgereichter Text: kanonischer Text == Originaltext.
            out.push_str(text);
        }
        other => panic!("unbekannter Block: {other:?}"),
    }
}
