//! Streaming-Reader und rein lesender Segment-Scan für `MFW5`.

use super::decode::{inspect_frame_slice, FrameCheck};
use super::frame::{padding_before_frame, FrameHead, Mfw5Header, PADDING_LOOKAHEAD};
use super::repair::{
    quarantine_tail, remaining_stream_is_all_zeros, scan_tail, tail_ambiguous, vfs_read_chunk_at,
    vfs_read_exact_at, SegmentFacts,
};
use super::{
    derive_wal_key, Mfw5ReplayReport, WalTailPolicy, MFW5_HEADER_LEN, REPLAY_BATCH_MAX_BYTES,
    STREAM_READ_CHUNK_BYTES,
};
use crate::io_seam::{DurableRewrite, RewriteTarget};
use contextra_crypto::KeyManager;
use contextra_ports::{Clock, DurableBatch};
use contextra_types::{CommitSeq, ContextraError, DurabilityMode, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Cursor-basierter Streaming-Leser für ein einzelnes `MFW5`-Segment (`O(MAX_WAL_ENTRY_SIZE)` RAM).
pub struct Mfw5SegmentReader {
    io: crate::io_seam::StoreIo,
    /// Misst nur die Dekodierzeit im Bericht, entscheidet nichts.
    clock: Arc<dyn Clock>,
    path: PathBuf,
    file: Box<dyn contextra_ports::VfsFile>,
    quarantine_dir: PathBuf,
    key_manager: Option<Arc<KeyManager>>,
    tail_policy: WalTailPolicy,
    durability_mode: DurabilityMode,
    min_expected_seq: CommitSeq,
    facts: SegmentFacts,
    header: Mfw5Header,
    report: Mfw5ReplayReport,
    buf: Vec<u8>,
    buf_pos: usize,
    read_chunk: Vec<u8>,
    offset: u64,
    read_pos: u64,
    eof_reached: bool,
    expected_seq: Option<CommitSeq>,
    finished: bool,
    /// Nullfüllung vor dem zuletzt gelieferten Frame.
    last_padding: usize,
    /// Offset und Länge einer beschädigten Füllung vor der letzten Gruppe.
    damaged_padding: Option<(u64, usize)>,
}

impl Mfw5SegmentReader {
    /// Öffnet ein `MFW5`-Segment und prüft Header sowie Verschlüsselungspflicht.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        env: &crate::io_seam::StoreEnv,
        seg_path: &Path,
        quarantine_dir: &Path,
        key_manager: Option<&Arc<KeyManager>>,
        tail_policy: WalTailPolicy,
        durability_mode: DurabilityMode,
        min_expected_seq: CommitSeq,
        initial_prev_tag: [u8; 16],
    ) -> Result<Self> {
        let opts = contextra_ports::VfsOpenOptions {
            read: true,
            write: true,
            ..Default::default()
        };
        let file = env.io.vfs().open(seg_path, &opts)?;
        let file_len = file.len()?;

        if file_len == 0 {
            return Err(ContextraError::wal_corruption(
                0,
                "empty WAL segment without MFW5 header",
            ));
        }

        let hdr_read_len =
            usize::try_from(file_len.min(MFW5_HEADER_LEN as u64)).unwrap_or(MFW5_HEADER_LEN);
        let mut hdr_buf = vec![0u8; hdr_read_len];
        vfs_read_exact_at(&*file, 0, &mut hdr_buf)?;
        let header = Mfw5Header::decode(&hdr_buf)?;

        if key_manager.is_some() && !header.is_encrypted() {
            return Err(ContextraError::UnsupportedStoreVersion {
                found: "unencrypted WAL segment with encryption enabled".into(),
            });
        }
        if key_manager.is_none() && header.is_encrypted() {
            return Err(ContextraError::Crypto(
                "encrypted MFW5 WAL segment opened without encryption key".into(),
            ));
        }

        let effective_key = match key_manager {
            Some(km) if header.uses_derived_wal_key() => Some(Arc::new(derive_wal_key(km)?)),
            Some(km) => Some(Arc::clone(km)),
            None => None,
        };

        let report = Mfw5ReplayReport {
            valid_end_offset: MFW5_HEADER_LEN as u64,
            last_tag: initial_prev_tag,
            ..Default::default()
        };

        Ok(Self {
            io: env.io.clone(),
            clock: Arc::clone(&env.clock),
            path: seg_path.to_path_buf(),
            file,
            quarantine_dir: quarantine_dir.to_path_buf(),
            key_manager: effective_key,
            tail_policy,
            durability_mode,
            min_expected_seq,
            facts: SegmentFacts::default(),
            header,
            report,
            buf: Vec::with_capacity(STREAM_READ_CHUNK_BYTES),
            buf_pos: 0,
            read_chunk: vec![0u8; STREAM_READ_CHUNK_BYTES],
            offset: MFW5_HEADER_LEN as u64,
            read_pos: MFW5_HEADER_LEN as u64,
            eof_reached: false,
            expected_seq: None,
            finished: false,
            last_padding: 0,
            damaged_padding: None,
        })
    }

    /// Ergänzt, was der Aufrufer aus den übrigen Segmenten und dem `MANIFEST` weiß.
    ///
    /// Die Lücke zum vorigen Segment zeigt schon der Header. Auf den ersten Frame zu warten
    /// genügt nicht: Fehlt das Ende des Vorgängers, scheitert er an dessen Tag und gälte als
    /// abgerissenes Ende dieses Segments.
    pub(crate) fn with_facts(mut self, facts: SegmentFacts) -> Result<Self> {
        self.facts = facts;
        if facts.gapless && self.header.first_seq != self.min_expected_seq {
            return Err(self.corruption(format!(
                "confirmed frames missing: expected seq {}, segment starts at {}",
                self.min_expected_seq.as_u64(),
                self.header.first_seq.as_u64()
            )));
        }
        Ok(self)
    }

    /// Liefert den unkonsumierten Rest des Lesepuffers (`O(1)`).
    #[inline]
    fn remaining(&self) -> &[u8] {
        self.buf.get(self.buf_pos..).unwrap_or(&[])
    }

    /// Entfernt bereits verarbeitete Bytes erst vor dem nächsten Nachladen (`O(N)` statt `O(N²)`).
    fn compact_buf(&mut self) {
        if self.buf_pos > 0 {
            if self.buf_pos >= self.buf.len() {
                self.buf.clear();
            } else {
                self.buf.drain(..self.buf_pos);
            }
            self.buf_pos = 0;
        }
    }

    /// Liefert den nächsten gültigen [`DurableBatch`] oder `None` am Segment-Ende.
    pub fn next_batch(&mut self) -> Result<Option<DurableBatch>> {
        if self.finished {
            return Ok(None);
        }

        {
            // Mindestens bis Frame-Kopf (8 B) auffüllen: ein kurzer `read` ohne EOF darf
            // nie als zerrissener Tail gelten und abgeschnitten werden.
            let mut first_fill = true;
            while !self.eof_reached
                && (self.remaining().len() < PADDING_LOOKAHEAD
                    || (first_fill && self.remaining().len() < STREAM_READ_CHUNK_BYTES))
            {
                if first_fill {
                    self.compact_buf();
                }
                first_fill = false;
                let n = vfs_read_chunk_at(&*self.file, self.read_pos, &mut self.read_chunk)?;
                self.read_pos = self.read_pos.saturating_add(n as u64);
                if n == 0 {
                    self.eof_reached = true;
                } else if let Some(slice) = self.read_chunk.get(..n) {
                    self.buf.extend_from_slice(slice);
                }
            }

            let padding = match self.damaged_padding {
                Some((at, len)) if at == self.offset => len,
                _ => padding_before_frame(self.header.seg_id, self.offset, self.remaining()),
            };
            self.last_padding = padding;
            self.offset = self.offset.saturating_add(padding as u64);
            self.buf_pos = self.buf_pos.saturating_add(padding);

            if let Some(head) = FrameHead::decode(self.remaining(), self.header.seg_id, self.offset)
            {
                let need = head.frame_len(self.header);
                while !self.eof_reached && self.remaining().len() < need {
                    self.compact_buf();
                    let n = vfs_read_chunk_at(&*self.file, self.read_pos, &mut self.read_chunk)?;
                    self.read_pos = self.read_pos.saturating_add(n as u64);
                    if n == 0 {
                        self.eof_reached = true;
                    } else if let Some(slice) = self.read_chunk.get(..n) {
                        self.buf.extend_from_slice(slice);
                    }
                }
            }

            let decode_start = self.clock.monotonic_nanos();
            let check = inspect_frame_slice(
                self.remaining(),
                self.header,
                self.offset,
                &self.report.last_tag,
                self.key_manager.as_deref(),
            );
            self.report.decode_elapsed_ns = self
                .report
                .decode_elapsed_ns
                .saturating_add(self.clock.monotonic_nanos().saturating_sub(decode_start));
            let check = if matches!(check, FrameCheck::CleanEof)
                && !self.remaining().is_empty()
                && !self.eof_reached
                && !remaining_stream_is_all_zeros(
                    &*self.file,
                    &mut self.read_pos,
                    &mut self.read_chunk,
                    &mut self.eof_reached,
                )? {
                FrameCheck::Damaged("zeroed gap in front of later data".into())
            } else {
                check
            };
            match check {
                FrameCheck::CleanEof => {
                    if self.offset < self.facts.confirmed_to {
                        return Err(self.corruption(format!(
                            "MFW5 segment ends before the confirmed offset {}",
                            self.facts.confirmed_to
                        )));
                    }
                    self.finished = true;
                    Ok(None)
                }
                FrameCheck::Valid {
                    batch,
                    frame_len,
                    tag,
                } => {
                    let expected = match self.expected_seq {
                        Some(exp) => exp,
                        None => {
                            if batch.commit_seq < self.min_expected_seq {
                                return Err(ContextraError::wal_corruption_at(
                                    self.header.seg_id,
                                    self.offset,
                                    format!(
                                        "first MFW5 seq {} < min_expected_seq {}",
                                        batch.commit_seq.as_u64(),
                                        self.min_expected_seq.as_u64()
                                    ),
                                ));
                            }
                            if batch.commit_seq != self.header.first_seq {
                                return Err(ContextraError::wal_corruption_at(
                                    self.header.seg_id,
                                    self.offset,
                                    format!(
                                        "first MFW5 frame seq {} != header.first_seq {}",
                                        batch.commit_seq.as_u64(),
                                        self.header.first_seq.as_u64()
                                    ),
                                ));
                            }
                            batch.commit_seq
                        }
                    };
                    if batch.commit_seq != expected {
                        return Err(ContextraError::wal_corruption_at(
                            self.header.seg_id,
                            self.offset,
                            format!(
                                "I-WAL-1 gap/mismatch at offset {}: expected CommitSeq({}), got {}",
                                self.offset,
                                expected.as_u64(),
                                batch.commit_seq.as_u64()
                            ),
                        ));
                    }
                    self.expected_seq = Some(batch.commit_seq.next().ok_or_else(|| {
                        ContextraError::wal_corruption_at(
                            self.header.seg_id,
                            self.offset,
                            "CommitSeq overflow during replay",
                        )
                    })?);
                    self.report.frames_replayed = self.report.frames_replayed.saturating_add(1);
                    self.report.last_seq = Some(batch.commit_seq);
                    self.report.last_tag = tag;
                    self.offset = self.offset.saturating_add(frame_len as u64);
                    self.report.valid_end_offset = self.offset;
                    self.buf_pos = self.buf_pos.saturating_add(frame_len);
                    Ok(Some(batch))
                }
                FrameCheck::Damaged(reason) => self.stop_at_damage(reason),
            }
        }
    }

    fn corruption(&self, reason: String) -> ContextraError {
        ContextraError::wal_corruption_at(self.header.seg_id, self.offset, reason)
    }

    /// Beendet das Lesen bei [`Self::offset`], wo kein gültiger Frame steht (Moduldoku).
    fn stop_at_damage(&mut self, reason: String) -> Result<Option<DurableBatch>> {
        let tail = scan_tail(&*self.file, self.header.seg_id, self.offset)?;
        if tail.confirmed || self.facts.sealed || self.offset < self.facts.confirmed_to {
            return Err(self.corruption(format!("confirmed MFW5 frame is damaged: {reason}")));
        }
        if let Some(len) = tail.damaged_padding(self.remaining()) {
            tracing::warn!(
                segment = self.header.seg_id,
                offset = self.offset,
                "beschädigte WAL-Füllung übergangen, die Gruppe dahinter bleibt"
            );
            self.damaged_padding = Some((self.offset, len));
            // Neu laden: Der Puffer kann hinter `read_pos` eine Lücke haben.
            self.buf.clear();
            self.buf_pos = 0;
            self.read_pos = self.offset;
            self.eof_reached = false;
            return self.next_batch();
        }
        // Eine übergangene Füllung gehört zu dem Ende, das jetzt fällt.
        let end = match self.damaged_padding {
            Some((at, len)) if at.saturating_add(len as u64) == self.offset => at,
            _ => self.offset,
        };
        if !tail.is_torn(self.header) {
            if self.tail_policy == WalTailPolicy::Fail {
                return Err(tail_ambiguous(self.header.seg_id, self.offset, reason));
            }
            self.report.wal_tail_loss = Some(quarantine_tail(
                &self.io,
                &*self.file,
                &self.quarantine_dir,
                self.header.seg_id,
                end..tail.data_end,
            )?);
        }
        self.file.set_len(end)?;
        self.file.sync_all()?;
        self.report.wal_torn_tail_total = self.report.wal_torn_tail_total.saturating_add(1);
        if self.durability_mode == DurabilityMode::Buffered {
            self.report.recovered_with_loss = true;
        }
        self.finished = true;
        Ok(None)
    }

    /// Liest bis zu `max_frames` aufeinanderfolgende Batches in `out` (`B-547`, `B-523`).
    ///
    /// Begrenzt den Stapel zusätzlich auf [`REPLAY_BATCH_MAX_BYTES`]. Gibt die Anzahl
    /// der gelesenen Batches zurück (`0` am Segmentende).
    pub fn next_batch_chunk(
        &mut self,
        max_frames: usize,
        out: &mut Vec<DurableBatch>,
    ) -> Result<usize> {
        self.next_batch_chunk_bounded(max_frames, REPLAY_BATCH_MAX_BYTES, out)
    }

    /// Liest bis zu `max_frames` und maximal `max_bytes` Nutzlast in `out` (`B-523`).
    ///
    /// Ein einzelner größerer Batch wird immer gelesen, damit der Replay Fortschritt macht.
    pub fn next_batch_chunk_bounded(
        &mut self,
        max_frames: usize,
        max_bytes: usize,
        out: &mut Vec<DurableBatch>,
    ) -> Result<usize> {
        out.clear();
        let limit = max_frames.max(1);
        let byte_limit = max_bytes.max(1);
        let mut bytes_used = 0usize;
        for _ in 0..limit {
            if bytes_used >= byte_limit && !out.is_empty() {
                break;
            }
            let Some(batch) = self.next_batch()? else {
                break;
            };
            let batch_bytes = usize::try_from(batch.applied_bytes).unwrap_or(usize::MAX);
            bytes_used = bytes_used.saturating_add(batch_bytes);
            out.push(batch);
        }
        Ok(out.len())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Ende des zuletzt gelieferten Frames.
    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }

    /// Schreibt den gültigen Bereich des Segments neu und macht Inhalt und Namen dauerhaft.
    ///
    /// Beim Öffnen steht nicht fest, dass gelesene Frames auf der Platte liegen: Nach einem
    /// gescheiterten `fsync` hält Linux die Seiten für sauber, liest sie aus dem Page-Cache und
    /// meldet beim nächsten `fsync` Erfolg, ohne sie zu schreiben. Hinge ein neuer Commit
    /// dahinter, läge nach einem Stromausfall ein Loch vor ihm. Geschrieben werden deshalb die
    /// geprüften Bytes aus dem Lesepuffer; ein zweites Lesen könnte nach einer Verdrängung
    /// schon den alten Plattenstand liefern.
    ///
    /// Der Bericht gilt auch im Fehlerfall: Ein dabei gekürztes Ende meldet kein späterer
    /// Lauf mehr.
    pub(crate) fn rewrite_durable(
        mut self,
        target: RewriteTarget,
    ) -> (Result<()>, Mfw5ReplayReport) {
        let io = self.io.clone();
        let path = self.path.clone();
        let out = DurableRewrite::begin(&io, &path, target, crate::io_seam::IoWriteCategory::Wal)
            .and_then(|mut out| self.push_valid_frames(&mut out).map(|()| out));
        let Self { file, report, .. } = self;
        // Windows ersetzt keine Datei mit offenem Handle.
        drop(file);
        (out.and_then(|out| out.commit(0)), report)
    }

    /// Übergibt Header und alle gültigen Frames an `out`.
    fn push_valid_frames(&mut self, out: &mut DurableRewrite<'_>) -> Result<()> {
        out.push(&self.header.encode())?;
        loop {
            let frame_start = self.offset;
            if self.next_batch()?.is_none() {
                return Ok(());
            }
            // `next_batch` hat den Frame gerade konsumiert, er endet bei `buf_pos`.
            let len = usize::try_from(self.offset.saturating_sub(frame_start))
                .map_err(|_| ContextraError::Internal("MFW5 frame exceeds usize".into()))?;
            // Die Füllung davor bleibt erhalten: Der Offset geht in die AAD ein. Der Puffer
            // kann sie beim Nachladen schon verworfen haben.
            let padding = self.last_padding;
            if padding > 0 {
                out.push(&vec![0u8; padding])?;
            }
            let len = len.saturating_sub(padding);
            let frame = self
                .buf_pos
                .checked_sub(len)
                .and_then(|start| self.buf.get(start..self.buf_pos))
                .ok_or_else(|| ContextraError::Internal("MFW5 frame not buffered".into()))?;
            out.push(frame)?;
        }
    }

    /// Schließt den Segment-Leser ab und liefert Header + Replay-Bericht.
    pub fn finish(self) -> (Mfw5Header, Mfw5ReplayReport) {
        (self.header, self.report)
    }
}

