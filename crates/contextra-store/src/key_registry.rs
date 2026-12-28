//! Schlüsselregistratur und Epochen-Rotation für `keys.hdr` v2 (`D-215`, `D-229`, `B-573`).
//!
//! Liegt auf Crate-Wurzelebene, damit `erasure` und `lsm` ohne Aufwärtskante auf
//! [`KeyRegistry`] und die Rotationshelfer zugreifen können.

use crate::manifest::{Manifest, ManifestEdit};
use contextra_crypto::{CryptoError, SubjectKeyStore};
use contextra_types::{ContextraError, Result};
use std::num::NonZeroU64;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Registratur eines Stores mit `keys.hdr` v2 (`D-229`).
///
/// Trennt die asynchrone Rotationssperre (`rotation_lock`, nur über `.await` für
/// `anchor_pending`, Passphrasenwechsel und Widerruf) von der kurzen synchronen Sperre
/// (`store`, niemals über `.await` gehalten), damit sowohl `spawn_blocking` als auch
/// `BatchReader::open_vectors_sync` auf dem `ComputePool` und im 1-Kern-Bypass sicher
/// entschlüsseln können.
#[derive(Clone)]
pub(crate) struct KeyRegistry {
    rotation_lock: Arc<Mutex<()>>,
    store: Arc<parking_lot::Mutex<SubjectKeyStore>>,
}

impl KeyRegistry {
    pub(crate) fn new(store: SubjectKeyStore) -> Self {
        Self {
            rotation_lock: Arc::new(Mutex::new(())),
            store: Arc::new(parking_lot::Mutex::new(store)),
        }
    }

    pub(crate) fn store(&self) -> Arc<parking_lot::Mutex<SubjectKeyStore>> {
        Arc::clone(&self.store)
    }

    pub(crate) async fn lock_rotation(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.rotation_lock).lock_owned().await
    }

    /// Synchroner Erwerb von `rotation_lock` (Rang 28) für `*_sync`-Pfade außerhalb eines
    /// Tokio-Worker-Threads. Wird in M-4e mit dem Wechsel auf `parking_lot::Mutex` /
    /// `RankedMutex` durch `.lock()` ersetzt.
    #[allow(dead_code)]
    pub(crate) fn lock_rotation_sync(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.rotation_lock.blocking_lock()
    }
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ContextraError::Storage(format!("Schlüssel-Task: {e}").into()))?
}

/// Beendet eine offene Rotation synchron (erwirbt `rotation_lock`, Rang 28, synchron):
/// Epoche dauerhaft ins `MANIFEST`, erst dann die alten Schlüsselplätze nullen.
/// Ohne offene Rotation geschieht nichts.
///
/// # Errors
/// Fehler des `MANIFEST` oder der Schlüsseldateien; die Rotation bleibt dann für das nächste
/// Öffnen stehen.
// D-194 Schritt 1: Wird in M-4e von `lsm/recovery.rs` aufgerufen.
#[allow(dead_code)]
pub(crate) fn anchor_pending_sync(registry: &KeyRegistry, manifest: &Manifest) -> Result<()> {
    let _rotation = registry.lock_rotation_sync();
    anchor_pending_locked_sync(&registry.store(), manifest)
}

/// Beendet eine offene Rotation: Epoche dauerhaft ins `MANIFEST`, erst dann die alten
/// Schlüsselplätze nullen. Ohne offene Rotation geschieht nichts.
///
/// # Errors
/// Fehler des `MANIFEST` oder der Schlüsseldateien; die Rotation bleibt dann für das nächste
/// Öffnen stehen.
pub(crate) async fn anchor_pending(registry: &KeyRegistry, manifest: &Manifest) -> Result<()> {
    let _rotation = registry.lock_rotation().await;
    anchor_pending_locked(&registry.store(), manifest).await
}

