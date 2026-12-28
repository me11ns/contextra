//! # SSTable Streaming-Iteratoren (Ring 1)
//!
//! Erlaubt das Streamen grosser Datenbereiche aus SSTables mit minimalem
//! Speicher-Footprint.

use super::cursor::SstableCursor;
use super::reader::SstableReader;
use bytes::Bytes;
use contextra_types::Result;
use std::sync::Arc;

pub struct SstableStream {
    pub(super) cursor: SstableCursor<Arc<SstableReader>>,
}

impl SstableStream {
    /// Synchroner Vorlauf zum nächsten Eintrag ohne Tokio-Runtime (`B-541`).
    pub(crate) fn next_sync(&mut self) -> Result<Option<(Bytes, Bytes, u64, u64)>> {
        // Der Schlüssel wird kopiert: Verbraucher behalten ihn über den Block hinaus.
        // `decode_entry` hat beide Bereiche gegen die Blocklänge geprüft.
        self.cursor.next_with(|block, entry| {
            let key = block
                .get(entry.key)
                .map_or_else(Bytes::new, Bytes::copy_from_slice);
            (key, block.slice(entry.value), entry.seq, entry.tx)
        })
    }

    /// Synchroner Vorlauf für Compaction (`B-541`).
    pub(crate) fn next_entry_sync(&mut self) -> Result<Option<(Bytes, Bytes, u64, u64)>> {
        self.next_sync()
    }

    #[allow(clippy::unused_async)] // D-194 Schritt 1: dünner Delegat bis Aufrufer auf next_sync umgestellt sind
    pub async fn next(&mut self) -> Result<Option<(Bytes, Bytes, u64, u64)>> {
        self.next_sync()
    }

    /// Optimized for compaction: avoids copying if possible.
    #[allow(clippy::unused_async)] // D-194 Schritt 1: dünner Delegat bis Aufrufer auf next_entry_sync umgestellt sind
    pub async fn next_entry(&mut self) -> Result<Option<(Bytes, Bytes, u64, u64)>> {
        self.next_entry_sync()
    }
}
