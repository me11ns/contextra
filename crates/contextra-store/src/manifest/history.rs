//! # Historie je Sammlung (`D-249`)
//!
//! Die Einstellung steht mit dem Historien-Horizont je Sammlung in der `MANIFEST`-Erweiterung
//! `0x0003`: `u32` Anzahl, je Eintrag Mandant `u64`, Sammlung `u32`, Fenster `u64` ms,
//! Obergrenze `u32`, `since` `u64`, `cut` `u64`, Horizont `u64` (little-endian, aufsteigend).
//! Ohne Eintrag steht die Erweiterung nicht da.

use std::collections::BTreeMap;
use std::time::Duration;

use contextra_types::{CatalogColId, ContextraError, Result, TenantId};

use super::v3::{corrupt, Reader};

/// Sammlung eines Mandanten.
pub(crate) type ColRef = (TenantId, CatalogColId);

/// Höchstzahl der Sammlungen mit Historie je Store.
pub const MAX_HISTORY_COLLECTIONS: usize = 1_024;
/// Obergrenze für [`HistoryPolicy::max_versions`].
pub const MAX_HISTORY_VERSIONS: u32 = 1_024;
/// Obergrenze für [`HistoryPolicy::window`] (zehn Jahre).
pub const MAX_HISTORY_WINDOW: Duration = Duration::from_secs(10 * 365 * 24 * 3600);

/// Aufbewahrung überschriebener Fassungen einer Sammlung. Ohne sie gilt die Löschfrist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryPolicy {
    /// So lange bleibt eine Fassung lesbar, nachdem sie der aktuelle Stand war.
    pub window: Duration,
    /// Höchstens so viele überschriebene Fassungen je Schlüssel hält das Fenster. Checkpoint-Pins
    /// halten darüber hinaus.
    pub max_versions: u32,
}

impl Default for HistoryPolicy {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(24 * 3600),
            max_versions: 16,
        }
    }
}

impl HistoryPolicy {
    /// Lehnt Werte außerhalb der Grenzen ab; nichts wird zurechtgestutzt.
    ///
    /// # Errors
    /// `InvalidInput`.
    pub fn validate(&self) -> Result<()> {
        if self.window < Duration::from_millis(1) || self.window > MAX_HISTORY_WINDOW {
            return Err(ContextraError::invalid_input(
                "Historienfenster außerhalb 1 ms bis 10 Jahre",
            ));
        }
        if self.max_versions == 0 || self.max_versions > MAX_HISTORY_VERSIONS {
            return Err(ContextraError::invalid_input(
                "Obergrenze der Fassungen außerhalb 1 bis 1024",
            ));
        }
        Ok(())
    }

    pub(crate) fn window_ms(&self) -> u64 {
        u64::try_from(self.window.as_millis()).unwrap_or(u64::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    pub(crate) policy: HistoryPolicy,
    /// Stand beim Einschalten: Davor Überschriebenes schützt das Fenster nicht.
    pub(crate) since: u64,
    /// Stand der letzten Löschung in der Sammlung: Davor Überschriebenes hält nichts mehr.
    pub(crate) cut: u64,
    /// Unterhalb können Fassungen dieser Sammlung verworfen sein.
    pub(crate) floor: u64,
}

pub(crate) type HistoryTable = BTreeMap<ColRef, HistoryEntry>;

/// In einem Schritt verworfene Fassungen, nach Sammlung. Ob eine Sammlung Historie führt,
/// entscheidet erst die Veröffentlichung: So verliert auch ein gleichzeitiges Einschalten nichts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Drops {
    /// Schlüssel außerhalb von Sammlungen.
    pub(crate) other: u64,
    pub(crate) cols: BTreeMap<ColRef, u64>,
}

impl Drops {
    /// Höchste verworfene Fassung `seq` eines Schlüssels aus `col`; 0 heißt kein Verwurf.
    pub(crate) fn add(&mut self, col: Option<ColRef>, seq: u64) {
        if seq == 0 {
            return;
        }
        let slot = match col {
            Some(col) => self.cols.entry(col).or_insert(0),
            None => &mut self.other,
        };
        *slot = (*slot).max(seq);
    }

