//! Zerlegung deutscher Komposita mittels Dynamischer Programmierung (DP) und Wörterbuch-Trie.

use super::stopwords::normalize_umlauts;
use super::trie::FlatTrie;
use crate::domain::DomainVocabulary;
use std::sync::{Arc, OnceLock};

// ANCHOR[contextra-text:MORPH-016]
/// KMU-Fachvokabular und allgemeiner deutscher Wortschatz.
///
/// Zur Kompilierzeit eingebettetes Wörterbuch (aus `data/german_words.txt`).
/// Verhindert Hartcodierung im Quelltext und ermöglicht einfache Erweiterbarkeit.
const DEFAULT_GERMAN_WORDS: &str = include_str!("../data/german_words.txt");

/// Einmalig kompilierter, geteilter [`FlatTrie`] für das Standard-Wörterbuch (WP-15).
/// Macht `GermanCompoundSplitter::new()` / `with_min_length()` zu O(1).
static DEFAULT_FLAT_TRIE: OnceLock<Arc<FlatTrie>> = OnceLock::new();

/// Bringt Wörter in die Form des Tries; kürzere als zwei Byte trennen nichts.
fn triewoerter<'a>(words: impl Iterator<Item = &'a str>) -> impl Iterator<Item = String> {
    words.map(normalize_umlauts).filter(|w| w.len() >= 2)
}

fn basiswoerter() -> impl Iterator<Item = String> {
    triewoerter(
        DEFAULT_GERMAN_WORDS
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#')),
    )
}

fn default_flat_trie() -> Arc<FlatTrie> {
    Arc::clone(DEFAULT_FLAT_TRIE.get_or_init(|| Arc::new(FlatTrie::from_words(basiswoerter()))))
}

/// Fugenelemente zwischen Kompositum-Komponenten (Längste zuerst).
const INTERFIXES: &[&[u8]] = &[b"en", b"er", b"es", b"e", b"n", b"s"];

/// Höchste Segmentzahl einer Zerlegung; darüber bleibt das Wort ungeteilt.
const MAX_DEPTH: u16 = 8;

/// Sentinel-Wert für Byte-Offsets im normalisierten Puffer, die keiner Original-Zeichengrenze entsprechen.
const INVALID_ORIG_OFFSET: u16 = u16::MAX;

// ANCHOR[contextra-text:MORPH-018]
/// Deutscher Komposita-Zerleger basierend auf Dynamischer Programmierung und Fugenanalyse.
///
/// # Funktionsweise & Algorithmus
/// 1. **Eingebettetes Wörterbuch**: Tausende deutsche Stämme, Grundwörter und Affixe im [`FlatTrie`].
/// 2. **Dynamische Programmierung**: Sucht den optimalen Pfad durch das Wort mit minimaler
///    Segmentanzahl und maximaler Mindestsegmentlänge.
/// 3. **Fugenelemente**: Berücksichtigt Zwischenfugen (`-s-`, `-en-`, `-e-`, `-er-`, `-n-`, `-es-`).
///
/// Fallback: Bei unbekannten Wörtern oder fehlenden Treffern wird das Ursprungswort unzerlegt zurückgegeben.
pub struct GermanCompoundSplitter {
    /// Minimum component length for splitting.
    min_component_len: usize,
    /// Cache-lokaler Flat-Byte-Trie für inkrementelles Präfix-Stepping ohne Allokationen (WP-15).
    trie: Arc<FlatTrie>,
}

impl GermanCompoundSplitter {
    // ANCHOR[contextra-text:MORPH-019]
    /// Erzeugt einen neuen Zerleger mit der Standard-Mindestlänge (3 Zeichen) und Basis-Wortschatz.
    pub fn new() -> Self {
        Self::with_min_length(3)
    }

    // ANCHOR[contextra-text:MORPH-020]
    /// Erzeugt einen Zerleger mit konfigurierbarer Mindest-Segmentlänge.
    pub fn with_min_length(min_len: usize) -> Self {
        Self {
            min_component_len: min_len,
            trie: default_flat_trie(),
        }
    }

    // ANCHOR[contextra-text:MORPH-022]
    /// Erzeugt einen Zerleger erweitert um spezifische Fachvokabulare (z. B. Recht, Medizin).
    pub fn with_domains(min_len: usize, domains: &[&dyn DomainVocabulary]) -> Self {
        let mut extra = triewoerter(domains.iter().flat_map(|d| {
            d.compound_stems()
                .iter()
                .chain(d.protected_terms())
                .copied()
        }))
        .peekable();
        let trie = if extra.peek().is_none() {
            default_flat_trie()
        } else {
            Arc::new(FlatTrie::from_words(basiswoerter().chain(extra)))
        };
        Self {
            min_component_len: min_len,
            trie,
        }
    }

