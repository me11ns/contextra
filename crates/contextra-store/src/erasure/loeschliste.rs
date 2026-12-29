//! # Modul: loeschliste
//!
//! **Zweck:** Dateiformat der Löschliste außerhalb des `data_dir` und des Nachlaufstands darin
//! (`B-782`, `D-193`, `D-242` Nr. 3).
//!
//! Die Liste enthält keine Inhalte, nur Art, Zeit, Mandant, geschlüsselte Hashes, Slotnummern
//! und `hold_id`. Ihr Format ist eigenständig versioniert (`D-243` Nr. 5) und hängt an keinem
//! Format des Stores.
//!
//! Aufbau beider Dateien: Magie, Version, Rumpf, BLAKE3 über alles davor. Jedes Schreiben
//! ersetzt die Datei atomar (Temp, `fsync`, `rename`, `fsync` des Verzeichnisses). Es gibt
//! deshalb keinen legitimen halben Eintrag: Jede Abweichung heißt beschädigt oder
//! abgeschnitten und wird nie stillschweigend gekürzt.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contextra_ports::Vfs;
use contextra_types::{ContextraError, Result};

/// Dateiname des Nachlaufstands im `data_dir`.
pub const STAND_DATEI: &str = "loeschliste.stand";

const LISTE_MAGIE: &[u8; 8] = b"CXLOESCH";
const STAND_MAGIE: &[u8; 8] = b"CXLSTAND";
const VERSION: u16 = 1;
const PRUEFSUMME: usize = 32;

/// Geschlüsselter Hash eines Dokumentschlüssels oder Collection-Namens.
pub type Hash = [u8; 16];

/// Was gelöscht oder gehalten wurde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loeschung {
    /// Dokumente einer Collection. `behalte`: Ableitungen bleiben und verlieren den Verweis.
    Dokumente {
        col: Hash,
        behalte: bool,
        dokumente: Vec<Hash>,
    },
    /// Einzelne Chunk-Slots einer Generation.
    Slots {
        col: Hash,
        gen: u64,
        slots: Vec<u32>,
    },
    /// Eine ganze Collection.
    Sammlung { col: Hash },
    /// Der ganze Mandant.
    Mandant,
    /// Legal Hold gesetzt.
    Halten {
        col: Hash,
        dokument: Hash,
        hold_id: String,
    },
    /// Legal Hold aufgehoben.
    Freigeben {
        col: Hash,
        dokument: Hash,
        hold_id: String,
    },
    /// Die Liste wurde ausdrücklich neu begonnen; frühere Einträge fehlen (Protokoll).
    NeuBegonnen,
}

/// Ein Eintrag der Liste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eintrag {
    /// Unix-Zeit in Millisekunden.
    pub zeit_ms: u64,
    pub tenant: u64,
    pub was: Loeschung,
}

/// Geöffnete Löschliste. Die laufende Nummer eines Eintrags ist seine Position ab 1.
pub struct Loeschliste {
    vfs: Arc<dyn Vfs>,
    pfad: PathBuf,
    /// Datei ohne Prüfsumme.
    rumpf: Vec<u8>,
    liste_id: Hash,
    anzahl: u64,
}

fn defekt(pfad: &Path, was: &str) -> ContextraError {
    ContextraError::Storage(
        format!(
            "Löschliste oder Stand {} ist beschädigt oder abgeschnitten: {was}",
            pfad.display()
        )
        .into(),
    )
}

fn elternverzeichnis(pfad: &Path) -> &Path {
    match pfad.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn schreiben(vfs: &dyn Vfs, pfad: &Path, rumpf: &[u8]) -> Result<()> {
    let mut bytes = rumpf.to_vec();
    bytes.extend_from_slice(blake3::hash(rumpf).as_bytes());
    vfs.write_atomic_private(pfad, &bytes)?;
    vfs.sync_dir(elternverzeichnis(pfad))
}

/// Liest eine Datei und prüft Magie, Version und Prüfsumme; liefert den Inhalt dahinter.
fn lesen(vfs: &dyn Vfs, pfad: &Path, magie: &[u8; 8]) -> Result<Option<Vec<u8>>> {
    if !vfs.exists(pfad)? {
        return Ok(None);
    }
    let mut bytes = vfs.read(pfad)?;
    let Some(ende) = bytes.len().checked_sub(PRUEFSUMME) else {
        return Err(defekt(pfad, "zu kurz"));
    };
    let (rumpf, summe) = bytes.split_at(ende);
    if blake3::hash(rumpf).as_bytes().as_slice() != summe {
        return Err(defekt(pfad, "Prüfsumme falsch"));
    }
    bytes.truncate(ende);
    let mut leser = Leser { rest: &bytes, pfad };
    if leser.feld::<8>()? != *magie {
        return Err(defekt(pfad, "unbekannte Magie"));
    }
    let version = u16::from_le_bytes(leser.feld()?);
    if version != VERSION {
        return Err(ContextraError::Storage(
            format!(
                "{}: Löschlistenformat {version} wird nicht unterstützt",
                pfad.display()
            )
            .into(),
        ));
    }
    Ok(Some(leser.rest.to_vec()))
}

struct Leser<'a> {
    rest: &'a [u8],
    pfad: &'a Path,
}

