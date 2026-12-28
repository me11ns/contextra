//! Einheitliches Batch-WAL-Format `MFW5` Version 2 (`SPEC §6.3`, `I-1`, `I-WAL-1`, `I-9`..`I-14`, `D-81`, `D-92`, `D-96`).
//!
//! Datei-Header (24 B):
//! `"MFW5" | ver:u8 (2) | flags:u8 | rsv:u16le (0) | first_seq:u64le | hdr_crc:u32le | seg_id:u32le`
//!
//! Frame-Kopf (20 B, auch bei Verschlüsselung im Klartext):
//! `sync:u32le (0xC7F5_A5C7) | len:u32le | durable_to:u64le | head_crc:u32le`
//! mit `head_crc` über die 16 Byte davor, `seg_id` und Frame-Offset.
//!
//! Danach unverschlüsselt (`flags & 0x01 == 0`):
//! `crc32:u32le | payload[len] | end:u32le (!len)`
//!
//! oder verschlüsselt (`flags & 0x01 == 1`):
//! `nonce[12] | ct[len] | tag[16] | end:u32le (!len)`
//! mit `nonce = boot_random[8] || frame_counter_u32le[4]` (`I-13`) und
//! `aad = seg_id:u32le || frame_offset:u64le || prev_tag:[u8; 16] || durable_to:u64le`.
//!
//! # Bestätigte Grenze (`B-551`)
//!
//! Ein Gruppencommit ist ein `write` und ein `fsync`. Fällt der Strom dazwischen, überlebt eine
//! beliebige Teilmenge der Sektoren, und ein gültiger Frame kann hinter einem abgerissenen
//! stehen. `durable_to` ist das Ende des letzten Frames, den ein `fsync` vor diesem
//! Schreibvorgang bestätigt hat; die Füllung bis zur nächsten Seite zählt zur neuen Gruppe. Im
//! ersten Schreibvorgang eines Segments ist es 0, denn der Datei-Header gehört dazu.
//!
//! Steht an einer Stelle kein gültiger Frame, gilt:
//!
//! | Befund | Folge |
//! | --- | --- |
//! | Ein späterer Frame-Kopf nennt eine Grenze dahinter, das Segment ist versiegelt oder das `MANIFEST` bezeugt die Stelle ([`SegmentFacts`]) | bestätigte Daten beschädigt: `WalCorruption`, nichts wird verändert |
//! | Nur der Anfang eines Frames, dahinter nichts | abgebrochener Schreibvorgang: kürzen und zählen (`D-183`) |
//! | Alles andere | letzte, womöglich bestätigte Gruppe: [`WalTailPolicy`] |
//!
//! **Grenzen:** Schaden an der letzten bestätigten Gruppe ist nicht von einem abgerissenen
//! Schreibvorgang zu unterscheiden. Fehlt ihr Ende oder steht dort nur noch Null, sieht sie aus
//! wie nie fertig geschrieben und wird gekürzt und gezählt. Beides erkennt nur ein Zeuge

mod decode;
mod encode;
mod frame;
mod reader;
mod repair;

pub use decode::decode_batch_payload;
#[cfg(feature = "test-hooks")]
pub use decode::fuzz_inspect_frame_slice;
pub use encode::{encode_batch_payload, encode_frame};
pub use frame::{build_frame_nonce, FrameSite, Mfw5Header};
pub use reader::{replay_segment_streaming, scan_segment_readonly, Mfw5SegmentReader};
pub use repair::{inspect_wal_dir, list_mfw5_segments, repair_wal};

