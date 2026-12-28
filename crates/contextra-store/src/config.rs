//! # LSM-Konfiguration (Ring 1)
//!
//! Konfiguriert Schwellenwerte fuer MemTable-Groesse, Flush-Intervalle und WAL-Pfade.

use crate::compaction::CompactionConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

pub use contextra_types::DurabilityMode;

/// LSM storage configuration.
// SEC-001 — Erweitere LsmConfig um `encryption_passphrase` und AES-256.
// TEST: cargo test -p contextra-store test_encrypted_db_unreadable_without_key
// DONE: LsmConfig akzeptiert Passphrase, AES-256 wird für Disk-I/O verwendet.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
/// Configuration for the LSM storage engine.
pub struct LsmConfig {
    /// Path to the data directory.
    pub path: PathBuf,
    /// Maximum size of the memtable before flushing to disk.
    pub memtable_size_limit: usize,
    /// Maximum RAM usage for the storage engine in MB.
    pub max_ram_mb: u64,
    /// Timeout for transactions in the buffer.
    pub tx_timeout: Duration,
    /// Configuration for background compaction.
    pub compaction: CompactionConfig,
    /// Passphrase für `keys.hdr` (WPS-09, `D-63`); weder serialisiert noch deserialisiert
    /// (`DEC-14`). `SecretString` überschreibt den Inhalt beim Freigeben (SPEC R-2).
    #[serde(skip)]
    pub encryption_passphrase: Option<std::sync::Arc<contextra_crypto::SecretString>>,
    /// Sammelfenster des WAL-Flushers im LSM-Pfad in Mikrosekunden (WP-S10).
    /// `Some(0)` (Default): kein Warten auf leeren Kanal, nur `try_recv`-Drain.
    /// `None`: Default von `WalFlusherConfig` (100 us).
    pub wal_flusher_window_micros: Option<u64>,
    /// Number of shards for the block cache.
    /// Default is 64 (increased from 16 to reduce lock contention during concurrent BM25 range scans).
    pub block_cache_shards: usize,
    /// Wann ein bestätigter Commit dauerhaft ist.
    ///
    /// - `Synced` (Default): `fsync` je Batch.
    /// - `Buffered`: kein `fsync` je Commit; erst `flush()`/`close()` machen Daten
    ///   stromausfallsicher. Nach einem Stromausfall kann die Gap-Regel (`D-56`) ein
    ///   unvollständig geschriebenes Segment als Korruption melden.
    /// - `MemoryOnly`: keine Persistenz von Commits.
    pub durability_mode: DurabilityMode,
    /// Dateisystem, Uhr und Zufall des Stores (ST-15); Default [`StoreEnv::system`].
    ///
    /// [`StoreEnv::system`]: crate::io_seam::StoreEnv::system
    #[serde(skip)]
    pub env: crate::io_seam::StoreEnv,
    /// Obere Schranke, wie lange `open()` auf eine belegte Verzeichnissperre wartet (WP-L1).
    ///
    /// Deckt den Fall „vorherige Instanz gedroppt, Hintergrund-Tasks beenden sich noch“ ab.
    /// Hält eine lebende Instanz die Sperre, schlägt `open()` nach dieser Frist mit
    /// „Datenverzeichnis bereits in Benutzung“ fehl. `Duration::ZERO`: genau ein Versuch.
    pub dir_lock_wait: Duration,
    /// Politik für ein mehrdeutiges WAL-Ende (`D-81`, `D-91`, `D-96`).
    #[serde(skip)]
    pub wal_tail_policy: crate::wal::mfw5::WalTailPolicy,
    /// Maximales Alter von Quarantäne-Dateien bevor `erase` weiterläuft (`D-91`, Default 7 Tage).
    pub quarantine_retention: Duration,
    /// Größe der Neuschreib-Reserve `RESERVE` (`D-98`, `D-176`, `D-201`); `0` (Default) schaltet sie ab.
    ///
    /// Mit Reserve führt `ENOSPC` beim WAL-Anhang zu `ReadOnlyDegraded` statt zu `Poisoned`.
    /// Empfohlen: [`DEFAULT_ERASE_RESERVE_BYTES`](crate::segments::DEFAULT_ERASE_RESERVE_BYTES).
    pub erase_reserve_bytes: u64,
    /// Lehnt Copy-on-Write-Dateisysteme (`btrfs`, `ZFS`) beim Öffnen fail-closed ab
    /// (`INV-ENOSPC-1`, `D-201`). Pflicht in `Micro`, `Edge` und `Regulated`.
    pub reject_cow_fs: bool,
    /// Erlaubt `tmpfs`/`ramfs` als Datenverzeichnis (nur Tests, Entwicklung; `B-55c`).
    ///
    /// Vorgabe `false`: `fsync` ist dort wirkungslos, der Store wäre nicht dauerhaft.
    pub allow_volatile_fs: bool,
    /// Commit-Bytes seit dem letzten Checkpoint, ab denen der Wartungspfad einen
    /// Hintergrund-Flush anstößt (`B-547`, `B-584`). `0` schaltet diese Auslösung ab.
    pub wal_checkpoint_max_bytes: u64,
    /// Optionales Einsatzprofil für profilabhängige Vorgaben (`RESERVE`-Fallback, `INV-ENOSPC-1`).
    /// `None` behält den bisherigen Standardwert ([`DEFAULT_ERASE_RESERVE_BYTES`]) bei.
    ///
    /// [`DEFAULT_ERASE_RESERVE_BYTES`]: crate::segments::DEFAULT_ERASE_RESERVE_BYTES
    #[serde(skip)]
    pub profile: Option<contextra_types::DeploymentProfile>,
}