impl<'a> Leser<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let (kopf, rest) = self
            .rest
            .split_at_checked(n)
            .ok_or_else(|| defekt(self.pfad, "Feld reicht über das Ende"))?;
        self.rest = rest;
        Ok(kopf)
    }

    fn feld<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.feld()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.feld()?))
    }

    /// Länge und Elemente; die Länge wird vor dem Belegen gegen den Rest geprüft.
    fn anzahl(&mut self, je: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.checked_mul(je).is_none_or(|b| b > self.rest.len()) {
            return Err(defekt(self.pfad, "Anzahl reicht über das Ende"));
        }
        Ok(n)
    }

    fn text(&mut self) -> Result<String> {
        let n = self.anzahl(1)?;
        String::from_utf8(self.bytes(n)?.to_vec())
            .map_err(|e| defekt(self.pfad, &format!("Text nicht UTF-8: {e}")))
    }
}

fn laenge(out: &mut Vec<u8>, n: usize) -> Result<()> {
    let n = u32::try_from(n)
        .map_err(|e| ContextraError::InvalidInput(format!("Löschliste: zu groß: {e}").into()))?;
    out.extend_from_slice(&n.to_le_bytes());
    Ok(())
}

fn kodieren(eintrag: &Eintrag) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(&eintrag.zeit_ms.to_le_bytes());
    out.extend_from_slice(&eintrag.tenant.to_le_bytes());
    match &eintrag.was {
        Loeschung::Dokumente {
            col,
            behalte,
            dokumente,
        } => {
            out.push(1);
            out.extend_from_slice(col);
            out.push(u8::from(*behalte));
            laenge(&mut out, dokumente.len())?;
            dokumente.iter().for_each(|d| out.extend_from_slice(d));
        }
        Loeschung::Slots { col, gen, slots } => {
            out.push(2);
            out.extend_from_slice(col);
            out.extend_from_slice(&gen.to_le_bytes());
            laenge(&mut out, slots.len())?;
            slots
                .iter()
                .for_each(|s| out.extend_from_slice(&s.to_le_bytes()));
        }
        Loeschung::Sammlung { col } => {
            out.push(3);
            out.extend_from_slice(col);
        }
        Loeschung::Mandant => out.push(4),
        Loeschung::Halten {
            col,
            dokument,
            hold_id,
        }
        | Loeschung::Freigeben {
            col,
            dokument,
            hold_id,
        } => {
            out.push(if matches!(eintrag.was, Loeschung::Halten { .. }) {
                5
            } else {
                6
            });
            out.extend_from_slice(col);
            out.extend_from_slice(dokument);
            laenge(&mut out, hold_id.len())?;
            out.extend_from_slice(hold_id.as_bytes());
        }
        Loeschung::NeuBegonnen => out.push(7),
    }
    Ok(out)
}

fn dekodieren(leser: &mut Leser<'_>) -> Result<Eintrag> {
    let zeit_ms = leser.u64()?;
    let tenant = leser.u64()?;
    let [art] = leser.feld::<1>()?;
    let was = match art {
        1 => {
            let col = leser.feld()?;
            let [behalte] = leser.feld::<1>()?;
            let n = leser.anzahl(16)?;
            let dokumente = (0..n).map(|_| leser.feld()).collect::<Result<_>>()?;
            Loeschung::Dokumente {
                col,
                behalte: behalte != 0,
                dokumente,
            }
        }
        2 => {
            let col = leser.feld()?;
            let gen = leser.u64()?;
            let n = leser.anzahl(4)?;
            let slots = (0..n).map(|_| leser.u32()).collect::<Result<_>>()?;
            Loeschung::Slots { col, gen, slots }
        }
        3 => Loeschung::Sammlung { col: leser.feld()? },
        4 => Loeschung::Mandant,
        5 => Loeschung::Halten {
            col: leser.feld()?,
            dokument: leser.feld()?,
            hold_id: leser.text()?,
        },
        6 => Loeschung::Freigeben {
            col: leser.feld()?,
            dokument: leser.feld()?,
            hold_id: leser.text()?,
        },
        7 => Loeschung::NeuBegonnen,
        other => {
            return Err(defekt(
                leser.pfad,
                &format!("unbekannte Eintragsart {other}"),
            ))
        }
    };
    Ok(Eintrag {
        zeit_ms,
        tenant,
        was,
    })
}