#[cfg(test)]
use crate::io_seam::RewriteTarget;
#[cfg(test)]
use bytes::Bytes;
#[cfg(test)]
use contextra_ports::{DurableBatch, WalOp};
#[cfg(test)]
use contextra_types::{
    CatalogColId, ChunkSlot, ContextraError, DocKey, DurabilityMode, GenerationId, TenantId,
};
#[cfg(test)]
use decode::{inspect_frame_slice, FrameCheck};
#[cfg(test)]
use frame::FRAME_HEAD_LEN;
pub(crate) use repair::{
    discard_unstarted_segment, reject_other_wal_versions, unsealed_segment, unstarted_segment,
    SegmentFacts, UnstartedSegment,
};
#[cfg(test)]
use repair::{repair_wal_dir, replay_wal_dir};
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::sync::Arc;

use contextra_crypto::KeyManager;
use contextra_types::{CommitSeq, Result};
use std::path::PathBuf;

/// 4-Byte-Dateikopf für `MFW5`.
pub const MFW5_MAGIC: &[u8; 4] = b"MFW5";
/// Aktuelle Header-Version innerhalb `MFW5`.
pub const MFW5_FORMAT_VERSION: u8 = 2;
/// Flag für AES-256-GCM-SIV-verkettete Frames (`SPEC §6.3`).
pub const MFW5_FLAG_ENCRYPTED: u8 = 0x01;
/// Flag für HKDF-abgeleiteten Domänenschlüssel (`Domain::Wal`, `B-304`, `D-229`).
/// Nur zusammen mit [`MFW5_FLAG_ENCRYPTED`] gültig (`0x03`).
pub const MFW5_FLAG_DERIVED_WAL_KEY: u8 = 0x02;
/// Exakte Header-Größe in Bytes.
pub const MFW5_HEADER_LEN: usize = 24;
/// Frame-Sync-Marker (`SPEC §6.3`).
pub const MFW5_FRAME_SYNC: u32 = 0xC7F5_A5C7;
/// Im Modus `Synced` beginnt jeder Schreibvorgang auf einer Vielfachen davon (`INV-LOG-1`):
/// Ein `fdatasync` schreibt so keine Seite mit bestätigten Frames neu (`B-584`).
pub(crate) const MFW5_WRITE_ALIGN: u64 = 4096;
/// Maximale Nutzlastgröße je `MFW5`-Frame (64 MiB; begrenzt Streaming-Puffer `I-9`).
pub const MAX_MFW5_PAYLOAD_LEN: usize = crate::limits::MAX_FRAME_PAYLOAD;
/// Größe des Streaming-Lesepuffers (`I-9`: 1 MiB).
pub const STREAM_READ_CHUNK_BYTES: usize = 1024 * 1024;
/// Schwelle für sofortigen Single-Thread-WAL-Replay ohne Batch-Pipeline (`B-547`, `D-208`).
pub const INSTANT_REPLAY_FRAME_LIMIT: u64 = 2_000;
/// Zielgröße eines Replay-Stapels für parallele Vorbereitung bei sequenziellem Apply (`B-547`).
pub const REPLAY_BATCH_FRAMES: usize = 256;
/// Byte-Obergrenze eines Replay-Stapels (`B-523`): verhindert, dass große Werte
/// (z. B. 256 × 256 KiB = 64 MiB) die RSS-Schranke beim Replay sprengen.
pub const REPLAY_BATCH_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Profilabhängige Obergrenze für noch nicht geflushte Commit-Bytes (`B-547`, `B-584`).
///
/// Die Wiederanlaufzeit wächst mit den nachzuspielenden Bytes, nicht mit der Zahl der Frames:
/// Eine Frame-Grenze zählte bei Einzel-Commits 16-mal so früh wie bei Gruppen zu 16.
pub const fn wal_checkpoint_max_bytes(profile: contextra_types::DeploymentProfile) -> u64 {
    const MIB: u64 = 1024 * 1024;
    match profile {
        contextra_types::DeploymentProfile::Micro => 8 * MIB,
        contextra_types::DeploymentProfile::Edge => 16 * MIB,
        contextra_types::DeploymentProfile::Standard
        | contextra_types::DeploymentProfile::Regulated => 32 * MIB,
    }
}