/// Umgang mit `.sst`-Dateien, deren Namen der Store nicht vergeben hat.
///
/// Eigene, im `MANIFEST` nicht genannte SSTables entfernt das Öffnen immer: Sie sind Reste einer
/// nicht veröffentlichten Änderung, ihr Inhalt steht noch im WAL oder in den Eingaben. Übernommen
/// wird keine Datei, denn ins `MANIFEST` führt nur ein selbst geschriebener Beleg (`INV-PUB-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecoveryPolicy {
    /// Move unknown SSTables into a durable quarantine directory.
    #[default]
    Quarantine,
    /// Abort startup and preserve the unknown files in place.
    Fail,
}

impl LsmConfig {
    /// Ermittelt den Standard-Speicherbudget-Anteil (25 % des physischen RAM, mindestens 256 MiB, `SPEC §9.1`, `D-55`).
    pub fn default_max_ram_mb() -> u64 {
        contextra_sys::physical_memory_bytes()
            .map(|bytes| (bytes / (1024 * 1024) / 4).max(256))
            .unwrap_or(256)
    }

    /// Maximale Dateigröße gemäß Einsatzprofil (`B-534`, `SPEC Anhang A`):
    /// `Micro` 4 MiB, `Edge` 16 MiB, `Standard`/`Regulated` und ohne Profil 64 MiB.
    #[must_use]
    pub const fn effective_max_file_bytes(&self) -> u64 {
        match self.profile {
            Some(contextra_types::DeploymentProfile::Micro) => {
                contextra_types::MAX_FILE_BYTES_MICRO
            }
            Some(contextra_types::DeploymentProfile::Edge) => contextra_types::MAX_FILE_BYTES_EDGE,
            Some(
                contextra_types::DeploymentProfile::Standard
                | contextra_types::DeploymentProfile::Regulated,
            )
            | None => contextra_types::MAX_FILE_BYTES_BASE,
        }
    }

    /// Profilabhängige Mindestgröße der Neuschreib-Reserve (`INV-ENOSPC-1`, `B-534`):
    /// `Micro` 20 MiB, `Edge` 72 MiB, `Standard`/`Regulated` und ohne Profil 264 MiB.
    #[must_use]
    pub const fn effective_erase_reserve_min_bytes(&self) -> u64 {
        match self.profile {
            Some(p) => crate::segments::erase_reserve_min_bytes(p),
            None => crate::segments::DEFAULT_ERASE_RESERVE_BYTES,
        }
    }

    /// Wirksame CoW-Dateisystem-Ablehnung (`INV-ENOSPC-1`, `D-201`, `B-534`).
    ///
    /// Pflicht in `Micro` (`MICRO_REJECT_COW_FS`), `Edge` und `Regulated`, auch wenn
    /// `reject_cow_fs` nicht separat gesetzt wurde.
    #[must_use]
    pub const fn effective_reject_cow_fs(&self) -> bool {
        self.reject_cow_fs
            || match self.profile {
                Some(contextra_types::DeploymentProfile::Micro) => {
                    contextra_types::MICRO_REJECT_COW_FS
                }
                Some(
                    contextra_types::DeploymentProfile::Edge
                    | contextra_types::DeploymentProfile::Regulated,
                ) => true,
                Some(contextra_types::DeploymentProfile::Standard) | None => false,
            }
    }
}