impl Loeschliste {
    /// Öffnet die Liste des Stores `store_id` samt Einträgen. `None`: Es gibt keine Datei.
    ///
    /// # Fehler
    /// `Storage` bei beschädigter oder abgeschnittener Datei, unbekanntem Format oder einer
    /// Liste eines anderen Stores; I/O-Fehler.
    pub fn oeffnen(
        vfs: Arc<dyn Vfs>,
        pfad: &Path,
        store_id: Hash,
    ) -> Result<Option<(Self, Vec<Eintrag>)>> {
        let Some(inhalt) = lesen(vfs.as_ref(), pfad, LISTE_MAGIE)? else {
            return Ok(None);
        };
        let mut leser = Leser {
            rest: &inhalt,
            pfad,
        };
        if leser.feld::<16>()? != store_id {
            return Err(ContextraError::Storage(
                format!(
                    "{}: Löschliste gehört zu einem anderen Store",
                    pfad.display()
                )
                .into(),
            ));
        }
        let liste_id = leser.feld()?;
        let roh = leser.rest;
        let mut eintraege = Vec::new();
        while !leser.rest.is_empty() {
            eintraege.push(dekodieren(&mut leser)?);
        }
        let mut rumpf = kopf(store_id, liste_id);
        rumpf.extend_from_slice(roh);
        let liste = Self {
            vfs,
            pfad: pfad.to_path_buf(),
            rumpf,
            liste_id,
            anzahl: eintraege.len() as u64,
        };
        Ok(Some((liste, eintraege)))
    }

    /// Legt eine leere Liste an und ersetzt eine vorhandene Datei.
    ///
    /// # Fehler
    /// I/O-Fehler.
    pub fn anlegen(vfs: Arc<dyn Vfs>, pfad: &Path, store_id: Hash, liste_id: Hash) -> Result<Self> {
        let rumpf = kopf(store_id, liste_id);
        vfs.create_dir_all(elternverzeichnis(pfad))?;
        schreiben(vfs.as_ref(), pfad, &rumpf)?;
        Ok(Self {
            vfs,
            pfad: pfad.to_path_buf(),
            rumpf,
            liste_id,
            anzahl: 0,
        })
    }

    /// Hängt `eintrag` an und liefert seine Nummer. Bei der Rückkehr sind Datei und
    /// Verzeichnis dauerhaft.
    ///
    /// # Fehler
    /// I/O-Fehler; die Liste im Speicher bleibt dann unverändert.
    pub fn anhaengen(&mut self, eintrag: &Eintrag) -> Result<u64> {
        let mut rumpf = self.rumpf.clone();
        rumpf.extend_from_slice(&kodieren(eintrag)?);
        schreiben(self.vfs.as_ref(), &self.pfad, &rumpf)?;
        self.rumpf = rumpf;
        self.anzahl += 1;
        Ok(self.anzahl)
    }

    pub fn id(&self) -> Hash {
        self.liste_id
    }

    pub fn anzahl(&self) -> u64 {
        self.anzahl
    }

    pub fn pfad(&self) -> &Path {
        &self.pfad
    }
}

fn kopf(store_id: Hash, liste_id: Hash) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(LISTE_MAGIE);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&store_id);
    out.extend_from_slice(&liste_id);
    out
}

/// Nachlaufstand im `data_dir`: welche Liste den Store begleitet und was davon ausgeführt ist.
/// Er wird mitgesichert; ein älterer Stand löst den Nachlauf aus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stand {
    pub liste_id: Hash,
    /// Höchste berücksichtigte Nummer.
    pub bis: u64,
    /// Nummern bis `bis`, deren Ausführung nicht bestätigt ist.
    pub offen: BTreeSet<u64>,
    pub pfad: PathBuf,
}