    pub(crate) fn max(&self) -> u64 {
        self.cols.values().copied().fold(self.other, u64::max)
    }
}

/// Präfix aller Datenschlüssel einer Sammlung.
pub(crate) fn key_prefix(col: ColRef) -> Vec<u8> {
    format!("t:{}:c:{}:", col.0.as_u64(), col.1.as_u32()).into_bytes()
}

/// Ziffern bis zum nächsten `:`, dazu der Rest dahinter. Ohne Allokation: Lesewege fragen das.
fn number(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let end = bytes.iter().position(|b| *b == b':')?;
    let (digits, rest) = bytes.split_at_checked(end)?;
    if digits.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for digit in digits {
        let digit = digit.checked_sub(b'0').filter(|d| *d <= 9)?;
        value = value.checked_mul(10)?.checked_add(u64::from(digit))?;
    }
    Some((value, rest.get(1..)?))
}

/// Sammlung, zu der ein Schlüssel gehört: `t:{mandant}:c:{sammlung}:…` oder eine Katalogzeile
/// (`0x02`, `0x03`, `0x06`) dieser Sammlung.
pub(crate) fn collection_of(key: &[u8]) -> Option<ColRef> {
    if matches!(key.first(), Some(0x02 | 0x03 | 0x06)) {
        let tenant = u64::from_be_bytes(*key.get(1..)?.first_chunk::<8>()?);
        let col = u32::from_be_bytes(*key.get(9..)?.first_chunk::<4>()?);
        return Some((TenantId(tenant), CatalogColId(col)));
    }
    let (tenant, rest) = number(key.strip_prefix(b"t:")?)?;
    let (col, _) = number(rest.strip_prefix(b"c:")?)?;
    let Ok(col) = u32::try_from(col) else {
        return None;
    };
    Some((TenantId(tenant), CatalogColId(col)))
}

pub(crate) fn encode(table: &HistoryTable) -> Result<Vec<u8>> {
    let count = u32::try_from(table.len()).map_err(|_| corrupt("Historientabelle zu groß"))?;
    let mut out = count.to_le_bytes().to_vec();
    for ((tenant, col), entry) in table {
        out.extend_from_slice(&tenant.as_u64().to_le_bytes());
        out.extend_from_slice(&col.as_u32().to_le_bytes());
        out.extend_from_slice(&entry.policy.window_ms().to_le_bytes());
        out.extend_from_slice(&entry.policy.max_versions.to_le_bytes());
        for value in [entry.since, entry.cut, entry.floor] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    Ok(out)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<HistoryTable> {
    let mut r = Reader(bytes);
    let count = r.count(MAX_HISTORY_COLLECTIONS)?;
    let mut table = HistoryTable::new();
    for _ in 0..count {
        let col = (TenantId(r.u64()?), CatalogColId(r.u32()?));
        let policy = HistoryPolicy {
            window: Duration::from_millis(r.u64()?),
            max_versions: r.u32()?,
        };
        policy
            .validate()
            .map_err(|_| corrupt("Historieneinstellung außerhalb der Grenzen"))?;
        let entry = HistoryEntry {
            policy,
            since: r.u64()?,
            cut: r.u64()?,
            floor: r.u64()?,
        };
        if table.last_key_value().is_some_and(|(last, _)| *last >= col) {
            return Err(corrupt("Historientabelle nicht aufsteigend"));
        }
        table.insert(col, entry);
    }
    if r.remaining() != 0 {
        return Err(corrupt("Historientabelle hat die falsche Länge"));
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabelle_rundreise_und_jede_verkuerzung_abgelehnt() {
        let entry = HistoryEntry {
            policy: HistoryPolicy::default(),
            since: 1,
            cut: 2,
            floor: 3,
        };
        let table = HistoryTable::from([
            ((TenantId(1), CatalogColId(2)), entry),
            ((TenantId(1), CatalogColId(3)), entry),
        ]);
        let bytes = encode(&table).unwrap();
        assert_eq!(decode(&bytes).unwrap(), table);
        for len in 0..bytes.len() {
            assert!(decode(&bytes[..len]).is_err(), "Länge {len}");
        }
    }

    #[test]
    fn sammlung_wird_am_schluessel_erkannt() {
        let col = (TenantId(7), CatalogColId(12));
        assert_eq!(collection_of(b"t:7:c:12:dm:x"), Some(col));
        assert_eq!(collection_of(&key_prefix(col)), Some(col));
        for foreign in [&b"t:7:cat:x"[..], b"t:7:c:12", b"t::c:1:", b"k", b""] {
            assert_eq!(collection_of(foreign), None);
        }
    }
}
