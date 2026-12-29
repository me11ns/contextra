//! Byte-Scan des Datenverzeichnisses für [`super::purge::ErasureMarks`]: Markensuche,
//! Vergleichsform und Öffnen gesperrter Leerdateien.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use contextra_types::{ContextraError, Result};

use super::purge::{MARK_MAX, MARK_MIN, SCAN_BLOCK_BYTES};

/// Öffnet eine Datei des Datenverzeichnisses für einen Bytescan. `Ok(None)`: eine laut
/// Metadaten leere reguläre Datei; sie hat keine Bytes und wird nicht geöffnet (`B-769`).
///
/// Die Regel hängt nicht am Namen. Die Sperrdateien `.dirlock` und `LOCK` sind leer; Windows
/// sperrt sie verbindlich, solange die Datenbank offen ist, Lesen ergäbe `os error 33`.
/// Hat eine Datei Inhalt, wird sie gelesen, und scheitert das, scheitert der Scan.
///
/// # Errors
/// I/O-Fehler der Metadatenabfrage oder des Öffnens.
pub fn open_for_scan(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    let meta = std::fs::metadata(path)?;
    if meta.is_file() && meta.len() == 0 {
        return Ok(None);
    }
    std::fs::File::open(path).map(Some)
}

/// Suchindex eines Plattenscans.
///
/// Je Position entscheidet ein Mengenzugriff je vorkommender Markenlänge. Ein Vergleich Marke
/// für Marke wüchse mit Bytes × Marken und hielte die Löschprüfung bei einigen tausend
/// ähnlichen Texten praktisch an.
pub(super) struct Needles<'a> {
    /// Mögliche erste Bytes: überspringt den Großteil der Daten ohne Baumsuche.
    first: [bool; 256],
    /// Längen der langen Marken nach ihren ersten [`MARK_MIN`] Bytes.
    long_lengths: BTreeMap<&'a [u8], BTreeSet<usize>>,
    long: &'a BTreeSet<Vec<u8>>,
    short_lengths: BTreeSet<usize>,
    short: &'a BTreeSet<Vec<u8>>,
}

impl<'a> Needles<'a> {
    pub(super) fn new(long: &'a BTreeSet<Vec<u8>>, short: &'a BTreeSet<Vec<u8>>) -> Self {
        let mut long_lengths: BTreeMap<&[u8], BTreeSet<usize>> = BTreeMap::new();
        for mark in long {
            if let Some(head) = mark.get(..MARK_MIN) {
                long_lengths.entry(head).or_default().insert(mark.len());
            }
        }
        let mut first = [false; 256];
        for byte in long.iter().chain(short).filter_map(|mark| mark.first()) {
            if let Some(slot) = first.get_mut(usize::from(*byte)) {
                *slot = true;
            }
        }
        Self {
            first,
            long_lengths,
            long,
            short_lengths: short.iter().map(Vec::len).collect(),
            short,
        }
    }

    pub(super) fn can_start(&self, byte: u8) -> bool {
        self.first.get(usize::from(byte)).copied().unwrap_or(true)
    }

    /// Sammelt die Marken, die irgendwo in `text` stehen.
    pub(super) fn collect(&self, text: &[u8], hits: &mut BTreeSet<&'a Vec<u8>>) {
        let text = folded(text);
        for (start, byte) in text.iter().enumerate() {
            if self.can_start(*byte) {
                if let Some(rest) = text.get(start..) {
                    hits.extend(self.matches(rest));
                }
            }
        }
    }

    /// Alle Marken, mit denen `rest` beginnt.
    pub(super) fn matches<'n>(&'n self, rest: &'n [u8]) -> impl Iterator<Item = &'a Vec<u8>> + 'n {
        let long = rest
            .get(..MARK_MIN)
            .and_then(|head| self.long_lengths.get(head))
            .into_iter()
            .flatten()
            .filter_map(|&len| rest.get(..len).and_then(|key| self.long.get(key)));
        let short = self
            .short_lengths
            .iter()
            .filter_map(|&len| rest.get(..len).and_then(|key| self.short.get(key)));
        long.chain(short)
    }
}

/// Zwischenstand eines Plattenscans.
#[derive(Default)]
pub(super) struct DiskScan<'a> {
    pub(super) files: usize,
    pub(super) bytes: u64,
    pub(super) occurrences: usize,
    pub(super) found: BTreeSet<&'a Vec<u8>>,
    pub(super) unreadable: Vec<PathBuf>,
    /// Erster Lesefehler, für den strengen [`ErasureMarks::scan_dir`].
    pub(super) error: Option<ContextraError>,
}

impl<'a> DiskScan<'a> {
    pub(super) fn file(
        &mut self,
        mut file: std::fs::File,
        needles: &Needles<'a>,
        enough: usize,
    ) -> Result<()> {
        let mut buffer = Vec::with_capacity(SCAN_BLOCK_BYTES + MARK_MAX);
        self.files = self.files.saturating_add(1);
        loop {
            let read = (&mut file)
                .take(SCAN_BLOCK_BYTES as u64)
                .read_to_end(&mut buffer)?;
            self.bytes = self.bytes.saturating_add(read as u64);
            // Idempotent, der übernommene Rest des vorigen Blocks bleibt unverändert.
            fold(&mut buffer);
            let last = read == 0;
            let end = if last {
                buffer.len()
            } else {
                buffer.len().saturating_sub(MARK_MAX - 1)
            };
            let starts = buffer.iter().take(end).enumerate();
            for (start, _) in starts.filter(|(_, byte)| needles.can_start(**byte)) {
                let Some(rest) = buffer.get(start..) else {
                    break;
                };
                for needle in needles.matches(rest) {
                    self.occurrences = self.occurrences.saturating_add(1);
                    self.found.insert(needle);
                }
            }
            if last || self.found.len() >= enough {
                return Ok(());
            }
            buffer.drain(..end);
        }
    }
}

/// Vergleichsform für Marken und Dateiinhalt: ASCII klein, dazu die großen Latin-1-Buchstaben
/// in UTF-8 (`Ä`, `Ö`, `Ü`), damit eine kleingeschriebene Kopie als Rest zählt (`B-760`).
pub(super) fn fold(bytes: &mut [u8]) {
    let mut lead = false;
    for byte in bytes {
        if lead && (0x80..=0x9E).contains(byte) && *byte != 0x97 {
            *byte = byte.saturating_add(0x20);
        }
        lead = *byte == 0xC3;
        byte.make_ascii_lowercase();
    }
}

pub(super) fn folded(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    fold(&mut out);
    out
}

/// Fenster aus Anfang, Mitte und Ende: Auch ein Teilrest wird erkannt (`B-760`).
pub(super) fn windows(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let last = bytes.len().saturating_sub(MARK_MAX);
    [0, last / 2, last]
        .into_iter()
        .filter_map(move |start| bytes.get(start..bytes.len().min(start + MARK_MAX)))
}
