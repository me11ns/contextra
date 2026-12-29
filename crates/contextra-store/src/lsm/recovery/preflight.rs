//! Vorprüfungen beim Öffnen: Dateisystem, Verlusthinweise, Bestandserkennung.

use super::*;

pub(super) fn map_fs_class(sys: SysFsClass) -> FsClass {
    match sys {
        SysFsClass::Local => FsClass::Local,
        SysFsClass::Tmpfs => FsClass::Tmpfs,
        SysFsClass::CowWithHint => FsClass::CowWithHint,
        SysFsClass::Network => FsClass::Network,
        SysFsClass::Fuse => FsClass::Fuse,
        SysFsClass::CloudSync => FsClass::CloudSync,
        SysFsClass::FatExfat => FsClass::FatExfat,
        SysFsClass::Unknown => FsClass::Unknown,
        SysFsClass::OverlayFs => FsClass::OverlayFs,
        SysFsClass::VirtioFs => FsClass::VirtioFs,
    }
}

/// Zählt einen fehlgeschlagenen Aufräumschritt beim Öffnen und meldet ihn (`B-41a`, `D-182`).
///
/// Das Öffnen bricht deshalb nicht ab: Die Datei bleibt liegen und wird beim nächsten Öffnen
/// erneut versucht. Der Zähler landet in `OpenReport::cleanup_failed_total`.
pub(super) fn note_cleanup_failure(
    counter: &mut u64,
    path: &std::path::Path,
    err: &ContextraError,
) {
    *counter = counter.saturating_add(1);
    let fehlerklasse = match err {
        ContextraError::Io(_) => "io",
        ContextraError::NotFound(_) => "nicht_gefunden",
        _ => "storage",
    };
    tracing::warn!(
        pfad = ?path,
        fehlerklasse,
        "Open-Aufräumen: Datei nicht entfernt (cleanup_failed_total): {err}"
    );
}

/// Entfernt WAL-Segmente mit `id < min_replay_seg_id` und nimmt sie aus `segments` heraus.
///
/// Nur über `pending-delete.list` (`D-222` Nr. 4). Ein Fehler verhindert das Öffnen nicht: Er
/// zählt in `cleanup_failed_total`, und solange ein Segment liegt, versiegelt kein Löschauftrag
/// (`erasure::inventory`). Liefert die Zahl der entfernten Dateien.
pub(super) fn remove_stale_wal_segments_sync(
    pending: &crate::erasure::pending::PendingDelete,
    segments: &mut Vec<(u32, std::path::PathBuf)>,
    min_replay_seg_id: u32,
    cleanup_failed_total: &mut u64,
) -> u64 {
    let (stale, keep): (Vec<_>, Vec<_>) = std::mem::take(segments)
        .into_iter()
        .partition(|(id, _)| *id < min_replay_seg_id);
    *segments = keep;
    let paths: Vec<_> = stale.into_iter().map(|(_, path)| path).collect();
    match pending.remove_after_commit_sync(&paths) {
        Ok(removed) => u64::from(removed),
        Err(err) => {
            *cleanup_failed_total = cleanup_failed_total.saturating_add(1);
            tracing::warn!("Open-Inventur: WAL-Segmente nicht entfernt: {err}");
            0
        }
    }
}

/// Übernimmt den Befund am Ende eines WAL-Segments in den Öffnungsbericht.
pub(super) fn note_wal_tail(open_report: &mut OpenReport, rep: Mfw5ReplayReport) {
    open_report.decode_elapsed_ns = open_report
        .decode_elapsed_ns
        .saturating_add(rep.decode_elapsed_ns);
    open_report.wal_torn_tail_total = open_report
        .wal_torn_tail_total
        .saturating_add(rep.wal_torn_tail_total);
    open_report.recovered_with_loss |= rep.recovered_with_loss;
    if rep.wal_tail_loss.is_some() {
        open_report.wal_tail_loss = rep.wal_tail_loss;
    }
}