/// Politik für ein mehrdeutiges WAL-Ende (`D-81`, `D-91`, `D-96`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WalTailPolicy {
    /// Rohbytes nach `wal.quarantine/<seg>-<off>.bin` retten, kürzen und in `OpenReport.wal_tail_loss` ausweisen.
    /// Ein schon belegter Name erhält eine laufende Nummer.
    #[default]
    Quarantine,
    /// Fail-stop mit `ContextraError::WalTailAmbiguous` ohne Dateiänderung.
    Fail,
}

/// Verlustbericht über ein abgeschnittenes `Ambiguous`-WAL-Ende (`D-81`, `D-96`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalTailLossReport {
    /// Betroffene Segment-ID.
    pub segment: u32,
    /// Byte-Offset, ab dem das Segmentende verworfen wurde.
    pub offset: u64,
    /// Anzahl gesicherter Rohbytes.
    pub bytes: usize,
    /// Pfad zur gesicherten Quarantäne-Datei unter `wal.quarantine/`.
    pub quarantine_path: PathBuf,
}

/// Strukturierter Öffnungs- und WAL-Recovery-Bericht (`SPEC §6.3`, `D-81`, `D-96`, `I-10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenReport {
    /// Gesetzter Hinweis bei abgeschnittenem `Ambiguous`-WAL-Ende unter `WalTailPolicy::Quarantine`.
    pub wal_tail_loss: Option<WalTailLossReport>,
    /// Verworfene WAL-Enden (`I-10`): abgerissene ebenso wie die in `wal_tail_loss` gemeldeten.
    pub wal_torn_tail_total: u64,
    /// `true`, wenn im `Buffered`-Modus ein Verlust festgestellt wurde.
    pub recovered_with_loss: bool,
    /// Anzahl beim Start erfolgreich eingespielter `MFW5`-Frames.
    pub frames_replayed: u64,
    /// Nach Recovery erreichte sichtbare `CommitSeq`.
    pub visible_seq: CommitSeq,
    /// Anzahl beim Start gelesener `CSG2`-Segmente (WPS-03); 0 ohne Restore.
    pub segments_loaded: u64,
    /// Beim Start entfernte verwaiste abgeleitete Dateien (WPS-05, §3.1).
    pub orphan_derived_deleted: u64,
    /// Beim Start entfernte WAL-Segmente unter dem Checkpoint (Rest eines Absturzes zwischen
    /// Manifest und Unlink, `I-STO-7`).
    pub stale_wal_deleted: u64,
    /// Dateien in `quarantine/` und `wal.quarantine/` beim Start. Sie bleiben liegen und
    /// blockieren `Sealed` bis zum Fristablauf (`D-91`).
    pub quarantine_files: u64,
    /// Aufräumschritte beim Öffnen, die fehlschlugen (`B-41a`, `D-182`). Das Öffnen bleibt
    /// erfolgreich; die Dateien bleiben liegen und werden beim nächsten Öffnen erneut versucht.
    pub cleanup_failed_total: u64,
    /// `sync_dir`-Fehler beim Aufräumen veralteter WAL-Segmente (`B-55c`).
    pub sync_dir_failed_total: u64,
    /// Anzahl gelieferter Replay-Stapel (`B-547`).
    pub batches_replayed: u64,
    /// Reine Dekodierzeit beim WAL-Replay in Nanosekunden (`B-547`).
    pub decode_elapsed_ns: u64,
    /// Beim Öffnen übersprungene fehlende oder defekte abgeleitete `CSG2`-Segmente (S-01, Fail-soft).
    pub derived_segments_degraded_total: u64,
    /// Beim Öffnen konservativ nach `orphan/` verschobene unbekannte abgeleitete Dateien (S-01).
    pub orphan_derived_quarantined: u64,
    /// Anzahl `ReplacedSyncOpen`-Fehler beim Öffnen (`B-55c`).
    pub replaced_sync_open_total: u64,
    /// Beim Öffnen nach dem WAL-Replay eingesammelte verwaiste Dokument-DEKs (`D-229` §3).
    pub orphan_deks_collected: u64,
}

