//! Aufräumen beim Start: Staging, Waisen und temporäre Dateien.

use super::*;

pub(super) struct StartupCleanup {
    pub(super) sst_files: Vec<std::path::PathBuf>,
    pub(super) reported_orphans: Vec<std::path::PathBuf>,
    pub(super) cleanup_failed_total: u64,
    pub(super) cleanup_sync_dir_failed: u64,
}

/// Räumt nicht veröffentlichte Merge-Reste in `staging/` beim Öffnen ab (eigene Regel
/// außerhalb von `is_derived_file`).
pub(super) fn clear_staging_dir_sync(
    store_io: &crate::io_seam::StoreIo,
    pending: &crate::erasure::pending::PendingDelete,
    data_dir: &std::path::Path,
) -> Result<()> {
    let staging_dir = data_dir.join("staging");
    match store_io.read_dir_sync(&staging_dir) {
        Ok(entries) => {
            let mut staged_deleted = 0u64;
            for path in entries {
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let staged_path = staging_dir.join(name);
                record_hardlink_if_any_sync(store_io, pending, &staged_path)?;
                store_io.remove_file_blocking(&staged_path)?;
                staged_deleted = staged_deleted.saturating_add(1);
            }
            if staged_deleted > 0 {
                store_io.sync_dir_blocking(&staging_dir)?;
            }
        }
        Err(ContextraError::NotFound(_)) => {}
        Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

/// Verschiebt eine nicht manifestierte SSTable nach `quarantine/` und synchronisiert beide
/// Verzeichnisse.
pub(super) fn quarantine_unmanifested_sst_sync(
    store_io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    path: &std::path::Path,
    file_name: &str,
    clock: &dyn contextra_ports::Clock,
) -> Result<()> {
    let quarantine_dir = data_dir.join("quarantine");
    store_io.create_dir_all_sync(&quarantine_dir).map_err(|e| {
        ContextraError::Storage(format!("Failed to create orphan quarantine directory: {e}").into())
    })?;
    let quarantine_path = quarantine_dir.join(format!(
        "{}.{}.{}",
        file_name,
        clock.now_unix_nanos(),
        next_temp_file_counter()
    ));
    store_io.rename_sync(path, &quarantine_path).map_err(|e| {
        ContextraError::Storage(
            format!("Failed to quarantine unmanifested SSTable {path:?}: {e}").into(),
        )
    })?;
    store_io.sync_dir_blocking(&quarantine_dir)?;
    store_io.sync_dir_blocking(data_dir)?;
    Ok(())
}

/// `B-597` (`D-222` Nr. 3): Die Positivliste des Siegels lässt Temp-Reste in `erasure/`
/// und `keys/` zu; vor dem ersten Schreiber müssen die eines Absturzes weg.
pub(super) fn cleanup_subdir_tmps_sync(
    store_io: &crate::io_seam::StoreIo,
    data_dir: &std::path::Path,
    unremoved: &mut Vec<std::path::PathBuf>,
    cleanup_failed_total: &mut u64,
    cleanup_sync_dir_failed: &mut u64,
) -> Result<()> {
    for sub in ["erasure", "keys"] {
        let dir = data_dir.join(sub);
        let entries = match store_io.read_dir_sync(&dir) {
            Ok(entries) => entries,
            Err(ContextraError::NotFound(_)) => continue,
            Err(ContextraError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let mut removed = false;
        for path in entries {
            if path.extension().is_none_or(|ext| ext != "tmp") {
                continue;
            }
            match store_io.remove_file_blocking(&path) {
                Ok(()) => removed = true,
                Err(e) => {
                    note_cleanup_failure(cleanup_failed_total, &path, &e);
                    unremoved.push(path);
                }
            }
        }
        if removed {
            if let Err(e) = store_io.sync_dir_blocking(&dir) {
                *cleanup_sync_dir_failed = cleanup_sync_dir_failed.saturating_add(1);
                tracing::warn!(dir = ?dir, error = %e, "B-597: sync_dir nach Temp-Aufräumen fehlgeschlagen");
            }
        }
    }
    Ok(())
}

/// Räumt nicht veröffentlichte Reste (`staging/`, `.tmp`, verwaiste SSTables sowie Temp-Reste
/// in `erasure/` und `keys/`) vor dem Start der Schreiber auf (`B-41a`, `B-555`, `B-597`).
pub(super) fn cleanup_startup_dir_sync(
    config: &LsmConfig,
    store_io: &crate::io_seam::StoreIo,
    pending: &crate::erasure::pending::PendingDelete,
    listed_ssts: &std::collections::BTreeSet<String>,
    recovery_policy: super::super::config::RecoveryPolicy,
    clock: &dyn contextra_ports::Clock,
) -> Result<StartupCleanup> {
    clear_staging_dir_sync(store_io, pending, &config.path)?;

    let mut sst_files = Vec::new();
    let mut reported_orphans = Vec::new();
    let mut cleanup_removed_any = false;
    let mut cleanup_failed_total = 0u64;
    let mut cleanup_sync_dir_failed = 0u64;
    // B-555: Was sich nicht entfernen lässt, kann gelöschte Daten enthalten und zählt deshalb
    // für Löschaufträge als ausstehend.
    let mut unremoved = Vec::new();
    let dir_entries = store_io
        .read_dir_sync(&config.path)
        .map_err(|e| ContextraError::Storage(format!("Failed to read data dir: {e}").into()))?;

    for path in dir_entries {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file_name.ends_with(".tmp")
            || path.extension().is_some_and(|ext| ext == "tmp")
            || crate::io_seam::is_legacy_temp_name(file_name)
        {
            record_hardlink_if_any_sync(store_io, pending, &path)?;
            match store_io.remove_file_blocking(&path) {
                Ok(()) => cleanup_removed_any = true,
                Err(e) => {
                    note_cleanup_failure(&mut cleanup_failed_total, &path, &e);
                    unremoved.push(path);
                }
            }
        } else if path.extension().is_some_and(|ext| ext == "sst") {
            if listed_ssts.contains(file_name) {
                sst_files.push(path);
            } else if crate::manifest::v3::parse_sst_file_name(file_name).is_some() {
                // Rest einer nicht veröffentlichten Änderung. Das `MANIFEST` ist seit
                // `resume` dauerhaft, die Datei kann also nicht mehr dazugehören.
                record_hardlink_if_any_sync(store_io, pending, &path)?;
                match store_io.remove_file_blocking(&path) {
                    Ok(()) => cleanup_removed_any = true,
                    Err(e) => {
                        note_cleanup_failure(&mut cleanup_failed_total, &path, &e);
                        unremoved.push(path);
                    }
                }
            } else {
                match recovery_policy {
                    super::super::config::RecoveryPolicy::Fail => {
                        return Err(ContextraError::Storage(
                            format!("UnmanifestedSstable: {:?}", path).into(),
                        ));
                    }
                    super::super::config::RecoveryPolicy::Quarantine => {
                        quarantine_unmanifested_sst_sync(
                            store_io,
                            &config.path,
                            &path,
                            file_name,
                            clock,
                        )?;
                        reported_orphans.push(path.clone());
                    }
                }
            }
        }
    }
    cleanup_subdir_tmps_sync(
        store_io,
        &config.path,
        &mut unremoved,
        &mut cleanup_failed_total,
        &mut cleanup_sync_dir_failed,
    )?;
    if !unremoved.is_empty() {
        pending
            .remove_after_commit_sync(&unremoved)
            .map_err(|e| ContextraError::Storage(format!("pending-delete: {e}").into()))?;
    }
    if cleanup_removed_any {
        if let Err(e) = store_io.sync_dir_blocking(&config.path) {
            cleanup_sync_dir_failed = cleanup_sync_dir_failed.saturating_add(1);
            tracing::warn!(dir = ?config.path, error = %e, "B-55c: sync_dir nach Startup-Cleanup fehlgeschlagen");
        }
    }
    Ok(StartupCleanup {
        sst_files,
        reported_orphans,
        cleanup_failed_total,
        cleanup_sync_dir_failed,
    })
}

/// Öffnet alle manifestierten SSTables mit gemeinsamem Block-Cache (25 % von `max_ram_mb`,
/// `SB-19`), lehnt Alt-Transaktionsschlüssel ab und sortiert aufsteigend nach `max_seq`.
pub(super) fn open_sstables_sync(
    config: &LsmConfig,
    vfs: &Arc<dyn Vfs>,
    key_manager: Option<&Arc<contextra_crypto::KeyManager>>,
    mut sst_files: Vec<std::path::PathBuf>,
) -> Result<(
    Arc<crate::sstable::BlockCache>,
    Vec<Arc<SstableReader>>,
    u64,
)> {
    sst_files.sort();
    // SPEC §11 (`ResourceBudget`): Block-Cache erhält 25 % von `max_ram_mb` (`SB-19`).
    let block_cache_mb = usize::try_from(config.max_ram_mb / 4).unwrap_or(usize::MAX);
    let block_cache = create_block_cache_with_shards(block_cache_mb, config.block_cache_shards);
    let mut sstables_vec = Vec::new();
    let mut max_sst_seq = 0u64;

    for path in sst_files {
        let reader = SstableReader::open_with_vfs_sync(
            &path,
            Arc::clone(&block_cache),
            key_manager.cloned(),
            Arc::clone(vfs),
        )?;

        if contains_legacy_tx_intent_key(&reader)? {
            return Err(ContextraError::UnsupportedStoreVersion {
                found: "legacy __tx_intent key in SSTable".into(),
            });
        }

        let raw_sst_max_seq = reader.metadata().max_seq & !TOMBSTONE_BIT;
        if raw_sst_max_seq > max_sst_seq {
            max_sst_seq = raw_sst_max_seq;
        }
        sstables_vec.push(Arc::new(reader));
    }

    sstables_vec.sort_by_key(|sst| sst.metadata().max_seq & !TOMBSTONE_BIT);
    Ok((block_cache, sstables_vec, max_sst_seq))
}

pub(super) struct OrphanStageCtx<'a> {
    pub(super) data_dir: &'a std::path::Path,
    pub(super) store_io: &'a crate::io_seam::StoreIo,
    pub(super) manifest: &'a crate::manifest::Manifest,
    pub(super) block_cache: &'a crate::sstable::BlockCache,
    pub(super) pending: &'a crate::erasure::pending::PendingDelete,
    pub(super) initial_state: &'a super::super::catalog_state::CatalogState,
}

/// Trägt Stage-SSTs ohne dauerhaften `CompactCutover` erst aus dem `MANIFEST` und dann von
/// der Platte aus (`WPS-10`).
pub(super) fn remove_orphan_stages_sync(
    ctx: OrphanStageCtx<'_>,
    sstables_vec: Vec<Arc<SstableReader>>,
    open_report: &mut OpenReport,
) -> Result<Vec<Arc<SstableReader>>> {
    let (orphan_stages, live): (Vec<_>, Vec<_>) = sstables_vec
        .into_iter()
        .partition(|sst| super::super::ops::cutover::is_orphan_stage(sst, ctx.initial_state));
    if orphan_stages.is_empty() {
        return Ok(live);
    }
    let removals = orphan_stages
        .iter()
        .try_fold(ManifestEdit::default(), |edit, sst| {
            edit.remove_file(sst.file_path())
        })?;
    ctx.manifest.publish_sync(removals)?;
    let mut removed_stage = false;
    for sst in orphan_stages {
        let path = sst.file_path().to_path_buf();
        ctx.block_cache.try_evict_file(sst.file_id())?;
        drop(sst);
        record_hardlink_if_any_sync(ctx.store_io, ctx.pending, &path)?;
        match ctx.store_io.remove_file_blocking(&path) {
            Ok(()) => removed_stage = true,
            Err(e) => {
                note_cleanup_failure(&mut open_report.cleanup_failed_total, &path, &e);
                ctx.pending
                    .remove_after_commit_sync(&[path])
                    .map_err(|e| ContextraError::Storage(format!("pending-delete: {e}").into()))?;
            }
        }
    }
    if removed_stage {
        if let Err(e) = ctx.store_io.sync_dir_blocking(ctx.data_dir) {
            open_report.sync_dir_failed_total = open_report.sync_dir_failed_total.saturating_add(1);
            tracing::warn!(dir = ?ctx.data_dir, error = %e, "B-55c: sync_dir nach orphan_stages-Cleanup fehlgeschlagen");
        }
    }
    Ok(live)
}
