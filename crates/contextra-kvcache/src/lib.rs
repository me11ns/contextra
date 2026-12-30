//! Präfix-Cache für LLM-Zustände, rein im Arbeitsspeicher (`D-248`, `B-1235`).
//!
//! Ein Eintrag hält den Modellzustand (undurchsichtige Bytes) zu genau einer Token-Folge.
//! [`PrefixCache::lookup`] liefert den längsten Eintrag, dessen Folge ein Präfix der Anfrage
//! ist. Token und Zustand enthalten Dokumentinhalt, deshalb nennt jeder Eintrag seine Quellen
//! und wird verworfen, sobald sich eine ändert ([`ContentObserver`]).
//!
//! # Grenze
//! Der Aufrufer muss **alle** Dokumente nennen, deren Inhalt in Token oder Zustand steckt; ein
//! ungenanntes übersteht seine Löschung. Ausgegebene Kopien holt der Cache nicht zurück.
//! Auslagerungsdateien und Speicherabbilder des Betriebssystems erfasst das Nullen nicht.

#![forbid(unsafe_code)]

use std::fmt;

use contextra_ports::{ContentObserver, ContentScope};
use contextra_types::{CollectionName, ContextraError, DocKey, TenantId};
use parking_lot::Mutex;
use zeroize::Zeroizing;

/// Harte Obergrenze für [`CacheConfig::max_bytes`] (4 GiB).
pub const MAX_BYTES_LIMIT: u64 = 4 << 30;
/// Harte Obergrenze für [`CacheConfig::max_entries`]; die Suche läuft linear.
pub const MAX_ENTRIES_LIMIT: usize = 65_536;
/// Harte Obergrenze für [`CacheConfig::max_tokens`].
pub const MAX_TOKENS_LIMIT: usize = 1 << 20;
/// Harte Obergrenze für [`CacheConfig::max_sources`].
pub const MAX_SOURCES_LIMIT: usize = 4_096;

/// Grenzen des Caches. Ungültige Werte lehnt [`PrefixCache::new`] ab, nichts wird geklemmt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheConfig {
    /// Obergrenze aller gehaltenen Nutzdaten (Token, Zustand, Quellen) in Bytes.
    pub max_bytes: u64,
    /// Obergrenze der Einträge.
    pub max_entries: usize,
    /// Obergrenze der Nutzdaten eines Eintrags.
    pub max_entry_bytes: u64,
    /// Obergrenze der Token eines Eintrags.
    pub max_tokens: usize,
    /// Obergrenze der Quellen eines Eintrags.
    pub max_sources: usize,
    /// Kürzere Folgen werden weder gespeichert noch geliefert.
    pub min_tokens: usize,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            max_bytes: 256 << 20,
            max_entries: 1_024,
            max_entry_bytes: 64 << 20,
            max_tokens: 32_768,
            max_sources: 256,
            min_tokens: 4,
        }
    }
}

impl CacheConfig {
    /// Prüft alle Grenzen.
    ///
    /// # Errors
    /// `InvalidInput` mit dem Namen des ersten ungültigen Felds.
    pub fn validate(&self) -> Result<(), ContextraError> {
        let checks = [
            ("max_bytes", 1..=MAX_BYTES_LIMIT, self.max_bytes),
            ("max_entry_bytes", 1..=self.max_bytes, self.max_entry_bytes),
            (
                "max_entries",
                1..=MAX_ENTRIES_LIMIT as u64,
                self.max_entries as u64,
            ),
            (
                "max_tokens",
                1..=MAX_TOKENS_LIMIT as u64,
                self.max_tokens as u64,
            ),
            (
                "max_sources",
                1..=MAX_SOURCES_LIMIT as u64,
                self.max_sources as u64,
            ),
            (
                "min_tokens",
                1..=self.max_tokens as u64,
                self.min_tokens as u64,
            ),
        ];
        match checks.iter().find(|(_, range, v)| !range.contains(v)) {
            Some((field, range, v)) => Err(ContextraError::invalid_input(format!(
                "CacheConfig::{field} = {v}, erlaubt {}..={}",
                range.start(),
                range.end()
            ))),
            None => Ok(()),
        }
    }
}

