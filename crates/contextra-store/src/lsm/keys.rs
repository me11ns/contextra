//! Schlüssel des Stores beim Öffnen, Passphrasenwechsel und Übernahme (`D-215`, `D-229`,
//! `B-573`).
//!
//! Neue verschlüsselte Stores führen die Registratur [`SubjectKeyStore`] (`keys.hdr` v2,
//! `keys/subjects.kdb`); ihr Store-DEK verschlüsselt Dateien und WAL. Bestände mit `keys.hdr`
//! v1 öffnen unverändert und werden **nicht** automatisch übernommen: Das geschieht nur über
//! [`LsmStorage::migrate_keys_v1`].
//!
//! Die Epoche jeder Rotation steht zuerst in `keys.hdr`, dann im `MANIFEST`; erst danach werden
//! die alten Schlüsselplätze genullt. Ein Absturz dazwischen wird beim nächsten Öffnen beendet.
//! Argon2id und Schlüssel-I/O laufen auf dem Blocking-Pool.

use super::{LsmConfig, LsmStorage};
use crate::manifest::{v3, ManifestAccess, ManifestEdit, StoreOpenKind};
use contextra_crypto::{
    inspect_keys_header, CryptoError, KdfParams, KeyContext, KeyManager, KeysHeaderKind,
    NoAnchoredEpoch, SecretString, SubjectKeyStore,
};
use contextra_types::{ContextraError, DeploymentProfile, Result};
use std::path::Path;
use std::sync::Arc;

pub(crate) use crate::key_registry::{
    anchor_pending, anchor_pending_locked, blocking, ensure_hold_key, revoke_hold_key_if_present,
    KeyRegistry,
};
// D-194 Schritt 1: Synchrone Re-Exports werden in M-4e von `recovery.rs`/`engine.rs` verdrahtet.
#[allow(unused_imports)]
pub(crate) use crate::key_registry::{
    anchor_pending_sync, ensure_hold_key_sync, revoke_hold_key_if_present_sync,
};

/// Ergebnis des Öffnens eines verschlüsselten Stores.
pub(super) struct StoreKeys {
    pub(super) key_manager: Arc<KeyManager>,
    /// `None` bei einem Bestand mit `keys.hdr` v1.
    pub(super) registry: Option<KeyRegistry>,
    /// Kennung, die `keys.hdr` v2 schon trägt; ein neues `MANIFEST` muss sie übernehmen.
    pub(super) store_id: Option<[u8; 16]>,
}

/// Öffnet die Schlüssel des Stores oder legt sie in einem frischen Verzeichnis an (synchroner
/// Kern zu [`open_or_create`]).
///
/// Nur unter der Verzeichnissperre und nach der Vorprüfung aufrufen. Verschlüsselter Store ohne
/// `keys.hdr` ⇒ `UnsupportedStoreVersion` (`D-92`), ohne Schreibzugriff.
///
/// # Errors
/// `InvalidInput` bei falscher Passphrase; `Crypto` bei fremden, beschädigten oder
/// zurückgespielten Schlüsseldateien.
// D-194 Schritt 1: Wird in M-4e von `lsm/recovery.rs` aufgerufen.
#[allow(dead_code)]
pub(super) fn open_or_create_sync(
    config: &LsmConfig,
    passphrase: &SecretString,
    open_kind: StoreOpenKind,
) -> Result<StoreKeys> {
    let store_io = &config.env.io;
    let dir = &config.path;
    let pristine = super::recovery::directory_is_pristine_sync(store_io, dir)?;
    let mut new_id = [0u8; 16];
    config.env.entropy.fill_key_bytes(&mut new_id)?;
    let boot_epoch = config.env.clock.now_unix_nanos();
    let keys = open_or_create_from_parts(
        store_io,
        dir,
        config.profile,
        passphrase,
        open_kind,
        pristine,
        new_id,
        boot_epoch,
    )?;
    // Die Einträge müssen dauerhaft sein, bevor etwas verschlüsselt geschrieben wird.
    store_io.sync_dir_blocking(dir)?;
    Ok(keys)
}