/// Macht das letzte beschriebene WAL-Segment dauerhaft, bevor der Replay daraus SSTables
/// schreibt oder der Writer neue Frames anhängt (`INV-RECOVER-1`).
///
/// Ältere Segmente sind es schon: Der Writer wechselt erst nach erfolgreichem `fsync`.
/// Fehlt der Platz für die Kopie, wird an Ort und Stelle neu geschrieben, damit ein volles
/// Dateisystem das Öffnen und damit das Löschen nicht verhindert.
pub(super) async fn harden_last_segment(
    open_reader: impl Fn() -> Result<Mfw5SegmentReader>,
    open_report: &mut OpenReport,
) -> Result<()> {
    let reader = open_reader()?;
    let tmp = crate::io_seam::temp_path_for(reader.path());
    let first = rewrite_segment(reader, RewriteTarget::NewFile(tmp), open_report).await;
    match first {
        Err(error) if super::super::ops::compaction::is_enospc_error(&error) => {
            tracing::warn!(%error, "Kein Platz für die WAL-Kopie, Segment wird überschrieben");
            rewrite_segment(open_reader()?, RewriteTarget::InPlace, open_report).await
        }
        other => other,
    }
}

pub(super) async fn rewrite_segment(
    reader: Mfw5SegmentReader,
    target: RewriteTarget,
    open_report: &mut OpenReport,
) -> Result<()> {
    let (res, rep) = tokio::task::spawn_blocking(move || reader.rewrite_durable(target))
        .await
        .map_err(|e| ContextraError::Storage(format!("WAL-Neuschreiben: {e}").into()))?;
    note_wal_tail(open_report, rep);
    res
}

