//! Tail-Scan, Quarantäne, Segment-Auflistung und Reparatur für `MFW5`.

use super::frame::{FrameHead, Mfw5Header, FRAME_HEAD_LEN};
use super::reader::{scan_frames, Mfw5SegmentReader};
use super::{
    Mfw5ReplayReport, OpenReport, WalSegmentInspection, WalTailLossReport, WalTailPolicy,
    MFW5_FORMAT_VERSION, MFW5_FRAME_SYNC, MFW5_HEADER_LEN, MFW5_MAGIC, MFW5_WRITE_ALIGN,
    STREAM_READ_CHUNK_BYTES,
};
use crate::io_seam::{parent_dir, temp_path_for, DurableRewrite, IoWriteCategory, RewriteTarget};
use contextra_crypto::KeyManager;
use contextra_ports::DurableBatch;
use contextra_types::{CommitSeq, ContextraError, DurabilityMode, Result, WalTailAmbiguousDetail};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) fn vfs_read_chunk_at(
    file: &dyn contextra_ports::VfsFile,
    offset: u64,
    buf: &mut [u8],
) -> Result<usize> {
    file.read_at(buf, offset).map_err(ContextraError::Io)
}

/// Prüft im Streaming, ob ab `read_pos` bis EOF ausschließlich Nullbytes folgen (`SPEC-HO B4`).
pub(super) fn remaining_stream_is_all_zeros(
    file: &dyn contextra_ports::VfsFile,
    read_pos: &mut u64,
    read_chunk: &mut [u8],
    eof_reached: &mut bool,
) -> Result<bool> {
    while !*eof_reached {
        let n = vfs_read_chunk_at(file, *read_pos, read_chunk)?;
        *read_pos = read_pos.saturating_add(n as u64);
        if n == 0 {
            *eof_reached = true;
            break;
        }
        if let Some(slice) = read_chunk.get(..n) {
            if slice.iter().any(|&b| b != 0) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Zustand eines letzten Segments ohne lesbaren Header, siehe [`unstarted_segment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnstartedSegment {
    /// Vollständig genullt, auch mit Länge 0 (`ST-25`) oder nach der Vorabfüllung (`B-08`).
    Blank,
    /// Abgerissener Header, dahinter nur Nullen (`D-183`).
    TornHeader,
    /// Header genullt, dahinter Reste ohne einen einzigen Frame-Kopf (`B-52`).
    HeaderLost,
}

/// Erkennt ein letztes Segment, dessen Header nie dauerhaft wurde; `None`: normal lesen.
///
/// Header und erste Frames entstehen gemeinsam und werden erst nach dem fsync bestätigt. Ist
/// hinter dem Header alles null, gab es keinen bestätigten Commit, und der Rest eines
/// abgebrochenen Header-Schreibens darf das Öffnen nicht verhindern. Als abgerissen gilt nur ein
/// Anfang von `MFW5`; fremde oder ältere Formate bleiben fail-closed.
///
/// Fehlt der Sektor mit dem Header samt dem ersten Frame-Kopf und findet sich dahinter kein
/// weiterer, ist kein Frame mehr nachweisbar. Dann gilt die [`WalTailPolicy`]. Steht noch einer
/// da, könnte er bestätigt sein, und der Store bleibt fail-closed.
/// Nur für das **letzte** Segment aussagekräftig.
pub(crate) fn unstarted_segment(
    io: &crate::io_seam::StoreIo,
    path: &Path,
    seg_id: u32,
) -> Result<Option<UnstartedSegment>> {
    let head = read_segment_header(io, path)?;
    let written = head.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let len = io.vfs().len(path)?;
    if !tail_is_all_zeros(io, path, MFW5_HEADER_LEN as u64, len)? {
        let lost = written == 0 && scan_segment_tail(io, path, seg_id)?.holds_no_frame();
        return Ok(lost.then_some(UnstartedSegment::HeaderLost));
    }
    if written == 0 {
        return Ok(Some(UnstartedSegment::Blank));
    }
    let magic_len = written.min(MFW5_MAGIC.len());
    let torn = head.get(..magic_len) == MFW5_MAGIC.get(..magic_len)
        && (written <= MFW5_MAGIC.len() || head.get(4) == Some(&MFW5_FORMAT_VERSION))
        && Mfw5Header::decode(&head).is_err();
    Ok(torn.then_some(UnstartedSegment::TornHeader))
}

/// Entfernt ein Segment nach [`unstarted_segment`] dauerhaft; der Writer legt es neu an.
///
/// Reste ohne Header könnten ein einzelner bestätigter Frame gewesen sein und folgen `policy`.
pub(crate) fn discard_unstarted_segment(
    io: &crate::io_seam::StoreIo,
    (seg_id, path): (u32, &Path),
    kind: UnstartedSegment,
    policy: WalTailPolicy,
    quarantine_dir: &Path,
) -> Result<Option<WalTailLossReport>> {
    let loss = if kind == UnstartedSegment::HeaderLost {
        if policy == WalTailPolicy::Fail {
            return Err(tail_ambiguous(seg_id, 0, "MFW5 header is missing".into()));
        }
        let end = scan_segment_tail(io, path, seg_id)?.data_end;
        let file = io
            .vfs()
            .open(path, &contextra_ports::VfsOpenOptions::read_only())?;
        Some(quarantine_tail(io, &*file, quarantine_dir, seg_id, 0..end)?)
    } else {
        None
    };
    io.vfs().remove_file(path)?;
    io.vfs().sync_dir(parent_dir(path))?;
    Ok(loss)
}

/// Kennung des Segments, dessen Ende noch unbestätigt sein kann. Jedes andere ist versiegelt.
///
/// Der Writer beginnt ein Segment erst, wenn das vorige mit `fsync` bestätigt ist. Ein leeres
/// beweist das nicht, denn es wird vorab angelegt. `unstarted` beschreibt das letzte Segment.
pub(crate) fn unsealed_segment(
    segments: &[(u32, PathBuf)],
    unstarted: Option<UnstartedSegment>,
) -> Option<u32> {
    let newest = match unstarted {
        None => segments.last(),
        Some(UnstartedSegment::Blank) => segments.iter().rev().nth(1),
        Some(UnstartedSegment::TornHeader | UnstartedSegment::HeaderLost) => None,
    };
    newest.map(|(id, _)| *id)
}

/// Prüft rein lesend, ob der Bereich `[start, end)` einer WAL-Datei ausschließlich aus Nullbytes besteht.
fn tail_is_all_zeros(
    io: &crate::io_seam::StoreIo,
    path: &Path,
    start: u64,
    end: u64,
) -> Result<bool> {
    if start >= end {
        return Ok(true);
    }
    let file = io
        .vfs()
        .open(path, &contextra_ports::VfsOpenOptions::read_only())?;
    let mut read_pos = start;
    let mut buf = vec![0u8; STREAM_READ_CHUNK_BYTES];
    let mut eof = false;
    remaining_stream_is_all_zeros(&*file, &mut read_pos, &mut buf, &mut eof)
}

pub(super) fn vfs_read_exact_at(
    file: &dyn contextra_ports::VfsFile,
    offset: u64,
    mut buf: &mut [u8],
) -> Result<()> {
    let mut pos = offset;
    while !buf.is_empty() {
        let n = file.read_at(buf, pos).map_err(ContextraError::Io)?;
        if n == 0 {
            return Err(ContextraError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "unexpected EOF reading MFW5 file",
            )));
        }
        pos = pos.saturating_add(n as u64);
        buf = buf.get_mut(n..).ok_or_else(|| {
            ContextraError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "read_at returned byte count exceeding buffer slice",
            ))
        })?;
    }
    Ok(())
}

/// Was außerhalb eines Segments über seinen Inhalt feststeht.
///
/// Der Vorgabewert behauptet nichts und passt für ein einzeln gelesenes Segment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SegmentFacts {
    /// Ein späteres Segment ist begonnen ([`unsealed_segment`]) oder das `MANIFEST` bezeugt eine
    /// Grenze darin: Jeder Frame hier ist bestätigt.
    pub(crate) sealed: bool,
    /// Alles vor diesem Offset bezeugt das `MANIFEST` (dieselbe Aussage wie `confirms_frame_at`).
    /// 0, wenn es über dieses Segment nichts sagt.
    pub(crate) confirmed_to: u64,
    /// Das Segment beginnt genau bei der erwarteten Sequenz, weil der Bestand davor bekannt ist.
    /// Sonst bliebe ein verlorenes Ende des vorigen Segments unbemerkt (`B-587`).
    pub(crate) gapless: bool,
}

/// Was ab einer Stelle ohne gültigen Frame noch in der Datei steht (`B-551`).
#[derive(Debug)]
pub(super) struct TailScan {
    start: u64,
    /// Erstes und Ende des letzten Bytes ungleich null.
    first_data: Option<u64>,
    pub(super) data_end: u64,
    /// Erster unversehrter Frame-Kopf samt Offset.
    first_head: Option<(u64, FrameHead)>,
    /// Ein Frame-Kopf nennt eine bestätigte Grenze hinter `start`. Der Scan endet dort.
    pub(super) confirmed: bool,
}

impl TailScan {
    /// Länge einer beschädigten Füllung vor der letzten Gruppe, sonst `None` (`B-589`): An der
    /// nächsten Grenze steht der erste Kopf des folgenden Schreibvorgangs und nennt `start` als
    /// bestätigt, in der Lücke stand also kein Frame. Ihr Inhalt trägt nichts, und die Gruppe
    /// dahinter kann eine Löschung tragen. Eine Frame-Marke in `gap` spricht gegen Füllung.
    pub(super) fn damaged_padding(&self, gap: &[u8]) -> Option<usize> {
        let aligned = self.start.next_multiple_of(MFW5_WRITE_ALIGN);
        let (at, head) = self.first_head?;
        let Ok(len) = usize::try_from(aligned - self.start) else {
            return None;
        };
        let sync = MFW5_FRAME_SYNC.to_le_bytes();
        let only_padding = gap.get(..len)?.windows(4).all(|w| w != sync);
        (len > 0 && at == aligned && head.durable_to == self.start && only_padding).then_some(len)
    }

    fn holds_no_frame(&self) -> bool {
        self.first_head.is_none() && !self.confirmed
    }

    /// `true`, wenn nur der Anfang eines Frames dasteht: Sein Ende ist nie null, also wurde es
    /// nie geschrieben. Das ist die Form jedes abgebrochenen Schreibvorgangs (`D-183` Nr. 2).
    ///
    /// Alles Übrige enthält Daten hinter dem Schaden und könnte bestätigt gewesen sein.
    pub(super) fn is_torn(&self, header: Mfw5Header) -> bool {
        let aligned = self.start.next_multiple_of(MFW5_WRITE_ALIGN);
        // Füllung vor dem Frame, wie in `padding_before_frame`.
        let frame_start = match self.first_data {
            Some(first) if first >= aligned => aligned,
            _ => self.start,
        };
        let expected = match self.first_head {
            Some((at, head)) if at == frame_start => head.frame_len(header),
            // Vom Kopf selbst fehlt etwas: mehr als er darf nicht dastehen.
            _ => return self.data_end <= frame_start.saturating_add(FRAME_HEAD_LEN as u64),
        };
        self.data_end < frame_start.saturating_add(expected as u64)
    }
}

/// Durchsucht das Segment ab `start` nach Frame-Köpfen und dem Ende der Daten.
pub(super) fn scan_tail(
    file: &dyn contextra_ports::VfsFile,
    seg_id: u32,
    start: u64,
) -> Result<TailScan> {
    let mut tail = TailScan {
        start,
        first_data: None,
        data_end: start,
        first_head: None,
        confirmed: false,
    };
    let mut chunk = vec![0u8; STREAM_READ_CHUNK_BYTES];
    let mut buf = Vec::new();
    // Offset von `buf[0]` in der Datei.
    let mut buf_offset = start;
    loop {
        let read_pos = buf_offset.saturating_add(buf.len() as u64);
        let n = vfs_read_chunk_at(file, read_pos, &mut chunk)?;
        let read = chunk.get(..n).unwrap_or_default();
        if let Some(last) = read.iter().rposition(|&b| b != 0) {
            tail.data_end = read_pos.saturating_add(last as u64).saturating_add(1);
        }
        if tail.first_data.is_none() {
            let first = read.iter().position(|&b| b != 0);
            tail.first_data = first.map(|i| read_pos.saturating_add(i as u64));
        }
        buf.extend_from_slice(read);

        let mut pos = 0usize;
        while let Some(rest) = buf.get(pos..).filter(|rest| rest.len() >= FRAME_HEAD_LEN) {
            let at = buf_offset.saturating_add(pos as u64);
            if let Some(head) = FrameHead::decode(rest, seg_id, at) {
                if head.durable_to > start {
                    tail.confirmed = true;
                    return Ok(tail);
                }
                tail.first_head.get_or_insert((at, head));
            }
            pos += 1;
        }
        if n == 0 {
            return Ok(tail);
        }
        // Ein Kopf kann über die Lesegrenze reichen.
        buf.drain(..pos);
        buf_offset = buf_offset.saturating_add(pos as u64);
    }
}

/// [`scan_tail`] über eine ganze Datei ohne lesbaren Header.
fn scan_segment_tail(io: &crate::io_seam::StoreIo, path: &Path, seg_id: u32) -> Result<TailScan> {
    let file = io
        .vfs()
        .open(path, &contextra_ports::VfsOpenOptions::read_only())?;
    scan_tail(&*file, seg_id, 0)
}

pub(super) fn tail_ambiguous(segment: u32, offset: u64, reason: String) -> ContextraError {
    ContextraError::WalTailAmbiguous(Box::new(WalTailAmbiguousDetail {
        segment,
        offset,
        reason: reason.into_boxed_str(),
    }))
}

/// Sichert `range` dauerhaft nach `<seg>-<off>.bin`, bevor der Aufrufer es verwirft.
pub(super) fn quarantine_tail(
    io: &crate::io_seam::StoreIo,
    file: &dyn contextra_ports::VfsFile,
    dir: &Path,
    segment: u32,
    range: std::ops::Range<u64>,
) -> Result<WalTailLossReport> {
    let offset = range.start;
    io.vfs().create_dir_all(dir)?;
    // Ohne den Namen des Verzeichnisses verlöre ein Stromausfall nach dem Kürzen die Kopie.
    io.vfs().sync_dir(parent_dir(dir))?;
    // Nach dem Kürzen kann dieselbe Stelle noch einmal verloren gehen; die ältere Kopie bleibt.
    let mut path = dir.join(format!("{segment}-{offset}.bin"));
    let mut copy = 1u32;
    while io.vfs().exists(&path)? {
        path = dir.join(format!("{segment}-{offset}.{copy}.bin"));
        copy = copy.saturating_add(1);
    }
    let target = RewriteTarget::NewFile(temp_path_for(&path));
    let mut out = DurableRewrite::begin(io, &path, target, IoWriteCategory::Wal)?;
    let mut chunk = vec![0u8; STREAM_READ_CHUNK_BYTES];
    let mut pos = offset;
    while pos < range.end {
        let left = range.end.saturating_sub(pos);
        let len = usize::try_from(left).map_or(chunk.len(), |left| left.min(chunk.len()));
        let piece = chunk
            .get_mut(..len)
            .ok_or_else(|| ContextraError::Internal("quarantine chunk out of range".into()))?;
        vfs_read_exact_at(file, pos, piece)?;
        out.push(piece)?;
        pos = pos.saturating_add(len as u64);
    }
    out.commit(0)?;
    Ok(WalTailLossReport {
        segment,
        offset,
        bytes: usize::try_from(range.end.saturating_sub(offset)).unwrap_or(usize::MAX),
        quarantine_path: path,
    })
}

/// Listet alle `MFW5`-Segmente (`wal_<seg_id>.wal`) deterministisch sortiert nach `seg_id`.
pub fn list_mfw5_segments(io: &crate::io_seam::StoreIo, dir: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let names = match io.vfs().list_dir(dir) {
        Ok(n) => n,
        Err(ContextraError::NotFound(_)) => return Ok(Vec::new()),
        Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new())
        }
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for name in names {
        if let Some(stem) = name
            .strip_prefix("wal_")
            .and_then(|s| s.strip_suffix(".wal"))
        {
            if let Ok(seg_id) = stem.parse::<u32>() {
                out.push((seg_id, dir.join(name)));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(out)
}

/// Lehnt einen Bestand mit WAL einer anderen Version rein lesend ab. Das Öffnen ruft dies auf,
/// bevor es irgendetwas verändert.
pub(crate) fn reject_other_wal_versions(io: &crate::io_seam::StoreIo, dir: &Path) -> Result<()> {
    list_mfw5_segments(io, dir)?
        .iter()
        .try_for_each(|(_, path)| match read_segment_header(io, path) {
            Ok(header) => Mfw5Header::reject_other_versions(&header),
            // `B-770`: Die Vorprüfung läuft auch ohne Sperre; ein inzwischen entferntes
            // Segment belegt kein fremdes Format.
            Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        })
}

/// Liest höchstens die ersten `MFW5_HEADER_LEN` Bytes eines Segments (kürzer bei kurzer Datei).
pub(crate) fn read_segment_header(io: &crate::io_seam::StoreIo, path: &Path) -> Result<Vec<u8>> {
    let file = io
        .vfs()
        .open(path, &contextra_ports::VfsOpenOptions::read_only())?;
    let len = usize::try_from(file.len()?.min(MFW5_HEADER_LEN as u64)).unwrap_or(0);
    let mut buf = vec![0u8; len];
    vfs_read_exact_at(&*file, 0, &mut buf)?;
    Ok(buf)
}

/// Prüft alle `MFW5`-WAL-Segmente im Verzeichnis rein lesend ohne Dateien zu verändern (`F1.4`).
pub fn inspect_wal_dir(
    io: &crate::io_seam::StoreIo,
    dir: &Path,
    key_manager: Option<&Arc<KeyManager>>,
) -> Result<Vec<WalSegmentInspection>> {
    let segments = list_mfw5_segments(io, dir)?;
    let mut results = Vec::with_capacity(segments.len());
    for (seg_id, path) in segments {
        let mut frames_ok = 0u64;
        // SB-10: nur den Header lesen; die Frames streamt `scan_segment_readonly` in 1-MiB-Stücken.
        let raw_bytes = match read_segment_header(io, &path) {
            Ok(b) => b,
            Err(err) => {
                results.push(WalSegmentInspection {
                    seg_id,
                    path,
                    encrypted: false,
                    frames_ok: 0,
                    tail_issue: true,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };
        let hdr = match Mfw5Header::decode(&raw_bytes) {
            Ok(h) => h,
            Err(err) => {
                results.push(WalSegmentInspection {
                    seg_id,
                    path,
                    encrypted: false,
                    frames_ok: 0,
                    tail_issue: true,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };
        let scan_res = scan_frames(io, &path, key_manager, [0u8; 16], |_batch| {
            frames_ok = frames_ok.saturating_add(1);
            Ok(true)
        });
        match scan_res {
            Ok((_last_tag, torn)) => {
                results.push(WalSegmentInspection {
                    seg_id: hdr.seg_id,
                    path,
                    encrypted: hdr.is_encrypted(),
                    frames_ok,
                    tail_issue: torn,
                    error: None,
                });
            }
            Err(err) => {
                results.push(WalSegmentInspection {
                    seg_id: hdr.seg_id,
                    path,
                    encrypted: hdr.is_encrypted(),
                    frames_ok,
                    tail_issue: true,
                    error: Some(err.to_string()),
                });
            }
        }
    }
    Ok(results)
}

/// Repariert alle `MFW5`-WAL-Segmente im Verzeichnis gemäß `WalTailPolicy` (`F1.4`, `wal repair`).
///
/// Abgerissene Tails (`Torn`) werden sauber gekürzt; `Ambiguous`-Tails werden je nach
/// `policy` in `quarantine_dir` gesichert (`Quarantine`) oder fail-stop abgelehnt (`Fail`).
/// Darf nur unter gehaltener Verzeichnissperre laufen (`B-39a`).
pub(crate) fn repair_wal_dir(
    env: &crate::io_seam::StoreEnv,
    dir: &Path,
    quarantine_dir: &Path,
    key_manager: Option<&Arc<KeyManager>>,
    policy: WalTailPolicy,
) -> Result<Vec<Mfw5ReplayReport>> {
    replay_wal_dir(env, dir, quarantine_dir, key_manager, policy, |_| ())
}

pub(super) fn replay_wal_dir(
    env: &crate::io_seam::StoreEnv,
    dir: &Path,
    quarantine_dir: &Path,
    key_manager: Option<&Arc<KeyManager>>,
    policy: WalTailPolicy,
    mut on_batch: impl FnMut(DurableBatch),
) -> Result<Vec<Mfw5ReplayReport>> {
    let segments = list_mfw5_segments(&env.io, dir)?;
    let mut reports = Vec::with_capacity(segments.len());
    let mut expected_seq = CommitSeq::from_wire(1);
    let mut prev_tag = [0u8; 16];
    let unstarted = match segments.last() {
        Some((id, path)) => unstarted_segment(&env.io, path, *id)?,
        None => None,
    };
    let unsealed = unsealed_segment(&segments, unstarted);
    let last_id = segments.last().map(|(id, _)| *id);
    let mut previous_id = None;
    for (seg_id, path) in &segments {
        if let Some(kind) = unstarted.filter(|_| Some(*seg_id) == last_id) {
            // Leere Segmente und Kopfreste räumt das nächste Öffnen weg.
            if kind == UnstartedSegment::HeaderLost {
                let site = (*seg_id, path.as_path());
                let wal_tail_loss =
                    discard_unstarted_segment(&env.io, site, kind, policy, quarantine_dir)?;
                reports.push(Mfw5ReplayReport {
                    wal_torn_tail_total: 1,
                    wal_tail_loss,
                    ..Default::default()
                });
            }
            continue;
        }
        let mut reader = Mfw5SegmentReader::open(
            env,
            path,
            quarantine_dir,
            key_manager,
            policy,
            DurabilityMode::Synced,
            expected_seq,
            prev_tag,
        )?
        .with_facts(SegmentFacts {
            sealed: unsealed != Some(*seg_id),
            confirmed_to: 0,
            // Wo das WAL beginnt, steht nur im `MANIFEST`. Unter dem Checkpoint liegen nach
            // einem Absturz auch einzelne Reste.
            gapless: previous_id.and_then(|id: u32| id.checked_add(1)) == Some(*seg_id),
        })?;
        previous_id = Some(*seg_id);
        while let Some(batch) = reader.next_batch()? {
            expected_seq = CommitSeq::from_wire(batch.commit_seq.as_u64().saturating_add(1));
            on_batch(batch);
        }
        let (_hdr, report) = reader.finish();
        prev_tag = report.last_tag;
        reports.push(report);
    }
    Ok(reports)
}

/// Repariert das WAL in `dir` unter exklusiver Verzeichnissperre (`B-39a`, `D-171`).
///
/// Hält die Sperre für die gesamte Dauer der Reparatur. Ist der Store bereits geöffnet,
/// scheitert der Aufruf mit [`ContextraError::AlreadyLocked`].
pub fn repair_wal(
    dir: &Path,
    key_manager: Option<&Arc<KeyManager>>,
    policy: WalTailPolicy,
) -> Result<OpenReport> {
    let _dir_lock = crate::util::StoreDirLock::try_acquire(dir, DurabilityMode::Synced)?
        .ok_or_else(|| ContextraError::AlreadyLocked {
            path: format!("{} (Sperre belegt)", dir.display()).into(),
        })?;
    let env = crate::io_seam::StoreEnv::system();
    let quarantine_dir = dir.join("wal.quarantine");
    let reports = repair_wal_dir(&env, dir, &quarantine_dir, key_manager, policy)?;
    let mut out = OpenReport::default();
    for report in reports {
        out.frames_replayed = out.frames_replayed.saturating_add(report.frames_replayed);
        out.wal_torn_tail_total = out
            .wal_torn_tail_total
            .saturating_add(report.wal_torn_tail_total);
        out.recovered_with_loss |= report.recovered_with_loss;
        if let Some(loss) = report.wal_tail_loss {
            out.wal_tail_loss = Some(loss);
        }
        if let Some(seq) = report.last_seq {
            if seq > out.visible_seq {
                out.visible_seq = seq;
            }
        }
    }
    Ok(out)
}
