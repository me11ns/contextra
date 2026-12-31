//! # Retention & Tombstone-Bereinigung (Ring 1)
//!
//! Bestimmt anhand aktiver Snapshots, welche invalidierten Schluessel physisch verworfen werden duerfen.

use std::collections::BTreeMap;

use crate::manifest::history::{self, ColRef};
use crate::manifest::Manifest;
use contextra_types::TOMBSTONE_BIT;

/// Filters a sequence of entries for a SINGLE key (sorted by raw sequence DESCENDING)
/// according to MVCC retention rules given a `floor` sequence number.
///
/// Rules:
/// 1. Retain ALL versions with `raw_seq > floor_seq`.
/// 2. Retain the FIRST (newest) version with `raw_seq <= floor_seq`.
/// 3. Discard all older versions with `raw_seq <= floor_seq`.
///
/// Note: Sequence numbers are compared after masking `TOMBSTONE_BIT` (`seq & !TOMBSTONE_BIT`).
pub fn retain_key_versions<T, F>(entries: Vec<T>, get_seq: F, floor_seq: u64) -> Vec<T>
where
    F: Fn(&T) -> u64,
{
    retain_key_versions_with_horizon(entries, get_seq, floor_seq).0
}

/// Wie [`retain_key_versions`], liefert zusätzlich den Verwerf-Horizont (ST-00b): die Seq
/// der behaltenen Boden-Version, falls darunter etwas verworfen wurde, sonst 0. Ein Leser
/// mit kleinerer Seq bräuchte womöglich eine verworfene Version.
pub fn retain_key_versions_with_horizon<T, F>(
    entries: Vec<T>,
    get_seq: F,
    floor_seq: u64,
) -> (Vec<T>, u64)
where
    F: Fn(&T) -> u64,
{
    let mut retained = Vec::with_capacity(entries.len());
    let mut floor_version: Option<u64> = None;
    let mut horizon = 0u64;

    for entry in entries {
        let raw_seq = get_seq(&entry) & !TOMBSTONE_BIT;
        if raw_seq > floor_seq {
            retained.push(entry);
        } else if let Some(kept) = floor_version {
            horizon = horizon.max(kept);
        } else {
            retained.push(entry);
            floor_version = Some(raw_seq);
        }
    }

    (retained, horizon)
}

/// Was eine Sammlung mit Historie zusätzlich hält (`D-249`).
#[derive(Debug, Clone, Copy)]
struct Protect {
    /// Darüber liegt das Fenster; mindestens der Stand beim Einschalten.
    window: u64,
    /// Stand der letzten Löschung: Davor Überschriebenes hält weder Fenster noch Pin.
    cut: u64,
    max_versions: u32,
}

/// Verwerfregel eines Laufs (Flush, Löschschnitt oder Verdichtung).
#[derive(Debug, Clone)]
pub(crate) struct Retention {
    /// Grenze für Schlüssel ohne Historie, wie sie der Lauf vorgibt.
    today: u64,
    /// Älteste Sequenz laufender Leser.
    reader: u64,
    /// Wie `reader`, dazu die dauerhaften Pins.
    pinned: u64,
    cols: BTreeMap<ColRef, Protect>,
}

impl Retention {
    /// Ohne `manifest` hat keine Sammlung Historie.
    pub(crate) fn new(manifest: Option<&Manifest>, today: u64, reader: u64, pinned: u64) -> Self {
        let cols = manifest.map_or_else(BTreeMap::new, |manifest| {
            manifest
                .state()
                .history()
                .iter()
                .map(|(col, entry)| {
                    let window = manifest
                        .seq_before_window(entry.policy.window_ms())
                        .max(entry.since);
                    let protect = Protect {
                        window,
                        cut: entry.cut,
                        max_versions: entry.policy.max_versions,
                    };
                    (*col, protect)
                })
                .collect()
        });
        Self {
            today,
            reader,
            pinned,
            cols,
        }
    }

    /// Eine Löschung bei `seq` in `col`: Die Löschseite gewinnt gegen Fenster und Pins. Liefert
    /// `true`, wenn `col` Historie führt.
    pub(crate) fn cut(&mut self, col: ColRef, seq: u64) -> bool {
        match self.cols.get_mut(&col) {
            Some(protect) => {
                protect.cut = protect.cut.max(seq);
                true
            }
            None => false,
        }
    }

    /// Regel für die Fassungen eines Schlüssels, die ihr jüngste zuerst vorgelegt werden.
    pub(crate) fn key(&self, key: &[u8]) -> KeyRetention {
        let col = history::collection_of(key);
        let protect = col.and_then(|col| self.cols.get(&col)).copied();
        let mut rule = KeyRetention {
            history: col.is_some_and(|col| self.cols.contains_key(&col)),
            today: self.today,
            reader: self.reader,
            pinned: self.pinned,
            protect,
            floor: self.today,
            seen: 0,
            below_reader: false,
        };
        if let Some(protect) = protect {
            rule.floor = rule.history_floor(protect, 0);
        }
        rule
    }
}

