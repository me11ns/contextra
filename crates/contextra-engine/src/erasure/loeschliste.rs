//! # Modul: erasure::loeschliste
//!
//! **Zweck:** Store an die Löschliste außerhalb des `data_dir` binden und jede Löschung vor
//! ihrer Ausführung dort vermerken (`B-782`, `D-193`, `D-242` Nr. 3). Den Nachlauf beim
//! Öffnen führt `engine::nachlauf` aus.
//!
//! ## Reihenfolge
//! Vermerk dauerhaft, dann Ausführung, dann Stand. Ein Absturz dazwischen lässt den Stand
//! zurück; der Nachlauf holt die Löschung nach. Er ist deshalb wiederholbar.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contextra_crypto::InstallKey;
use contextra_ports::Vfs;
use contextra_store::erasure::loeschliste::{
    Eintrag, Hash, Loeschliste, Loeschung, Stand, STAND_DATEI,
};
use contextra_store::LsmStorage;
use contextra_types::{
    encode_hex, CollectionName, ContextraError, DeploymentProfile, DocKey, Result, TenantId,
};
use parking_lot::Mutex;

use super::driver::{keyed_id, ErasureDriver};
use crate::EngineConfig;

/// Datei, an der ein vorhandener Bestand erkannt wird.
const BESTAND: &str = "MANIFEST";

pub(crate) fn col_hash(key: &InstallKey, name: &CollectionName) -> Result<Hash> {
    keyed_id(key, &format!("loeschliste/col/{}", name.as_str()))
}

pub(crate) fn dok_hash(key: &InstallKey, doc_key: &DocKey) -> Result<Hash> {
    keyed_id(
        key,
        &format!("loeschliste/dok/{}", encode_hex(doc_key.as_bytes())),
    )
}

/// Was vor dem Öffnen des Stores feststeht.
pub(crate) struct Plan {
    pfad: PathBuf,
    data_dir: PathBuf,
}

fn abgelehnt(grund: String) -> ContextraError {
    ContextraError::PolicyViolation(grund.into())
}

/// Absoluter Pfad mit aufgelösten Verweisen, soweit er schon existiert.
fn aufgeloest(pfad: &Path) -> Result<PathBuf> {
    let absolut = std::path::absolute(pfad).map_err(ContextraError::Io)?;
    for vorfahr in absolut.ancestors() {
        if vorfahr.try_exists().map_err(ContextraError::Io)? {
            let echt = vorfahr.canonicalize().map_err(ContextraError::Io)?;
            return Ok(match absolut.strip_prefix(vorfahr) {
                Ok(rest) if !rest.as_os_str().is_empty() => echt.join(rest),
                _ => echt,
            });
        }
    }
    Ok(absolut)
}

/// Prüft, ob der Store geöffnet werden darf, bevor er irgendetwas anlegt oder liest.
///
/// `None`: Es gibt keine Löschliste, und keine ist verlangt.
///
/// # Fehler
/// `PolicyViolation`, wenn eine verlangte oder an den Store gebundene Liste fehlt oder im
/// `data_dir` liegt; `Storage` bei beschädigtem Stand.
pub(crate) fn pruefen(config: &EngineConfig) -> Result<Option<Plan>> {
    let data_dir = &config.lsm.path;
    let vfs = config.lsm.env.io.vfs();
    let stand = Stand::lesen(vfs.as_ref(), data_dir)?;
    let verlangt =
        config.require_deletion_list || config.lsm.profile == Some(DeploymentProfile::Regulated);
    let Some(pfad) = config
        .deletion_list
        .clone()
        .or_else(|| stand.as_ref().map(|s| s.pfad.clone()))
    else {
        if verlangt {
            return Err(abgelehnt(
                "Löschliste fehlt: Regulated und Server öffnen nur mit einer Löschliste \
                 außerhalb des Datenverzeichnisses (B-782)"
                    .into(),
            ));
        }
        return Ok(None);
    };
    let pfad = aufgeloest(&pfad)?;
    if pfad.starts_with(aufgeloest(data_dir)?) {
        return Err(abgelehnt(format!(
            "Löschliste {} muss außerhalb des Datenverzeichnisses liegen",
            pfad.display()
        )));
    }
    if !config.recreate_deletion_list
        && !vfs.exists(&pfad)?
        && (stand.is_some() || (verlangt && vfs.exists(&data_dir.join(BESTAND))?))
    {
        return Err(abgelehnt(format!(
            "Löschliste {} fehlt: Ohne sie kämen nach einer Rücksicherung gelöschte Daten zurück. \
             Liste wiederherstellen oder den Verlust ausdrücklich übergehen (neue Liste)",
            pfad.display()
        )));
    }
    Ok(Some(Plan {
        pfad,
        data_dir: data_dir.clone(),
    }))
}

struct Innen {
    liste: Loeschliste,
    stand: Stand,
}

/// An den offenen Store gebundene Liste.
#[derive(Clone)]
pub(crate) struct Bindung {
    innen: Arc<Mutex<Innen>>,
    vfs: Arc<dyn Vfs>,
    data_dir: PathBuf,
}