/// Gemeinsamer synchroner Kern für [`open_or_create`] und [`open_or_create_sync`].
#[allow(clippy::too_many_arguments)]
fn open_or_create_from_parts(
    store_io: &crate::io_seam::StoreIo,
    dir: &Path,
    profile: Option<DeploymentProfile>,
    passphrase: &SecretString,
    open_kind: StoreOpenKind,
    pristine: bool,
    new_id: [u8; 16],
    boot_epoch: u64,
) -> Result<StoreKeys> {
    let vfs = Arc::clone(store_io.vfs());
    let identity = v3::peek_key_identity(vfs.as_ref(), dir)?;
    let anchored = identity.map_or(0, |i| i.epoch_kek_id);
    let context = |store_id| KeyContext {
        store_id,
        boot_epoch,
        profile: profile.unwrap_or(DeploymentProfile::Standard),
    };
    match inspect_keys_header(vfs.as_ref(), dir)? {
        Some(KeysHeaderKind::V1) => {
            // Eine zurückgespielte v1-Datei darf die Registratur nicht umgehen.
            if anchored != 0 {
                return Err(CryptoError::IntegrityViolation.into());
            }
            let km = KeyManager::unlock(vfs.as_ref(), dir, passphrase)?;
            Ok(StoreKeys {
                key_manager: Arc::new(km),
                registry: None,
                store_id: None,
            })
        }
        Some(KeysHeaderKind::V2 { store_id, .. }) => {
            // Das `MANIFEST` führt; ohne eines (Absturz beim Anlegen) die Kopfdatei.
            let id = identity.map_or(store_id, |i| i.store_id);
            let registry = SubjectKeyStore::open(vfs, dir, context(id), passphrase, anchored)?;
            with_registry(registry, id)
        }
        None => {
            let unanchored = NoAnchoredEpoch::from_manifest(anchored);
            if open_kind != StoreOpenKind::Fresh || !pristine {
                return Err(ContextraError::UnsupportedStoreVersion {
                    found: "verschlüsselter Store ohne keys.hdr".into(),
                });
            }
            let params = profile.map_or(KdfParams::DEFAULT, KdfParams::for_profile);
            let registry = SubjectKeyStore::create(
                vfs,
                dir,
                context(new_id),
                passphrase,
                &params,
                unanchored,
            )?;
            with_registry(registry, new_id)
        }
    }
}

/// Öffnet die Schlüssel des Stores oder legt sie in einem frischen Verzeichnis an.
///
/// Nur unter der Verzeichnissperre und nach der Vorprüfung aufrufen. Verschlüsselter Store ohne
/// `keys.hdr` ⇒ `UnsupportedStoreVersion` (`D-92`), ohne Schreibzugriff.
///
/// # Errors
/// `InvalidInput` bei falscher Passphrase; `Crypto` bei fremden, beschädigten oder
/// zurückgespielten Schlüsseldateien.
pub(super) async fn open_or_create(
    config: &LsmConfig,
    passphrase: Arc<SecretString>,
    open_kind: StoreOpenKind,
) -> Result<StoreKeys> {
    let store_io = config.env.io.clone();
    let dir = config.path.clone();
    let profile = config.profile;
    let pristine = super::recovery::directory_is_pristine(&store_io, &dir).await?;
    let mut new_id = [0u8; 16];
    config.env.entropy.fill_key_bytes(&mut new_id)?;
    let boot_epoch = config.env.clock.now_unix_nanos();

    let keys = blocking(move || {
        open_or_create_from_parts(
            &store_io,
            &dir,
            profile,
            &passphrase,
            open_kind,
            pristine,
            new_id,
            boot_epoch,
        )
    })
    .await?;
    // Die Einträge müssen dauerhaft sein, bevor etwas verschlüsselt geschrieben wird.
    config.env.io.sync_dir(&config.path).await?;
    Ok(keys)
}

fn with_registry(registry: SubjectKeyStore, store_id: [u8; 16]) -> Result<StoreKeys> {
    let key_manager = Arc::new(registry.store_key_manager()?);
    Ok(StoreKeys {
        key_manager,
        registry: Some(KeyRegistry::new(registry)),
        store_id: Some(store_id),
    })
}

impl LsmStorage {
    /// Wechselt die Passphrase eines verschlüsselten Stores. Nutzdaten bleiben unberührt.
    ///
    /// Mit Registratur wechseln Salt und Epoch-KEK; die Epoche steht danach im `MANIFEST` und
    /// der alte Schlüsselplatz ist genullt. Ein Bestand mit `keys.hdr` v1 verpackt nur seinen
    /// DEK neu.
    ///
    /// # Errors
    /// `InvalidInput` bei falscher alter oder leerer neuer Passphrase (dann ist nichts
    /// geändert); `DurabilityOutcomeUnknown`, wenn `keys.hdr` schon geschrieben sein kann, der
    /// Wechsel aber nicht abgeschlossen ist. Dann gilt beim nächsten Öffnen genau eine der
    /// beiden Passphrasen.
    pub async fn change_passphrase(&self, old: SecretString, new: SecretString) -> Result<()> {
        self.ensure_open()?;
        let Some(registry) = &self.key_registry else {
            let vfs = Arc::clone(self.vfs());
            let dir = self.config.path.clone();
            return blocking(move || {
                Ok(KeyManager::change_passphrase(
                    vfs.as_ref(),
                    &dir,
                    &old,
                    new,
                )?)
            })
            .await;
        };
        // Rest eines früheren Wechsels zuerst, sonst nimmt die Registratur nichts an.
        let _rotation = registry.lock_rotation().await;
        let store = registry.store();
        anchor_pending_locked(&store, &self.manifest).await?;
        let store_for_change = Arc::clone(&store);
        blocking(move || {
            let mut guard = store_for_change.lock();
            guard.verify_passphrase(&old)?;
            match guard.change_passphrase(&new) {
                Ok(_pending) => Ok(()),
                Err(e @ CryptoError::InvalidInput(_)) => Err(e.into()),
                Err(e) => Err(outcome_unknown(&e)),
            }
        })
        .await?;
        anchor_pending_locked(&store, &self.manifest)
            .await
            .map_err(|e| outcome_unknown(&e))
    }