impl Default for OpenReport {
    fn default() -> Self {
        Self {
            wal_tail_loss: None,
            wal_torn_tail_total: 0,
            recovered_with_loss: false,
            frames_replayed: 0,
            visible_seq: CommitSeq::ZERO,
            segments_loaded: 0,
            orphan_derived_deleted: 0,
            stale_wal_deleted: 0,
            quarantine_files: 0,
            cleanup_failed_total: 0,
            sync_dir_failed_total: 0,
            batches_replayed: 0,
            decode_elapsed_ns: 0,
            derived_segments_degraded_total: 0,
            orphan_derived_quarantined: 0,
            replaced_sync_open_total: 0,
            orphan_deks_collected: 0,
        }
    }
}

/// Checkpoint-Anker vor dem Löschen versiegelter WAL-Segmente (`I-12`, `D-81`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalCheckpoint {
    /// Kleinste noch nötige WAL-Segment-ID beim Replay.
    pub min_replay_seg_id: u32,
    /// Start-Byte-Offset im ersten zu replienden Segment (`>= MFW5_HEADER_LEN` oder `0`).
    pub min_replay_offset: u64,
    /// AEAD-Anker-Tag (`[0u8; 16]` im Klartext) vor bzw. bis zu diesem Schnitt.
    pub anchor_tag: [u8; 16],
    /// Höchste persistierte Commit-Sequenz der versiegelten Segmente (`retired_hwm_seq`).
    pub retired_hwm_seq: CommitSeq,
}

/// Leitet den WAL-Domänenschlüssel (`Domain::Wal`) aus dem Store-DEK ab (`B-304`, `D-229`).
pub fn derive_wal_key(km: &KeyManager) -> Result<KeyManager> {
    Ok(km.domain_key(contextra_crypto::Domain::Wal)?)
}

/// Ergebnis eines Streaming-Replays über eine `MFW5`-Segmentdatei (`D-81`, `D-96`).
#[derive(Debug, Clone, Default)]
pub struct Mfw5ReplayReport {
    pub frames_replayed: u64,
    pub last_seq: Option<CommitSeq>,
    pub valid_end_offset: u64,
    pub last_tag: [u8; 16],
    pub wal_torn_tail_total: u64,
    pub wal_tail_loss: Option<WalTailLossReport>,
    pub recovered_with_loss: bool,
    /// Reine Dekodier- und Prüfzeit der Frames in Nanosekunden (`B-547`, reine Messung).
    pub decode_elapsed_ns: u64,
}

impl Mfw5ReplayReport {
    /// Anzahl der Replay-Stapel zu je `REPLAY_BATCH_FRAMES` Frames (aufgerundet, `B-547`).
    pub fn batches_replayed(&self) -> u64 {
        self.frames_replayed.div_ceil(REPLAY_BATCH_FRAMES as u64)
    }
}

/// Diagnose-Ergebnis für ein einzelnes `MFW5`-WAL-Segment (`F1.4`, `wal inspect`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalSegmentInspection {
    /// Segment-ID aus dem Dateinamen bzw. Header.
    pub seg_id: u32,
    /// Pfad zur Segmentdatei.
    pub path: PathBuf,
    /// Ob das Segment AEAD-verschlüsselt ist.
    pub encrypted: bool,
    /// Anzahl vollständig gültiger Frames im Segment.
    pub frames_ok: u64,
    /// Ob ein abgerissener oder ambiger Tail erkannt wurde.
    pub tail_issue: bool,
    /// Diagnosemeldung, falls ein Fehler (z. B. Korruption oder Legacy-Format) vorliegt.
    pub error: Option<String>,
}

#[cfg(test)]
mod damage_tests;
#[cfg(test)]
mod tests;