/// Zählt Dateien in `quarantine/` und `wal.quarantine/` (fehlende Verzeichnisse zählen 0).
pub(super) fn count_quarantine_files(
    store_io: &crate::io_seam::StoreIo,
    dir: &std::path::Path,
) -> Result<u64> {
    let mut total = 0u64;
    for sub in ["quarantine", "wal.quarantine"] {
        match store_io.vfs().list_dir(&dir.join(sub)) {
            Ok(names) => {
                total = total.saturating_add(u64::try_from(names.len()).unwrap_or(u64::MAX))
            }
            Err(ContextraError::NotFound(_)) => {}
            Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

pub(in super::super) fn directory_is_pristine_sync(
    store_io: &crate::io_seam::StoreIo,
    path: &std::path::Path,
) -> Result<bool> {
    let entries = store_io.read_dir_sync(path).map_err(|e| {
        ContextraError::Storage(format!("Failed to read data dir for pristine check: {e}").into())
    })?;

    for entry_path in entries {
        let name_str = entry_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if name_str.starts_with("wal-")
            || name_str.starts_with("wal_")
            || name_str == "wal.log"
            || name_str.ends_with(".wal")
            || name_str.ends_with(".sst")
            || name_str == "MANIFEST"
        {
            return Ok(false);
        }
    }

    Ok(true)
}

pub(in super::super) async fn directory_is_pristine(
    store_io: &crate::io_seam::StoreIo,
    path: &std::path::Path,
) -> Result<bool> {
    directory_is_pristine_sync(store_io, path)
}

/// `true`, wenn ein WAL-Segment verschlüsselt ist (das `MANIFEST` prüft der Aufrufer). Ohne Passphrase und ohne `keys.hdr` fiele
/// das sonst erst auf, nachdem das Öffnen Dateien verändert hat.
pub(super) fn holds_ciphertext_sync(
    store_io: &crate::io_seam::StoreIo,
    path: &std::path::Path,
) -> Result<bool> {
    for entry_path in store_io.read_dir_sync(path)? {
        let Some(name) = entry_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".wal") {
            continue;
        }
        let file = match store_io
            .vfs()
            .open(&entry_path, &contextra_ports::VfsOpenOptions::read_only())
        {
            // `B-770`: Ohne Sperre gelistet, vom bisherigen Halter inzwischen entfernt.
            Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
            opened => opened?,
        };
        let mut head = [0u8; crate::wal::mfw5::MFW5_HEADER_LEN];
        let mut filled = 0;
        while let Some(rest) = head.get_mut(filled..).filter(|rest| !rest.is_empty()) {
            let n = file
                .read_at(rest, filled as u64)
                .map_err(ContextraError::Io)?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        let head = head.get(..filled).unwrap_or_default();
        // Ein unbeschriebenes oder zerrissenes Segment belegt nichts; das prüft der Replay.
        let encrypted = matches!(
            crate::wal::mfw5::Mfw5Header::decode(head),
            Ok(header) if header.is_encrypted()
        );
        if encrypted {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Synchroner Kern zu [`preflight`] (`D-92`, WPS-09, `0-tokio`-Pfad).
///
/// Rein lesende Open-Prüfung: `store_format = 8` bzw. Altbestand, dazu verschlüsselter Bestand
/// ohne `keys.hdr` und `keys.hdr` ohne Passphrase.
pub(in super::super) fn preflight_sync(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
) -> Result<StoreOpenKind> {
    let open_kind = crate::manifest::inspect_store_format_sync(&config.path, store_io)?;
    crate::wal::mfw5::reject_other_wal_versions(store_io, &config.path)?;
    let vfs = store_io.vfs();
    let pristine = match config.encryption_passphrase {
        Some(_) => {
            !vfs.exists(&config.path)? || directory_is_pristine_sync(store_io, &config.path)?
        }
        None => true,
    };
    // Erst der Geheimtext, dann `keys.hdr`: Entsteht der Store gerade nebenher, ist `keys.hdr`
    // älter als jeder Geheimtext und wird nicht übersehen.
    let ciphertext = config.encryption_passphrase.is_none()
        && vfs.exists(&config.path)?
        && (crate::manifest::v3::is_encrypted(vfs.as_ref(), &config.path)?
            || holds_ciphertext_sync(store_io, &config.path)?);
    let has_keys = vfs.exists(&config.path.join(contextra_crypto::keys_file::KEYS_FILE))?;
    if config.encryption_passphrase.is_none() && has_keys {
        return Err(ContextraError::InvalidInput(
            "Store ist verschlüsselt (keys.hdr), aber keine Passphrase angegeben".into(),
        ));
    }
    if !has_keys && (!pristine || ciphertext) {
        return Err(ContextraError::UnsupportedStoreVersion {
            found: "verschlüsselter Store ohne keys.hdr".into(),
        });
    }
    Ok(open_kind)
}

/// Rein lesende Open-Prüfung (`D-92`, WPS-09): `store_format = 8` bzw. Altbestand, dazu
/// verschlüsselter Bestand ohne `keys.hdr` und `keys.hdr` ohne Passphrase.
///
/// Läuft zweimal: vor der Sperre, damit eine Ablehnung nichts verändert, und unter der Sperre,
/// weil nur dort der Befund stabil ist (SB-28). Leseordnung: erst das Verzeichnis, dann
/// `keys.hdr`. Ein Öffner legt `keys.hdr` vor dem MANIFEST an (beides atomar); wer in dieser
/// Ordnung liest, sieht deshalb kein MANIFEST ohne das ältere `keys.hdr` und lehnt einen
/// gerade entstehenden verschlüsselten Store nicht fälschlich ab.
pub(in super::super) async fn preflight(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
) -> Result<StoreOpenKind> {
    preflight_sync(config, store_io)
}

pub(super) fn contains_legacy_tx_intent_key(sst: &SstableReader) -> Result<bool> {
    const PREFIX: &[u8] = b"__tx_intent:";
    const PREFIX_END: &[u8] = b"__tx_intent;";
    let first = sst.first_key();
    let last = sst.last_key();
    if !first.is_empty()
        && !last.is_empty()
        && (PREFIX_END < first.as_ref() || PREFIX > last.as_ref())
    {
        return Ok(false);
    }
    let mut found = false;
    sst.scan_keys_sync(|k, _| {
        if k.starts_with(PREFIX) {
            found = true;
            return Ok(false);
        }
        Ok(k <= PREFIX_END)
    })?;
    Ok(found)
}
