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
// ZWECK: Text-Bereinigung (Sanitization) und Nachrichtenkopf als Text (WP M2).
// INVARIANTEN: Zero-Panic, deterministisch.
// STAND: TS:2026-10-31T00:00:00Z

use crate::ir::MessageHeader;

/// Entfernt NUL und C0-Steuerzeichen (außer \t und \n), U+FEFF (BOM),
/// Unicode-Tag-Zeichen U+E0000..U+E007F und Bidi-Overrides U+202A..U+202E / U+2066..U+2069.
/// Normalisiert \r\n und \r zu \n. Behält ZWJ/ZWNJ.
/// Liefert gereinigten String und die Anzahl entfernter/normalisierter Zeichen.
pub fn sanitize_text(input: &str) -> (String, u32) {
    let mut clean = String::with_capacity(input.len());
    let mut sanitizations = 0u32;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            // Zeilenumbruch-Normalisierung \r\n oder \r -> \n
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next(); // \n überspringen
                }
                clean.push('\n');
                sanitizations += 1;
            }
            // Erlaubte Steuerzeichen \n und \t
            '\n' | '\t' => {
                clean.push(c);
            }
            // BOM (U+FEFF)
            '\u{FEFF}' => {
                sanitizations += 1;
            }
            // Unicode Tag-Zeichen U+E0000..U+E007F
            '\u{E0000}'..='\u{E007F}' => {
                sanitizations += 1;
            }
            // Bidi-Overrides U+202A..U+202E und U+2066..U+2069
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {
                sanitizations += 1;
            }
            // C0-Steuerzeichen NUL..US (0x00..0x1F) ohne \t (0x09) und \n (0x0A)
            '\u{0000}'..='\u{0008}' | '\u{000B}'..='\u{001F}' | '\u{007F}' => {
                sanitizations += 1;
            }
            // Alle anderen Zeichen (inkl. ZWJ U+200D / ZWNJ U+200C)
            _ => {
                clean.push(c);
            }
        }
    }

    (clean, sanitizations)
}

/// Kopfzeilen einer Nachricht, für kanonischen Text und Abschnitte gleich.
pub fn render_message(msg: &MessageHeader) -> String {
    let mut fields = Vec::new();
    if !msg.from.is_empty() {
        fields.push(format!("From: {}", msg.from.join(", ")));
    }
    if !msg.to.is_empty() {
        fields.push(format!("To: {}", msg.to.join(", ")));
    }
    if !msg.cc.is_empty() {
        fields.push(format!("Cc: {}", msg.cc.join(", ")));
    }
    if let Some(ref d) = msg.date {
        fields.push(format!("Date: {}", d));
    }
    if let Some(ref s) = msg.subject {
        fields.push(format!("Subject: {}", s));
    }
    sanitize_text(&fields.join("\n")).0
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic
    )]
    use super::*;

    #[test]
    fn test_sanitize_text() {
        let input = "Hello\r\nWorld\r\u{FEFF}Test\u{0000}\tDone";
        let (clean, count) = sanitize_text(input);
        assert_eq!(clean, "Hello\nWorld\nTest\tDone");
        assert_eq!(count, 4);
    }
}