    // ANCHOR[contextra-text:MORPH-027]
    /// Zerlegt ein Token in Teilwörter, z. B. "bundesverfassungsgericht" in
    /// \["bundes", "verfassungs", "gericht"\].
    ///
    /// Eingaben müssen kleingeschrieben sein; sonst, ohne Treffer oder über 128 Byte kommt das
    /// Token unzerlegt zurück.
    pub fn decompose<'a>(&self, token: &'a str) -> Vec<&'a str> {
        self.decompose_with_limit(token).0
    }

    // ANCHOR[contextra-text:MORPH-028]
    /// Sprachcode des Zerlegers.
    pub fn language(&self) -> &str {
        "de"
    }

    /// Wie [`Self::decompose`], meldet aber zusätzlich, ob die
    /// Segmentgrenze (`MAX_DEPTH`) erreicht wurde.
    pub(crate) fn decompose_with_limit<'a>(&self, token: &'a str) -> (Vec<&'a str>, bool) {
        let n = token.len();
        if n <= self.min_component_len || n > 128 {
            return (vec![token], false);
        }

        // Schneller Großbuchstaben-Check (ASCII-Fast-Path ohne UTF-8-Dekodierung).
        let is_ascii = token.is_ascii();
        if is_ascii {
            if token.bytes().any(|b| b.is_ascii_uppercase()) {
                return (vec![token], false);
            }
        } else if token.chars().any(|c| c.is_uppercase()) {
            return (vec![token], false);
        }

        // Stack-DP-Tabelle (n <= 128 garantiert durch Check oben).
        let mut dp: [Option<PathNode>; 129] = [None; 129];
        if let Some(start) = dp.first_mut() {
            *start = Some(PathNode {
                prev: 0,
                segment_count: 0,
                min_segment_len: u16::MAX,
            });
        }

        let hit_depth_limit = if is_ascii {
            // ASCII braucht weder Puffer noch Offset-Abbildung: Original = normalisiert.
            self.fill_dp(&mut dp, n, token.as_bytes(), Some, Some, |i, j| j - i)
        } else {
            // Umlaute und ß: einmal auf den Stack normalisieren (n <= 128, also norm_len <= 128).
            let Some(map) = NormMap::build(token) else {
                return (vec![token], false);
            };
            let lookup = |table: &[u16], idx| {
                let found = at(table, idx, INVALID_ORIG_OFFSET);
                (found != INVALID_ORIG_OFFSET).then_some(usize::from(found))
            };
            self.fill_dp(
                &mut dp,
                n,
                map.bytes(),
                |i| lookup(&map.orig_to_norm, i),
                |end| lookup(&map.norm_to_orig, end),
                |i, j| map.chars_between(i, j),
            )
        };

        // Backtrack optimal path if compound decomposition (>= 2 segments) was found
        if let Some(target_node) = dp.get(n).copied().flatten() {
            if target_node.segment_count >= 2 {
                let mut path = Vec::with_capacity(usize::from(target_node.segment_count));
                let mut curr = n;
                while curr > 0 {
                    let Some(node) = dp.get(curr).copied().flatten() else {
                        break;
                    };
                    let prev = usize::from(node.prev);
                    // `get(..)` liefert `None` bei Nicht-Zeichengrenzen oder `prev > curr`.
                    let Some(segment) = token.get(prev..curr) else {
                        break;
                    };
                    path.push(segment);
                    curr = prev;
                }
                path.reverse();
                return (path, hit_depth_limit);
            }
        }

        (vec![token], hit_depth_limit)
    }

    /// Füllt die DP-Tabelle über Original-Offsets `0..n`, während der Trie die normalisierten
    /// Bytes `norm` liest. Die Abbildungen liefern `None` abseits von Zeichengrenzen. Generisch,
    /// damit der ASCII-Fall ohne Tabellenzugriffe bleibt. Meldet, ob `MAX_DEPTH` griff.
    fn fill_dp(
        &self,
        dp: &mut [Option<PathNode>],
        n: usize,
        norm: &[u8],
        to_norm: impl Fn(usize) -> Option<usize>,
        to_orig: impl Fn(usize) -> Option<usize>,
        chars: impl Fn(usize, usize) -> usize,
    ) -> bool {
        let mut hit_depth_limit = false;
        for i in 0..n {
            let Some(i_norm) = to_norm(i) else {
                continue;
            };
            let Some(current_node) = dp.get(i).copied().flatten() else {
                continue;
            };
            if current_node.segment_count >= MAX_DEPTH {
                hit_depth_limit = true;
                continue;
            }

            let mut trie_node = self.trie.root();
            let tail = norm.get(i_norm..).unwrap_or_default();
            for (offset, &b) in tail.iter().enumerate() {
                trie_node = match self.trie.step(trie_node, b) {
                    Some(next) => next,
                    None => break,
                };
                let seg_norm_len = offset + 1;
                if seg_norm_len < 2 || !self.trie.is_terminal(trie_node) {
                    continue;
                }
                let end_norm = i_norm + seg_norm_len;
                let Some(j) = to_orig(end_norm) else {
                    continue;
                };
                // Direkter Treffer (gültig als mittlere oder letzte Komponente).
                if j >= i + 2 {
                    try_update_dp(dp, i, j, current_node, chars(i, j));
                }

                // Fugenelemente nur zwischen Komponenten (j < n).
                if j >= n {
                    continue;
                }
                let rem = norm.get(end_norm..).unwrap_or_default();
                for &fuge in INTERFIXES {
                    let fuge_end = end_norm + fuge.len();
                    if fuge_end >= norm.len() || !rem.starts_with(fuge) {
                        continue;
                    }
                    let Some(jf) = to_orig(fuge_end) else {
                        continue;
                    };
                    if jf < n && jf >= i + 2 {
                        try_update_dp(dp, i, jf, current_node, chars(i, jf));
                    }
                }
            }
        }
        hit_depth_limit
    }
}