/// Dokument, dessen Inhalt in einem Eintrag steckt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Collection des Dokuments.
    pub collection: CollectionName,
    /// Dokumentschlüssel.
    pub doc_key: DocKey,
    /// Version beim Speichern; der Aufrufer prüft sie beim Lesen.
    pub version: u64,
}

impl Source {
    fn bytes(&self) -> u64 {
        (self.collection.as_str().len() + self.doc_key.as_bytes().len()) as u64 + 8
    }
}

/// Stand vor dem Lesen der Quellen ([`PrefixCache::ticket`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

/// Ausgang von [`PrefixCache::insert`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Inserted {
    /// Gespeichert.
    Stored,
    /// Verworfen: Seit dem Ticket wurde Inhalt geändert oder gelöscht.
    Stale,
}

/// Treffer von [`PrefixCache::lookup`].
pub struct Hit {
    /// Kennung für [`PrefixCache::remove`].
    pub id: u64,
    /// Länge des getroffenen Präfixes.
    pub matched_tokens: usize,
    /// Kopie des Zustands; wird beim Fallenlassen genullt.
    pub state: Zeroizing<Vec<u8>>,
    /// Quellen des Eintrags.
    pub sources: Vec<Source>,
}

impl fmt::Debug for Hit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hit")
            .field("id", &self.id)
            .field("matched_tokens", &self.matched_tokens)
            .field("state_bytes", &self.state.len())
            .finish_non_exhaustive()
    }
}

/// Füllstand und Zähler.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
    /// Gehaltene Einträge.
    pub entries: usize,
    /// Gehaltene Nutzdaten in Bytes.
    pub bytes: u64,
    /// Wegen der Grenzen verdrängte Einträge.
    pub evicted: u64,
    /// Wegen geänderter oder gelöschter Quellen verworfene Einträge.
    pub invalidated: u64,
}

struct Entry {
    id: u64,
    tenant: TenantId,
    model: [u8; 32],
    tokens: Zeroizing<Vec<u32>>,
    state: Zeroizing<Vec<u8>>,
    sources: Vec<Source>,
    bytes: u64,
    last_used: u64,
}

impl Entry {
    fn touches(&self, scope: &ContentScope<'_>) -> bool {
        match *scope {
            ContentScope::Documents {
                tenant,
                collection,
                doc_keys,
            } => {
                self.tenant == tenant
                    && self
                        .sources
                        .iter()
                        .any(|s| s.collection == *collection && doc_keys.contains(&s.doc_key))
            }
            ContentScope::Collection { tenant, collection } => {
                self.tenant == tenant && self.sources.iter().any(|s| s.collection == *collection)
            }
            // Auch Einträge ohne Quellen: Der Mandant wird ganz entfernt.
            ContentScope::Tenant { tenant } => self.tenant == tenant,
        }
    }
}

#[derive(Default)]
struct Inner {
    entries: Vec<Entry>,
    bytes: u64,
    /// Zählt Inhaltsänderungen; entwertet ältere Tickets.
    epoch: u64,
    /// Logische Uhr für die Verdrängung nach letzter Nutzung und für Kennungen.
    tick: u64,
    evicted: u64,
    invalidated: u64,
}

impl Inner {
    fn next(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    fn take(&mut self, index: usize) {
        let entry = self.entries.swap_remove(index);
        self.bytes = self.bytes.saturating_sub(entry.bytes);
    }
}

/// Mandantengetrennter Präfix-Cache mit Byte- und Eintragsgrenze; verdrängt den am längsten
/// ungenutzten Eintrag.
pub struct PrefixCache {
    config: CacheConfig,
    inner: Mutex<Inner>,
}

impl PrefixCache {
    /// Baut einen leeren Cache.
    ///
    /// # Errors
    /// `InvalidInput` bei ungültiger Konfiguration.
    pub fn new(config: CacheConfig) -> Result<Self, ContextraError> {
        config.validate()?;
        Ok(Self {
            config,
            inner: Mutex::new(Inner::default()),
        })
    }

    /// Vor dem Lesen der Quellen zu nehmen: Ändert sich danach Inhalt, lehnt
    /// [`Self::insert`] ab, sodass Gelöschtes nicht über eine laufende Berechnung zurückkommt.
    pub fn ticket(&self) -> Ticket {
        Ticket(self.inner.lock().epoch)
    }

