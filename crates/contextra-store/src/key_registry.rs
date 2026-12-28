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
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ContextraError::Storage(format!("Schlüssel-Task: {e}").into()))?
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

pub(crate) async fn anchor_pending_locked(
    store: &Arc<parking_lot::Mutex<SubjectKeyStore>>,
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
    manifest
        .publish(ManifestEdit::default().epoch_kek_id(epoch))
        .await?;
    let store = Arc::clone(store);
    blocking(move || {
        let mut guard = store.lock();
        if let Some(rotation) = guard.pending_rotation() {
            // Das `MANIFEST` mit dieser Epoche ist oben dauerhaft geworden.
            rotation
                .manifest_written(|_| Ok::<(), CryptoError>(()))?
                .overwrite_previous()?;
        }
        Ok(())
    })
    .await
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
    anchor_pending_locked(&store, manifest).await?;

    let current_epoch = manifest.state().epoch_kek_id();
    let store_for_revoke = Arc::clone(&store);
    let targets_owned = targets.to_vec();
    let (new_epoch, needs_anchor) = blocking(move || {
        let mut guard = store_for_revoke.lock();
        if current_epoch > base_epoch
            && !guard.contains_any(&targets_owned)
            && guard.pending_rotation().is_none()
        {
            return Ok((current_epoch, false));
        }
        let rot = guard.revoke_many(&targets_owned)?;
        let epoch = rot.epoch_kek_id();
        Ok((epoch, true))
    })
    .await?;

    if needs_anchor {
        anchor_pending_locked(&store, manifest).await?;
    }
    Ok(new_epoch)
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
    anchor_pending_locked(&store, manifest).await?;

    let store_for_ensure = Arc::clone(&store);
    blocking(move || {
        let mut guard = store_for_ensure.lock();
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
    })
    .await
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
    anchor_pending_locked(&store, manifest).await?;

    let store_for_revoke = Arc::clone(&store);
    let needs_anchor = blocking(move || {
        let mut guard = store_for_revoke.lock();
        if guard.pending_rotation().is_some() {
            return Err(ContextraError::Overloaded { retry_after_ms: 50 });
        }
        match guard.revoke_many_if_present(contextra_crypto::KeyKind::Hold, &[hold_id_hash])? {
            Some(_pending) => Ok(true),
            None => Ok(false),
        }
    })
    .await?;

    if needs_anchor {
        anchor_pending_locked(&store, manifest).await?;
    }
    Ok(())
}