/// Beendet eine offene Rotation synchron: Epoche dauerhaft ins `MANIFEST`, erst dann die alten
/// Schlüsselplätze nullen. Ohne offene Rotation geschieht nichts.
///
/// Aufrufer müssen `KeyRegistry::rotation_lock` (Rang 28) halten. `KeyRegistry::store` (Rang 81)
/// wird vor `manifest.publish_sync` (`Manifest::store`, Rang 32) stets freigegeben.
///
/// # Errors
/// Fehler des `MANIFEST` oder der Schlüsseldateien; die Rotation bleibt dann für das nächste
/// Öffnen stehen.
pub(crate) fn anchor_pending_locked_sync(
    store: &parking_lot::Mutex<SubjectKeyStore>,
    manifest: &Manifest,
) -> Result<()> {
    let epoch = {
        let mut guard = store.lock();
        guard.pending_rotation().map(|r| r.epoch_kek_id())
    };
    let Some(epoch) = epoch else {
        return Ok(());
    };
    let epoch = NonZeroU64::new(epoch)
        .ok_or_else(|| ContextraError::Internal("Schlüssel-Epoche 0".into()))?;
    manifest.publish_sync(ManifestEdit::default().epoch_kek_id(epoch))?;
    let mut guard = store.lock();
    if let Some(rotation) = guard.pending_rotation() {
        // Das `MANIFEST` mit dieser Epoche ist oben dauerhaft geworden.
        rotation
            .manifest_written(|_| Ok::<(), CryptoError>(()))?
            .overwrite_previous()?;
    }
    Ok(())
}

pub(crate) async fn anchor_pending_locked(
    store: &Arc<parking_lot::Mutex<SubjectKeyStore>>,
    manifest: &Manifest,
) -> Result<()> {
    let store = Arc::clone(store);
    let manifest = manifest.clone();
    blocking(move || anchor_pending_locked_sync(&store, &manifest)).await
}

/// Synchroner Kern zu [`revoke_targets`] (Aufrufer muss `KeyRegistry::rotation_lock`, Rang 28,
/// halten).
///
/// Beendet zuerst jede offene Rotation eines vorherigen Absturzes. War die Rotation für
/// `targets` bereits über `base_epoch` hinaus abgeschlossen, wird die aktuelle Epoche
/// idempotent ohne zweite Rotation geliefert. `KeyRegistry::store` (Rang 81) wird vor
/// `anchor_pending_locked_sync` (`Manifest::store`, Rang 32) freigegeben.
pub(crate) fn revoke_targets_locked_sync(
    store: &parking_lot::Mutex<SubjectKeyStore>,
    manifest: &Manifest,
    base_epoch: u64,
    targets: &[(contextra_crypto::KeyKind, [u8; 16])],
) -> Result<u64> {
    anchor_pending_locked_sync(store, manifest)?;

    let current_epoch = manifest.state().epoch_kek_id();
    let (new_epoch, needs_anchor) = {
        let mut guard = store.lock();
        if current_epoch > base_epoch
            && !guard.contains_any(targets)
            && guard.pending_rotation().is_none()
        {
            (current_epoch, false)
        } else {
            let rot = guard.revoke_many(targets)?;
            (rot.epoch_kek_id(), true)
        }
    };

    if needs_anchor {
        anchor_pending_locked_sync(store, manifest)?;
    }
    Ok(new_epoch)
}

/// Widerruft `targets` in einer Epochen-Rotation, verankert die neue Epoche im `MANIFEST`
/// und überschreibt die vorherigen Schlüsselplätze (`B-573`, `L-7`).
///
/// Beendet zuerst jede offene Rotation eines vorherigen Absturzes. War die Rotation für
/// `targets` bereits über `base_epoch` hinaus abgeschlossen, wird die aktuelle Epoche
/// idempotent ohne zweite Rotation geliefert.
pub(crate) async fn revoke_targets(
    registry: &KeyRegistry,
    manifest: &Manifest,
    base_epoch: u64,
    targets: &[(contextra_crypto::KeyKind, [u8; 16])],
) -> Result<u64> {
    let _rotation = registry.lock_rotation().await;
    let store = registry.store();
    let manifest = manifest.clone();
    let targets_owned = targets.to_vec();
    blocking(move || revoke_targets_locked_sync(&store, &manifest, base_epoch, &targets_owned))
        .await
}

/// Synchroner Kern zu [`ensure_hold_key`] (Aufrufer muss `KeyRegistry::rotation_lock`, Rang 28,
/// halten).
pub(crate) fn ensure_hold_key_locked_sync(
    store: &parking_lot::Mutex<SubjectKeyStore>,
    manifest: &Manifest,
    hold_id_hash: [u8; 16],
) -> Result<u64> {
    anchor_pending_locked_sync(store, manifest)?;

    let mut guard = store.lock();
    if guard.pending_rotation().is_some() {
        return Err(ContextraError::Overloaded { retry_after_ms: 50 });
    }
    guard.ensure_keys(contextra_crypto::KeyKind::Hold, &[hold_id_hash])?;
    let dek_id = guard
        .find(contextra_crypto::KeyKind::Hold, &hold_id_hash)
        .ok_or_else(|| {
            ContextraError::Internal("Hold-DEK nach ensure_keys nicht auffindbar".into())
        })?;
    Ok(u64::from(dek_id.get()))
}