impl Default for GermanCompoundSplitter {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
struct PathNode {
    prev: u16,
    segment_count: u16,
    min_segment_len: u16,
}

/// Saturierende Konvertierung `usize -> u16` (alle Offsets sind durch `n <= 128` begrenzt).
#[inline]
fn to_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Bounds-geprüfter Lesezugriff auf eine `u16`-Tabelle mit Ersatzwert außerhalb des Bereichs.
#[inline]
fn at(table: &[u16], idx: usize, default: u16) -> u16 {
    table.get(idx).copied().unwrap_or(default)
}

/// Bounds-geprüfter Schreibzugriff; `None`, falls `idx` außerhalb der Tabelle liegt.
#[inline]
fn put(table: &mut [u16], idx: usize, value: u16) -> Option<()> {
    *table.get_mut(idx)? = value;
    Some(())
}

#[inline]
fn try_update_dp(
    dp: &mut [Option<PathNode>],
    i_orig: usize,
    j_orig: usize,
    current_node: PathNode,
    sub_char_count: usize,
) {
    let candidate = PathNode {
        prev: to_u16(i_orig),
        segment_count: current_node.segment_count.saturating_add(1),
        min_segment_len: current_node.min_segment_len.min(to_u16(sub_char_count)),
    };

    let Some(slot) = dp.get_mut(j_orig) else {
        return;
    };
    let update = match *slot {
        None => true,
        Some(existing) => {
            candidate.segment_count < existing.segment_count
                || (candidate.segment_count == existing.segment_count
                    && candidate.min_segment_len > existing.min_segment_len)
        }
    };

    if update {
        *slot = Some(candidate);
    }
}

/// Normalisierungspuffer samt Offset-Abbildungen für den Non-ASCII-Pfad (Umlaute/ß).
struct NormMap {
    buf: [u8; 256],
    len: usize,
    norm_to_orig: [u16; 257],
    orig_to_norm: [u16; 129],
    char_prefix: [u16; 129],
}

impl NormMap {
    /// Baut die Abbildung einmalig auf. `None`, falls die Invarianten (`n <= 128`) verletzt sind.
    fn build(token: &str) -> Option<Self> {
        let mut map = Self {
            buf: [0u8; 256],
            len: 0,
            norm_to_orig: [INVALID_ORIG_OFFSET; 257],
            orig_to_norm: [INVALID_ORIG_OFFSET; 129],
            char_prefix: [0u16; 129],
        };
        put(&mut map.norm_to_orig, 0, 0)?;
        put(&mut map.orig_to_norm, 0, 0)?;

        let mut chars_seen = 0u16;
        for (orig_idx, ch) in token.char_indices() {
            put(&mut map.orig_to_norm, orig_idx, to_u16(map.len))?;
            put(&mut map.char_prefix, orig_idx, chars_seen)?;
            let replacement: &[u8] = match ch {
                'ä' => b"ae",
                'ö' => b"oe",
                'ü' => b"ue",
                'ß' => b"ss",
                _ => &[],
            };
            let mut tmp = [0u8; 4];
            let enc: &[u8] = if replacement.is_empty() {
                ch.encode_utf8(&mut tmp).as_bytes()
            } else {
                replacement
            };
            let end = map.len.checked_add(enc.len())?;
            map.buf.get_mut(map.len..end)?.copy_from_slice(enc);
            map.len = end;
            chars_seen = chars_seen.saturating_add(1);
            let next_orig = orig_idx.checked_add(ch.len_utf8())?;
            put(&mut map.norm_to_orig, map.len, to_u16(next_orig))?;
            put(&mut map.orig_to_norm, next_orig, to_u16(map.len))?;
            put(&mut map.char_prefix, next_orig, chars_seen)?;
        }
        Some(map)
    }

    fn bytes(&self) -> &[u8] {
        self.buf.get(..self.len).unwrap_or_default()
    }

    /// Anzahl Zeichen im Originalbereich `[from, to)`.
    fn chars_between(&self, from: usize, to: usize) -> usize {
        usize::from(at(&self.char_prefix, to, 0).saturating_sub(at(&self.char_prefix, from, 0)))
    }
}