    /// Übernimmt einen Bestand mit `keys.hdr` v1 in die Registratur (`D-215`): Der alte DEK wird
    /// Store-DEK. **Wird von keinem Produktweg aufgerufen**, weil der Sicherungsweg noch nicht
    /// entschieden ist (`D-229`). Vorher das Datenverzeichnis sichern; danach lehnen ältere
    /// Programmstände den Store ab. Das nächste Öffnen verankert die Epoche.
    ///
    /// # Errors
    /// `InvalidInput` ohne Passphrase oder bei falscher; `AlreadyLocked`, solange der Store offen
    /// ist; `UnsupportedStoreVersion` ohne Bestand mit v1; `Crypto` bei verändertem `MANIFEST`.
    pub async fn migrate_keys_v1(config: LsmConfig) -> Result<()> {
        let Some(passphrase) = config.encryption_passphrase.clone() else {
            return Err(ContextraError::invalid_input(
                "Übernahme braucht die Passphrase",
            ));
        };
        let no_v1 = || ContextraError::UnsupportedStoreVersion {
            found: "kein Bestand mit keys.hdr v1".into(),
        };
        let store_io = config.env.io.clone();
        if super::recovery::preflight(&config, &store_io).await? != StoreOpenKind::Existing {
            return Err(no_v1());
        }
        let _lock = super::lifetime::acquire_dir_lock(
            &config.path,
            config.durability_mode,
            config.dir_lock_wait,
            config.env.clock.as_ref(),
        )
        .await?;
        let boot_epoch = config.env.clock.now_unix_nanos();
        let profile = config.profile.unwrap_or(DeploymentProfile::Standard);
        let clock = Arc::clone(&config.env.clock);
        let dir = config.path.clone();
        let store_io_for_manifest = store_io.clone();
        let access = blocking(move || {
            let vfs = Arc::clone(store_io.vfs());
            if inspect_keys_header(vfs.as_ref(), &dir)? != Some(KeysHeaderKind::V1) {
                return Err(no_v1());
            }
            // Kennung und Epoche erst glauben, wenn der MAC mit dem alten DEK stimmt.
            let km = KeyManager::unlock(vfs.as_ref(), &dir, &passphrase)?;
            let access = ManifestAccess::new(store_io.clone(), &dir, clock, Some(&km))?;
            v3::load(vfs.as_ref(), &dir, access.mac_key.as_ref())?.ok_or_else(no_v1)?;
            let identity = v3::peek_key_identity(vfs.as_ref(), &dir)?.ok_or_else(no_v1)?;
            let context = KeyContext {
                store_id: identity.store_id,
                boot_epoch,
                profile,
            };
            SubjectKeyStore::migrate_v1(vfs, &dir, context, &passphrase, identity.epoch_kek_id)?;
            store_io.vfs().sync_dir(Path::new(&dir))?;
            Ok(access)
        })
        .await?;
        // Im `MANIFEST` nur `INCOMPAT_DOC_DEK` setzen — niemals `INCOMPAT_SEALED_SINCE_GENESIS`,
        // damit bestehende Klartext-Records des v1-Bestands weiterhin lesbar bleiben (`AP3-8`).
        let manifest = access.open().await?;
        manifest
            .publish(ManifestEdit::default().enable_doc_dek())
            .await?;
        store_io_for_manifest.sync_dir(&config.path).await?;
        Ok(())
    }
}

fn outcome_unknown(error: &dyn std::fmt::Display) -> ContextraError {
    ContextraError::DurabilityOutcomeUnknown {
        reason: format!("Passphrasenwechsel nicht abgeschlossen: {error}").into(),
    }
}