/// Legt einen `KeyKind::Hold`-DEK für `hold_id_hash` synchron in `keys/subjects.kdb` an (oder
/// liefert idempotent den bestehenden) und gibt seine `KeyId` als `u64` zurück (`AP4`, `D-222`
/// Nr. 12). Erwirbt `rotation_lock` (Rang 28) synchron.
// D-194 Schritt 1: Wird in M-4e von `lsm/engine.rs` aufgerufen.
#[allow(dead_code)]
pub(crate) fn ensure_hold_key_sync(
    registry: &KeyRegistry,
    manifest: &Manifest,
    hold_id_hash: [u8; 16],
) -> Result<u64> {
    let _rotation = registry.lock_rotation_sync();
    ensure_hold_key_locked_sync(&registry.store(), manifest, hold_id_hash)
}

/// Legt einen `KeyKind::Hold`-DEK für `hold_id_hash` in `keys/subjects.kdb` an (oder liefert
/// idempotent den bestehenden) und gibt seine `KeyId` als `u64` zurück (`AP4`, `D-222` Nr. 12).
pub(crate) async fn ensure_hold_key(
    registry: &KeyRegistry,
    manifest: &Manifest,
    hold_id_hash: [u8; 16],
) -> Result<u64> {
    let _rotation = registry.lock_rotation().await;
    let store = registry.store();
    let manifest = manifest.clone();
    blocking(move || ensure_hold_key_locked_sync(&store, &manifest, hold_id_hash)).await
}

/// Synchroner Kern zu [`revoke_hold_key_if_present`] (Aufrufer muss
/// `KeyRegistry::rotation_lock`, Rang 28, halten).
///
/// `KeyRegistry::store` (Rang 81) wird vor `anchor_pending_locked_sync` (`Manifest::store`,
/// Rang 32) freigegeben.
pub(crate) fn revoke_hold_key_if_present_locked_sync(
    store: &parking_lot::Mutex<SubjectKeyStore>,
    manifest: &Manifest,
    hold_id_hash: [u8; 16],
) -> Result<()> {
    anchor_pending_locked_sync(store, manifest)?;

    let needs_anchor = {
        let mut guard = store.lock();
        if guard.pending_rotation().is_some() {
            return Err(ContextraError::Overloaded { retry_after_ms: 50 });
        }
        guard
            .revoke_many_if_present(contextra_crypto::KeyKind::Hold, &[hold_id_hash])?
            .is_some()
    };

    if needs_anchor {
        anchor_pending_locked_sync(store, manifest)?;
    }
    Ok(())
}

/// Widerruft den `KeyKind::Hold`-DEK für `hold_id_hash` synchron, sofern noch vorhanden,
/// verankert die neue Epoche im `MANIFEST` und nullt den alten Schlüsselplatz (`AP4`).
/// Erwirbt `rotation_lock` (Rang 28) synchron.
// D-194 Schritt 1: Wird in M-4e von `lsm/engine.rs` aufgerufen.
#[allow(dead_code)]
pub(crate) fn revoke_hold_key_if_present_sync(
    registry: &KeyRegistry,
    manifest: &Manifest,
    hold_id_hash: [u8; 16],
) -> Result<()> {
    let _rotation = registry.lock_rotation_sync();
    revoke_hold_key_if_present_locked_sync(&registry.store(), manifest, hold_id_hash)
}

/// Widerruft den `KeyKind::Hold`-DEK für `hold_id_hash`, sofern noch vorhanden, verankert die
/// neue Epoche im `MANIFEST` und nullt den alten Schlüsselplatz (`AP4`).
pub(crate) async fn revoke_hold_key_if_present(
    registry: &KeyRegistry,
    manifest: &Manifest,
    hold_id_hash: [u8; 16],
) -> Result<()> {
    let _rotation = registry.lock_rotation().await;
    let store = registry.store();
    let manifest = manifest.clone();
    blocking(move || revoke_hold_key_if_present_locked_sync(&store, &manifest, hold_id_hash)).await
}