/// Einziger Streaming-Replay-Pfad für `MFW5` (`I-9`, `I-10`, `I-11`, `I-WAL-1`, `D-81`, `D-92`, `D-96`).
///
/// Lädt maximal `STREAM_READ_CHUNK_BYTES + ein Frame` in den RAM und klassifiziert
/// defekte Enden strikt in `Torn`, `Ambiguous` oder `Corrupt`.
#[allow(clippy::too_many_arguments)]
pub fn replay_segment_streaming<F>(
    env: &crate::io_seam::StoreEnv,
    seg_path: &Path,
    quarantine_dir: &Path,
    key_manager: Option<&Arc<KeyManager>>,
    tail_policy: WalTailPolicy,
    durability_mode: DurabilityMode,
    min_expected_seq: CommitSeq,
    initial_prev_tag: [u8; 16],
    mut on_batch: F,
) -> Result<(Mfw5Header, Mfw5ReplayReport)>
where
    F: FnMut(DurableBatch) -> Result<()>,
{
    let mut reader = Mfw5SegmentReader::open(
        env,
        seg_path,
        quarantine_dir,
        key_manager,
        tail_policy,
        durability_mode,
        min_expected_seq,
        initial_prev_tag,
    )?;
    while let Some(batch) = reader.next_batch()? {
        on_batch(batch)?;
    }
    Ok(reader.finish())
}