impl Stand {
    /// `None`: Der Store ist an keine Liste gebunden.
    ///
    /// # Fehler
    /// `Storage` bei beschädigtem Stand; I/O-Fehler.
    pub fn lesen(vfs: &dyn Vfs, data_dir: &Path) -> Result<Option<Self>> {
        let datei = data_dir.join(STAND_DATEI);
        let Some(inhalt) = lesen(vfs, &datei, STAND_MAGIE)? else {
            return Ok(None);
        };
        let mut leser = Leser {
            rest: &inhalt,
            pfad: &datei,
        };
        let liste_id = leser.feld()?;
        let bis = leser.u64()?;
        let n = leser.anzahl(8)?;
        let offen = (0..n).map(|_| leser.u64()).collect::<Result<_>>()?;
        let pfad = PathBuf::from(leser.text()?);
        Ok(Some(Self {
            liste_id,
            bis,
            offen,
            pfad,
        }))
    }

    /// Ersetzt den Stand dauerhaft.
    ///
    /// # Fehler
    /// `InvalidInput` für einen Listenpfad, der kein UTF-8 ist; I/O-Fehler.
    pub fn schreiben(&self, vfs: &dyn Vfs, data_dir: &Path) -> Result<()> {
        let pfad = self.pfad.to_str().ok_or_else(|| {
            ContextraError::InvalidInput("Pfad der Löschliste ist kein UTF-8".into())
        })?;
        let mut out = Vec::new();
        out.extend_from_slice(STAND_MAGIE);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&self.liste_id);
        out.extend_from_slice(&self.bis.to_le_bytes());
        laenge(&mut out, self.offen.len())?;
        self.offen
            .iter()
            .for_each(|n| out.extend_from_slice(&n.to_le_bytes()));
        laenge(&mut out, pfad.len())?;
        out.extend_from_slice(pfad.as_bytes());
        schreiben(vfs, &data_dir.join(STAND_DATEI), &out)
    }
}

#[allow(clippy::unwrap_used)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::io_seam::RealFs;

    fn beispiele() -> Vec<Loeschung> {
        let h = [7; 16];
        vec![
            Loeschung::Dokumente {
                col: h,
                behalte: true,
                dokumente: vec![[1; 16], [2; 16]],
            },
            Loeschung::Slots {
                col: h,
                gen: 3,
                slots: vec![4, 5],
            },
            Loeschung::Sammlung { col: h },
            Loeschung::Mandant,
            Loeschung::Halten {
                col: h,
                dokument: [1; 16],
                hold_id: "akte-1".into(),
            },
            Loeschung::Freigeben {
                col: h,
                dokument: [1; 16],
                hold_id: "akte-1".into(),
            },
            Loeschung::NeuBegonnen,
        ]
    }

    #[test]
    fn liste_und_stand_sind_verlustfrei_und_erkennen_jeden_schnitt() {
        let dir = tempfile::tempdir().unwrap();
        let vfs: Arc<dyn Vfs> = Arc::new(RealFs);
        let pfad = dir.path().join("liste");
        let store = [9; 16];
        let mut liste = Loeschliste::anlegen(Arc::clone(&vfs), &pfad, store, [8; 16]).unwrap();
        for (i, was) in beispiele().into_iter().enumerate() {
            let eintrag = Eintrag {
                zeit_ms: 1,
                tenant: 2,
                was,
            };
            assert_eq!(liste.anhaengen(&eintrag).unwrap(), i as u64 + 1);
        }
        let (gelesen, eintraege) = Loeschliste::oeffnen(Arc::clone(&vfs), &pfad, store)
            .unwrap()
            .unwrap();
        assert_eq!(gelesen.id(), [8; 16]);
        assert_eq!(
            eintraege.into_iter().map(|e| e.was).collect::<Vec<_>>(),
            beispiele()
        );
        assert!(Loeschliste::oeffnen(Arc::clone(&vfs), &pfad, [0; 16]).is_err());

        let ganz = std::fs::read(&pfad).unwrap();
        for laenge in 0..ganz.len() {
            std::fs::write(&pfad, &ganz[..laenge]).unwrap();
            assert!(
                Loeschliste::oeffnen(Arc::clone(&vfs), &pfad, store).is_err(),
                "auf {laenge} Byte gekürzt"
            );
        }
        let mut kaputt = ganz;
        kaputt[40] ^= 1;
        std::fs::write(&pfad, kaputt).unwrap();
        assert!(Loeschliste::oeffnen(Arc::clone(&vfs), &pfad, store).is_err());

        let stand = Stand {
            liste_id: [8; 16],
            bis: 7,
            offen: BTreeSet::from([3, 5]),
            pfad: pfad.clone(),
        };
        stand.schreiben(vfs.as_ref(), dir.path()).unwrap();
        assert_eq!(Stand::lesen(vfs.as_ref(), dir.path()).unwrap(), Some(stand));
    }
}