impl Default for LsmConfig {
    fn default() -> Self {
        Self {
            path: PathBuf::from("contextra_data"),
            memtable_size_limit: 64 * 1024 * 1024,
            max_ram_mb: Self::default_max_ram_mb(),
            tx_timeout: Duration::from_secs(60),
            compaction: CompactionConfig::default(),
            encryption_passphrase: None,
            wal_flusher_window_micros: Some(0),
            block_cache_shards: 64,
            durability_mode: DurabilityMode::default(),
            env: crate::io_seam::StoreEnv::system(),
            dir_lock_wait: Duration::from_secs(2),
            wal_tail_policy: crate::wal::mfw5::WalTailPolicy::Quarantine,
            quarantine_retention: Duration::from_secs(7 * 24 * 3600),
            erase_reserve_bytes: 0,
            reject_cow_fs: false,
            allow_volatile_fs: false,
            wal_checkpoint_max_bytes: crate::wal::mfw5::wal_checkpoint_max_bytes(
                contextra_types::DeploymentProfile::default(),
            ),
            profile: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LsmConfig;
    use contextra_types::{
        DeploymentProfile, ERASE_RESERVE_MIN_BASE, ERASE_RESERVE_MIN_EDGE, ERASE_RESERVE_MIN_MICRO,
        MAX_FILE_BYTES_BASE, MAX_FILE_BYTES_EDGE, MAX_FILE_BYTES_MICRO, MICRO_REJECT_COW_FS,
    };

    #[test]
    fn effective_max_file_bytes_folgt_dem_profil() {
        let mut cfg = LsmConfig::default();
        assert_eq!(cfg.effective_max_file_bytes(), MAX_FILE_BYTES_BASE);

        cfg.profile = Some(DeploymentProfile::Micro);
        assert_eq!(cfg.effective_max_file_bytes(), MAX_FILE_BYTES_MICRO);

        cfg.profile = Some(DeploymentProfile::Edge);
        assert_eq!(cfg.effective_max_file_bytes(), MAX_FILE_BYTES_EDGE);

        cfg.profile = Some(DeploymentProfile::Standard);
        assert_eq!(cfg.effective_max_file_bytes(), MAX_FILE_BYTES_BASE);

        cfg.profile = Some(DeploymentProfile::Regulated);
        assert_eq!(cfg.effective_max_file_bytes(), MAX_FILE_BYTES_BASE);
    }

    #[test]
    fn effective_erase_reserve_min_bytes_folgt_dem_profil() {
        let mut cfg = LsmConfig::default();
        assert_eq!(
            cfg.effective_erase_reserve_min_bytes(),
            ERASE_RESERVE_MIN_BASE
        );

        cfg.profile = Some(DeploymentProfile::Micro);
        assert_eq!(
            cfg.effective_erase_reserve_min_bytes(),
            ERASE_RESERVE_MIN_MICRO
        );

        cfg.profile = Some(DeploymentProfile::Edge);
        assert_eq!(
            cfg.effective_erase_reserve_min_bytes(),
            ERASE_RESERVE_MIN_EDGE
        );

        cfg.profile = Some(DeploymentProfile::Standard);
        assert_eq!(
            cfg.effective_erase_reserve_min_bytes(),
            ERASE_RESERVE_MIN_BASE
        );

        cfg.profile = Some(DeploymentProfile::Regulated);
        assert_eq!(
            cfg.effective_erase_reserve_min_bytes(),
            ERASE_RESERVE_MIN_BASE
        );
    }

    #[test]
    fn effective_reject_cow_fs_folgt_profil_und_flag() {
        let mut cfg = LsmConfig::default();
        assert!(!cfg.effective_reject_cow_fs());

        cfg.profile = Some(DeploymentProfile::Standard);
        assert!(!cfg.effective_reject_cow_fs());

        cfg.profile = Some(DeploymentProfile::Micro);
        assert_eq!(cfg.effective_reject_cow_fs(), MICRO_REJECT_COW_FS);

        cfg.profile = Some(DeploymentProfile::Edge);
        assert!(cfg.effective_reject_cow_fs());

        cfg.profile = Some(DeploymentProfile::Regulated);
        assert!(cfg.effective_reject_cow_fs());

        cfg.profile = None;
        cfg.reject_cow_fs = true;
        assert!(cfg.effective_reject_cow_fs());
    }
}