/// Liest gültige `MFW5`-Frames eines Segments **rein lesend** im 1-MiB-Streaming (`I-9`, `K-51`)
/// und liefert das letzte beobachtete AEAD-Tag (`[0u8; 16]` im Klartext).
pub fn scan_segment_readonly<F>(
    io: &crate::io_seam::StoreIo,
    seg_path: &Path,
    key_manager: Option<&Arc<KeyManager>>,
    initial_prev_tag: [u8; 16],
    on_batch: F,
) -> Result<[u8; 16]>
where
    F: FnMut(&DurableBatch) -> Result<bool>,
{
    scan_frames(io, seg_path, key_manager, initial_prev_tag, on_batch).map(|(tag, _)| tag)
}

/// [`scan_segment_readonly`]; der zweite Wert ist `true` bei einem abgerissenen Ende.
pub(super) fn scan_frames<F>(
    io: &crate::io_seam::StoreIo,
    seg_path: &Path,
    key_manager: Option<&Arc<KeyManager>>,
    initial_prev_tag: [u8; 16],
    mut on_batch: F,
) -> Result<([u8; 16], bool)>
where
    F: FnMut(&DurableBatch) -> Result<bool>,
{
    let file = match io
        .vfs()
        .open(seg_path, &contextra_ports::VfsOpenOptions::read_only())
    {
        Ok(f) => f,
        Err(ContextraError::NotFound(_)) => return Ok((initial_prev_tag, false)),
        Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((initial_prev_tag, false))
        }
        Err(e) => return Err(e),
    };
    if file.len()? < MFW5_HEADER_LEN as u64 {
        return Ok((initial_prev_tag, false));
    }
    let mut hdr_buf = [0u8; MFW5_HEADER_LEN];
    vfs_read_exact_at(&*file, 0, &mut hdr_buf)?;
    let header = Mfw5Header::decode(&hdr_buf)?;
    let derived_key = match key_manager {
        Some(km) if header.uses_derived_wal_key() => Some(derive_wal_key(km)?),
        _ => None,
    };
    let effective_key = derived_key
        .as_ref()
        .or_else(|| key_manager.map(Arc::as_ref));
    let mut prev_tag = initial_prev_tag;
    let mut buf = Vec::with_capacity(STREAM_READ_CHUNK_BYTES);
    let mut read_chunk = vec![0u8; STREAM_READ_CHUNK_BYTES];
    let mut offset = MFW5_HEADER_LEN as u64;
    let mut read_pos = MFW5_HEADER_LEN as u64;
    let mut eof_reached = false;

    loop {
        while !eof_reached && buf.len() < PADDING_LOOKAHEAD {
            let n = vfs_read_chunk_at(&*file, read_pos, &mut read_chunk)?;
            read_pos = read_pos.saturating_add(n as u64);
            if n == 0 {
                eof_reached = true;
            } else if let Some(slice) = read_chunk.get(..n) {
                buf.extend_from_slice(slice);
            }
        }
        if !eof_reached && buf.len() < STREAM_READ_CHUNK_BYTES {
            let n = vfs_read_chunk_at(&*file, read_pos, &mut read_chunk)?;
            read_pos = read_pos.saturating_add(n as u64);
            if n == 0 {
                eof_reached = true;
            } else if let Some(slice) = read_chunk.get(..n) {
                buf.extend_from_slice(slice);
            }
        }
        let padding = padding_before_frame(header.seg_id, offset, &buf);
        offset = offset.saturating_add(padding as u64);
        buf.drain(..padding);
        if let Some(head) = FrameHead::decode(&buf, header.seg_id, offset) {
            let need = head.frame_len(header);
            while !eof_reached && buf.len() < need {
                let n = vfs_read_chunk_at(&*file, read_pos, &mut read_chunk)?;
                read_pos = read_pos.saturating_add(n as u64);
                if n == 0 {
                    eof_reached = true;
                } else if let Some(slice) = read_chunk.get(..n) {
                    buf.extend_from_slice(slice);
                }
            }
        }
        let check = inspect_frame_slice(&buf, header, offset, &prev_tag, effective_key);
        let check = if matches!(check, FrameCheck::CleanEof)
            && !buf.is_empty()
            && !eof_reached
            && !remaining_stream_is_all_zeros(
                &*file,
                &mut read_pos,
                &mut read_chunk,
                &mut eof_reached,
            )? {
            FrameCheck::Damaged("zeroed gap in front of later data".into())
        } else {
            check
        };
        match check {
            FrameCheck::Valid {
                batch,
                frame_len,
                tag,
            } => {
                prev_tag = tag;
                offset = offset.saturating_add(frame_len as u64);
                buf.drain(..frame_len);
                if !on_batch(&batch)? {
                    break;
                }
            }
            FrameCheck::CleanEof => break,
            FrameCheck::Damaged(reason) => {
                // Wie im Replay: Nur ein abgerissenes Ende darf enden, ohne gelesen zu sein.
                let tail = scan_tail(&*file, header.seg_id, offset)?;
                if tail.confirmed || !tail.is_torn(header) {
                    return Err(ContextraError::wal_corruption(offset, reason));
                }
                return Ok((prev_tag, true));
            }
        }
    }
    Ok((prev_tag, false))
}