/// Laufender Zustand von [`Retention`] für einen Schlüssel.
#[derive(Debug, Clone)]
pub(crate) struct KeyRetention {
    history: bool,
    today: u64,
    reader: u64,
    pinned: u64,
    /// `None` ab dem ersten Grabstein: Zurückgezogenes schützt nichts.
    protect: Option<Protect>,
    floor: u64,
    seen: u32,
    below_reader: bool,
}

/// Regel für eine Fassung.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Step {
    /// Alles darüber bleibt, dazu die jüngste Fassung darunter.
    pub(crate) floor: u64,
    /// Bliebe sie, dann allein wegen der Historie.
    pub(crate) held: bool,
    /// Ob ihr Verwurf den Historien-Horizont hebt. Unter einem Grabstein in einer Sammlung mit
    /// Historie nicht: Dort heißt „nicht vorhanden“ gelöscht.
    pub(crate) records_drop: bool,
}

impl KeyRetention {
    /// `cap` ist die Sequenz, unter der die Obergrenze nichts mehr hält, 0 solange sie nicht
    /// erreicht ist.
    fn history_floor(&self, protect: Protect, cap: u64) -> u64 {
        self.pinned
            .min(protect.window.max(cap))
            .max(protect.cut)
            .min(self.reader)
    }

    pub(crate) fn observe(&mut self, seq: u64, tombstone: bool) -> Step {
        if tombstone && self.protect.take().is_some() {
            self.floor = self.floor.max(self.today);
        } else if let Some(protect) = self.protect {
            self.seen = self.seen.saturating_add(1);
            if self.seen == protect.max_versions.saturating_add(1) {
                self.floor = self.floor.max(self.history_floor(protect, seq));
            }
        }
        let below = seq <= self.reader;
        let held = self.protect.is_some() && below && self.below_reader;
        self.below_reader |= below;
        Step {
            floor: self.floor,
            held,
            records_drop: !self.history || self.protect.is_some(),
        }
    }
}

/// Ordnet die MemTable-Fassungen `(Wert, Seq, Tx)` eines Schlüssels jüngste zuerst und verwirft
/// nach `rule`. Gemeinsam für Flush und Löschschnitt. Der zweite Wert ist der Historien-Horizont
/// dieses Verwurfs, 0 ohne.
pub(crate) fn retain_memtable_versions(
    mut versions: Vec<(bytes::Bytes, u64, u64)>,
    mut rule: KeyRetention,
) -> (Vec<(bytes::Bytes, u64, u64)>, u64) {
    // Bei gleicher raw_seq (z. B. Put + Delete im selben Batch) zählt der spätere MemTable-Eintrag
    // zuerst.
    versions.reverse();
    versions.sort_by(|a, b| (b.1 & !TOMBSTONE_BIT).cmp(&(a.1 & !TOMBSTONE_BIT)));
    let mut floor_version = None;
    let mut horizon = 0u64;
    versions.retain(|(_, seq, _)| {
        let raw_seq = seq & !TOMBSTONE_BIT;
        let step = rule.observe(raw_seq, seq & TOMBSTONE_BIT != 0);
        if raw_seq > step.floor {
            true
        } else if let Some(kept) = floor_version {
            if step.records_drop {
                horizon = horizon.max(kept);
            }
            false
        } else {
            floor_version = Some(raw_seq);
            true
        }
    });
    (versions, horizon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retain_versions_with_pinned_floor() {
        // Versions: 30, 20, 10, 5 for floor = 10
        let versions = vec![
            (b"k1".to_vec(), 30u64),
            (b"k1".to_vec(), 20u64),
            (b"k1".to_vec(), 10u64),
            (b"k1".to_vec(), 5u64),
        ];

        let retained = retain_key_versions(versions, |(_, seq)| *seq, 10);
        let seqs: Vec<u64> = retained.into_iter().map(|(_, seq)| seq).collect();
        assert_eq!(seqs, vec![30, 20, 10]);
    }

    #[test]
    fn test_retain_versions_unpinned_floor_max() {
        // Versions: 30, 20, 10, 5 for floor = u64::MAX
        let versions = vec![
            (b"k1".to_vec(), 30u64),
            (b"k1".to_vec(), 20u64),
            (b"k1".to_vec(), 10u64),
            (b"k1".to_vec(), 5u64),
        ];

        let retained = retain_key_versions(versions, |(_, seq)| *seq, u64::MAX);
        let seqs: Vec<u64> = retained.into_iter().map(|(_, seq)| seq).collect();
        assert_eq!(seqs, vec![30]);
    }

    #[test]
    fn test_tombstone_bit_masking() {
        let versions = vec![
            (b"k1".to_vec(), 20u64 | TOMBSTONE_BIT),
            (b"k1".to_vec(), 10u64),
        ];

        let retained = retain_key_versions(versions, |(_, seq)| *seq, 15);
        let seqs: Vec<u64> = retained
            .into_iter()
            .map(|(_, seq)| seq & !TOMBSTONE_BIT)
            .collect();
        assert_eq!(seqs, vec![20, 10]);
    }
}