    /// Speichert den Zustand zu `tokens`; ein Eintrag gleicher Folge wird ersetzt.
    ///
    /// # Errors
    /// `InvalidInput`, wenn Token, Quellen oder Bytes eine Grenze verletzen.
    pub fn insert(
        &self,
        ticket: Ticket,
        tenant: TenantId,
        model: [u8; 32],
        tokens: &[u32],
        state: &[u8],
        sources: Vec<Source>,
    ) -> Result<Inserted, ContextraError> {
        let bytes = sources.iter().fold(
            (std::mem::size_of_val(tokens) + state.len()) as u64,
            |sum, s| sum.saturating_add(s.bytes()),
        );
        let c = &self.config;
        if tokens.len() < c.min_tokens
            || tokens.len() > c.max_tokens
            || sources.len() > c.max_sources
            || bytes > c.max_entry_bytes
        {
            return Err(ContextraError::invalid_input(format!(
                "Cache-Eintrag außerhalb der Grenzen: {} Token, {} Quellen, {bytes} Bytes",
                tokens.len(),
                sources.len()
            )));
        }
        let mut inner = self.inner.lock();
        if ticket.0 != inner.epoch {
            return Ok(Inserted::Stale);
        }
        if let Some(i) = inner
            .entries
            .iter()
            .position(|e| e.tenant == tenant && e.model == model && e.tokens.as_slice() == tokens)
        {
            inner.take(i);
        }
        while inner.entries.len() >= c.max_entries
            || inner.bytes.saturating_add(bytes) > c.max_bytes
        {
            let oldest = inner
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i);
            let Some(i) = oldest else { break };
            inner.take(i);
            inner.evicted = inner.evicted.saturating_add(1);
        }
        let id = inner.next();
        inner.bytes = inner.bytes.saturating_add(bytes);
        inner.entries.push(Entry {
            id,
            tenant,
            model,
            tokens: Zeroizing::new(tokens.to_vec()),
            state: Zeroizing::new(state.to_vec()),
            sources,
            bytes,
            last_used: id,
        });
        Ok(Inserted::Stored)
    }

    /// Längster Eintrag desselben Mandanten und Modells, dessen Folge ein Präfix von `tokens`
    /// ist.
    pub fn lookup(&self, tenant: TenantId, model: [u8; 32], tokens: &[u32]) -> Option<Hit> {
        let mut inner = self.inner.lock();
        let now = inner.next();
        let entry = inner
            .entries
            .iter_mut()
            .filter(|e| e.tenant == tenant && e.model == model && tokens.starts_with(&e.tokens))
            .max_by_key(|e| e.tokens.len())?;
        entry.last_used = now;
        Some(Hit {
            id: entry.id,
            matched_tokens: entry.tokens.len(),
            state: entry.state.clone(),
            sources: entry.sources.clone(),
        })
    }

    /// Verwirft den Eintrag `id` eines Mandanten, etwa wenn eine Quelle nicht mehr gilt.
    pub fn remove(&self, tenant: TenantId, id: u64) {
        let mut inner = self.inner.lock();
        if let Some(i) = inner
            .entries
            .iter()
            .position(|e| e.id == id && e.tenant == tenant)
        {
            inner.take(i);
            inner.invalidated = inner.invalidated.saturating_add(1);
        }
    }

    /// Füllstand und Zähler.
    pub fn stats(&self) -> CacheStats {
        let inner = self.inner.lock();
        CacheStats {
            entries: inner.entries.len(),
            bytes: inner.bytes,
            evicted: inner.evicted,
            invalidated: inner.invalidated,
        }
    }
}

impl ContentObserver for PrefixCache {
    fn content_changed(&self, scope: &ContentScope<'_>) {
        let mut inner = self.inner.lock();
        inner.epoch = inner.epoch.saturating_add(1);
        let mut i = 0;
        while let Some(entry) = inner.entries.get(i) {
            if entry.touches(scope) {
                inner.take(i);
                inner.invalidated = inner.invalidated.saturating_add(1);
            } else {
                i += 1;
            }
        }
    }
}

impl fmt::Debug for PrefixCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrefixCache")
            .field("config", &self.config)
            .field("stats", &self.stats())
            .finish()
    }
}