/// Öffnet oder begründet die Liste und liefert die Einträge, die dem Bestand fehlen.
///
/// # Fehler
/// `Storage` bei beschädigter, abgeschnittener oder fremder Liste, `PolicyViolation`, wenn
/// Stand und Liste nicht zusammengehören.
pub(crate) fn binden(plan: Plan, storage: &LsmStorage) -> Result<(Bindung, Vec<(u64, Eintrag)>)> {
    let Plan { pfad, data_dir } = plan;
    let vfs = Arc::clone(storage.vfs());
    let store_id = storage.store_id();
    let stand = Stand::lesen(vfs.as_ref(), &data_dir)?;
    let zeit_ms = storage.clock().now_unix_nanos() / 1_000_000;
    let (liste, eintraege, stand) = match Loeschliste::oeffnen(Arc::clone(&vfs), &pfad, store_id)? {
        Some((liste, eintraege)) => {
            if let Some(alt) = &stand {
                if alt.liste_id != liste.id() {
                    return Err(abgelehnt(format!(
                            "{} ist nicht die Löschliste dieses Stores ({STAND_DATEI} nennt eine andere)",
                            pfad.display()
                        )));
                }
                if alt.bis > liste.anzahl() {
                    return Err(abgelehnt(format!(
                        "Löschliste {} ist veraltet oder abgeschnitten: Der Bestand kennt {} \
                             Einträge, sie {}",
                        pfad.display(),
                        alt.bis,
                        liste.anzahl()
                    )));
                }
            }
            let (bis, offen) = stand.map_or((0, BTreeSet::new()), |s| (s.bis, s.offen));
            let stand = Stand {
                liste_id: liste.id(),
                bis,
                offen,
                pfad,
            };
            (liste, eintraege, stand)
        }
        None => {
            let mut seed = store_id.to_vec();
            seed.extend_from_slice(&storage.clock().now_unix_nanos().to_le_bytes());
            seed.extend_from_slice(&std::process::id().to_le_bytes());
            let mut liste_id = [0; 16];
            blake3::Hasher::new()
                .update(&seed)
                .finalize_xof()
                .fill(&mut liste_id);
            let mut liste = Loeschliste::anlegen(Arc::clone(&vfs), &pfad, store_id, liste_id)?;
            if stand.is_some() {
                tracing::warn!(
                    liste = %pfad.display(),
                    "Löschliste ausdrücklich neu begonnen: frühere Löschungen fehlen darin"
                );
                liste.anhaengen(&Eintrag {
                    zeit_ms,
                    tenant: 0,
                    was: Loeschung::NeuBegonnen,
                })?;
            }
            let stand = Stand {
                liste_id,
                bis: liste.anzahl(),
                offen: BTreeSet::new(),
                pfad,
            };
            (liste, Vec::new(), stand)
        }
    };
    let fehlend = (1u64..)
        .zip(eintraege)
        .filter(|(nr, _)| *nr > stand.bis || stand.offen.contains(nr))
        .collect();
    let bindung = Bindung {
        innen: Arc::new(Mutex::new(Innen { liste, stand })),
        vfs,
        data_dir,
    };
    Ok((bindung, fehlend))
}

impl Bindung {
    /// Schreibt den Stand nach dem Nachlauf; `offen` blieb unbestätigt.
    pub(crate) fn nachgeholt(&self, offen: BTreeSet<u64>) -> Result<()> {
        let mut innen = self.innen.lock();
        innen.stand.bis = innen.liste.anzahl();
        innen.stand.offen = offen;
        innen.stand.schreiben(self.vfs.as_ref(), &self.data_dir)
    }

    async fn blockierend<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || f(&this))
            .await
            .map_err(|e| {
                ContextraError::Internal(format!("Löschliste: Aufgabe gescheitert: {e}").into())
            })?
    }
}

impl ErasureDriver {
    /// Vermerkt `was` dauerhaft, bevor es ausgeführt wird. `None`: keine Liste gebunden.
    pub(crate) async fn vermerken(
        &self,
        storage: &LsmStorage,
        tenant: TenantId,
        was: Loeschung,
    ) -> Result<Option<u64>> {
        let Some(bindung) = self.liste.get() else {
            return Ok(None);
        };
        let eintrag = Eintrag {
            zeit_ms: storage.clock().now_unix_nanos() / 1_000_000,
            tenant: tenant.as_u64(),
            was,
        };
        bindung
            .blockierend(move |b| {
                let mut innen = b.innen.lock();
                let nr = innen.liste.anhaengen(&eintrag)?;
                innen.stand.bis = nr;
                innen.stand.offen.insert(nr);
                Ok(Some(nr))
            })
            .await
    }

    /// Hält im `data_dir` fest, dass Eintrag `nr` ausgeführt ist.
    pub(crate) async fn bestaetigen(&self, nr: Option<u64>) -> Result<()> {
        let (Some(bindung), Some(nr)) = (self.liste.get(), nr) else {
            return Ok(());
        };
        bindung
            .blockierend(move |b| {
                let mut innen = b.innen.lock();
                innen.stand.offen.remove(&nr);
                innen.stand.schreiben(b.vfs.as_ref(), &b.data_dir)
            })
            .await
    }

    /// Bestätigt Eintrag `nr`, wenn `ergebnis` feststeht: ausgeführt oder ohne Wirkung
    /// abgewiesen. Ein unklarer Ausgang bleibt offen und wird beim Öffnen nachgeholt.
    pub(crate) async fn abschliessen<T>(&self, nr: Option<u64>, ergebnis: Result<T>) -> Result<T> {
        match ergebnis {
            Ok(wert) => {
                self.bestaetigen(nr).await?;
                Ok(wert)
            }
            Err(e) => {
                if ohne_wirkung(&e) {
                    self.bestaetigen(nr).await?;
                }
                Err(e)
            }
        }
    }
}

/// Fehler, nach denen nichts gelöscht wurde.
pub(crate) fn ohne_wirkung(e: &ContextraError) -> bool {
    matches!(
        e,
        ContextraError::NotFound(_)
            | ContextraError::Conflict(_)
            | ContextraError::InvalidInput(_)
            | ContextraError::PolicyViolation(_)
    )
}
