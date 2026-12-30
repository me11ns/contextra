//! # Snapshot-Registry (`SnapshotRegistry`) für MVCC-sichere Leseoperationen
//!
//! Die `SnapshotRegistry` verwaltet alle aktuell aktiven Lese-Snapshots (Schnappschüsse)
//! und berechnet atomar die minimal aktive Sequenznummer (`min_active_seqno`).
//!
//! ## Warum ist das essenziell? (GC-Schutz)
//! In einem MVCC-System erzeugen Entfernungen (Deletions) sogenannte Tombstones (Grabsteine).
//! Der Garbage-Collector (LSM Compaction) darf Tombstones und ältere Datenversionen erst dann
//! physisch von der Festplatte entfernen, wenn kein aktiver Leser mehr existiert,
//! dessen Snapshot-Sequenznummer vor oder bei dieser Änderung liegt.
//! Solange ein [`SnapshotGuard`] existiert, garantiert die Registry, dass `min_active_seqno`
//! nicht über dessen `seq_no` ansteigt.
//!
//! ## Synchronisations- und Speicherarchitektur
//! - **Schreiber über Mutex**: Änderungen an den aktiven Snapshots erfordern den `active`-Mutex.
//!   Da Snapshot-Registrierungen kurz sind, bleibt die Lock-Haltedauer minimal.
//! - **Lock-freie Leser via AtomicU64 (Acquire/Release)**: Leser wie die LSM-Kompaktierung fragen
//!   `min_active_seqno()` extrem häufig ab. Dies geschieht vollständig lock-frei mittels
//!   `AtomicU64::load(Ordering::Acquire)`. Die Registry aktualisiert diesen Wert nach jeder
//!   Änderung mittels `AtomicU64::store(..., Ordering::Release)`.

// FILE-CONTEXT
// ZWECK: SnapshotRegistry für MVCC-sichere Reads und minimal aktive Sequenznummern.
// INVARIANTEN: Solange SnapshotGuard lebt -> keine Tombstone-GC für seq >= guard.seq_no.
// HOTSPOTS: 40-110
// NICHT-OFFENSICHTLICH: Lock-freie Reads von min_active_seqno() via AtomicU64 (Acquire/Release).
// SIEHE AUCH: rules/tag_taxonomy.md, DECISIONS.md (ADR-024)

// INVARIANT: Snapshot-Registry schützt Reads vor Compaction-GC.
// INVARIANTE: Solange SnapshotGuard lebt → keine Tombstone-GC für seq >= guard.seq_no.
// RAII-PATTERN: Drop deregistriert automatisch. unwrap_or(u64::MAX) ist KORREKT.

use crate::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex, StdArc,
};
use contextra_ports::Clock;
use contextra_types::error::{ContextraError, Result};
use contextra_types::types::{TenantId, TOMBSTONE_BIT};
use std::collections::BTreeMap;
use std::time::Duration;

/// Sentinel-Wert für „kein aktiver Snapshot“ (`D-94`).
///
/// Wird in `min_active_seqno` gespeichert, wenn die Registry leer ist; da alle realen
/// Datensätze `seq_no < u64::MAX` haben, darf die LSM-Kompaktierung dann alle Tombstones
/// aufräumen.
const NO_ACTIVE_SNAPSHOT_SEQ: u64 = u64::MAX;

/// Konfigurationsoptionen für die [`SnapshotRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotRegistryConfig {
    /// Maximale Anzahl gleichzeitig aktiver Snapshots (Default: 100.000).
    pub max_active_snapshots: usize,
    /// Maximales Alter eines Snapshots (Default: 60 s, `D-103`), bevor er widerrufen wird.
    pub max_snapshot_age: Duration,
}

impl Default for SnapshotRegistryConfig {
    fn default() -> Self {
        Self {
            max_active_snapshots: 100_000,
            max_snapshot_age: Duration::from_secs(60),
        }
    }
}

/// Eindeutige, nicht wiederverwendete Kennung einer Registrierung (Guard oder Pin).
///
/// Wird pro [`SnapshotRegistry`] strikt monoton ab `1` vergeben und besitzt außerhalb
/// dieses Crates keinen Konstruktor.
///
/// # Fehler / # Crash
/// Reiner Werttyp ohne fehlbare Operationen.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct RegistrationId(u64);

/// Art einer aktiven Snapshot-Registrierung in der [`SnapshotRegistry`].
///
/// # Fehler / # Crash
/// Reiner Aufzählungstyp ohne fehlbare Operationen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegistrationKind {
    /// RAII-geschützter Lese-Snapshot ([`SnapshotGuard`]).
    Guard,
    /// Dauerhaft gepinnte Sequenznummer (z. B. für Checkpoints oder Backups).
    Pin,
}

/// Bericht über einen mandantenbezogenen Snapshot-Entzug durch
/// [`SnapshotRegistry::revoke_covering_report`].
///
/// Enthält ausschließlich Zähler und Sequenznummern, keine Schlüssel.
///
/// # Fehler / # Crash
/// Reiner Werttyp ohne fehlbare Operationen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RevokeReport {
    /// Anzahl der widerrufenen Registrierungen (`Guard` und `Pin`) des Mandanten.
    pub revoked: usize,
    /// Anzahl mandantenloser Registrierungen im Bereich, die bewusst erhalten blieben (K-21).
    pub retained_tenantless: usize,
    /// Kleinste Sequenznummer unter den erhaltenen mandantenlosen Registrierungen im Bereich.
    pub retained_min_seq: Option<u64>,
}

/// Beschreibung einer aktiven Registrierung, die ein Gate-Ende oder eine Kompaktierung blockiert.
///
/// Enthält ausschließlich Metadaten (Sequenz, Art, optionaler Mandant, Alter), keine Schlüssel.
///
/// # Fehler / # Crash
/// Reiner Werttyp ohne fehlbare Operationen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Blocker {
    /// Sequenznummer der blockierenden Registrierung.
    pub seq: u64,
    /// Art der Registrierung (`Guard` oder `Pin`).
    pub kind: RegistrationKind,
    /// Zugeordneter Mandant oder `None` bei mandantenlosen System-Registrierungen.
    pub tenant: Option<TenantId>,
    /// Alter der Registrierung relativ zur Abfragezeit.
    pub age: Duration,
}

/// Altersrichtlinie für [`SnapshotRegistry::reap_expired`].
///
/// Standardwerte (`D-103`): `max_pin_age = 60 s`, `max_guard_age = Some(60 s)`
/// (alle Registrierungen laufen nach 60 s ab).
///
/// # Fehler / # Crash
/// Reiner Konfigurationstyp ohne fehlbare Operationen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReapPolicy {
    /// Maximales Alter eines `Pin`, bevor er bereinigt wird.
    pub max_pin_age: Duration,
    /// Optionales maximales Alter eines `Guard` (`None` = Guards nie bereinigen).
    pub max_guard_age: Option<Duration>,
}

impl Default for ReapPolicy {
    fn default() -> Self {
        Self {
            max_pin_age: Duration::from_secs(60),
            max_guard_age: Some(Duration::from_secs(60)),
        }
    }
}

/// Berichtseintrag für eine durch [`SnapshotRegistry::reap_expired`] entfernte Registrierung.
///
/// # Fehler / # Crash
/// Reiner Werttyp ohne fehlbare Operationen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reaped {
    /// Sequenznummer der bereinigten Registrierung.
    pub seq: u64,
    /// Art der bereinigten Registrierung (`Guard` oder `Pin`).
    pub kind: RegistrationKind,
    /// Zugeordneter Mandant oder `None` bei mandantenlosen Registrierungen.
    pub tenant: Option<TenantId>,
    /// Alter der Registrierung zum Bereinigungszeitpunkt.
    pub age: Duration,
}

/// Interne Metadaten einer aktiven Snapshot-Registrierung.
#[derive(Debug, Clone)]
struct SnapshotMeta {
    id: RegistrationId,
    kind: RegistrationKind,
    tenant: Option<TenantId>,
    created_at: u64,
    revoked: Arc<AtomicBool>,
}

/// Zentrale Registrierung für aktive Lese-Snapshots im System.
///
/// ### Synchronisationsstrategie:
/// - `active`: Ein sortierter `BTreeMap`, geschützt durch einen `contextra_sync::Mutex`
///   (im Normalbau `parking_lot`, kein Poisoning).
///   Schlüssel ist die Snapshot-Sequenznummer; Wert ist eine Liste von Metadaten
///   aller aktiven Registrierungen (`Guard` und `Pin`), jeweils mit eindeutiger [`RegistrationId`].
/// - `min_active_seqno`: Atomarer 64-Bit-Ganzzahlwert für lock-freies Auslesen durch Hintergrund-Threads.
/// - `next_id`: Deterministischer, strikt monotoner Zähler ab `1` für eindeutige [`RegistrationId`]s.
/// - `clock`: Zeitport zur Erfassung der Haltedauer aktiver Snapshots.
/// - `config`: Konfigurierte Kapazitäts- und Altersgrenzen.
#[derive(Clone)]
pub struct SnapshotRegistry {
    inner: Arc<Inner>,
}

/// Geteilter Zustand hinter dem [`SnapshotRegistry`]-Handle.
struct Inner {
    active: Mutex<BTreeMap<u64, Vec<SnapshotMeta>>>,
    min_active_seqno: AtomicU64,
    /// Wie `min_active_seqno`, aber nur über Leser (`Guard`): Dauerhafte Pins halten keine
    /// Löschung auf.
    min_reader_seqno: AtomicU64,
    next_id: AtomicU64,
    clock: StdArc<dyn Clock>,
    config: Mutex<SnapshotRegistryConfig>,
}

impl std::fmt::Debug for SnapshotRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotRegistry")
            .field("active", &self.inner.active)
            .field("min_active_seqno", &self.inner.min_active_seqno)
            .finish()
    }
}

impl Default for SnapshotRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotRegistry {
    /// Erstellt eine neue, leere Snapshot-Registry mit Systemuhr und Standardkonfiguration.
    pub fn new() -> Self {
        Self::with_clock(crate::io_seam::StoreEnv::system().clock)
    }

    /// Erstellt eine neue Snapshot-Registry mit benutzerdefiniertem [`Clock`]-Port (für Tests).
    pub fn with_clock(clock: StdArc<dyn Clock>) -> Self {
        Self::with_clock_and_config(clock, SnapshotRegistryConfig::default())
    }

    /// Erstellt eine neue Snapshot-Registry mit benutzerdefiniertem [`Clock`]-Port und Konfiguration.
    pub fn with_clock_and_config(clock: StdArc<dyn Clock>, config: SnapshotRegistryConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                active: Mutex::new(BTreeMap::new()),
                min_active_seqno: AtomicU64::new(NO_ACTIVE_SNAPSHOT_SEQ),
                min_reader_seqno: AtomicU64::new(NO_ACTIVE_SNAPSHOT_SEQ),
                next_id: AtomicU64::new(1),
                clock,
                config: Mutex::new(config),
            }),
        }
    }

    /// Erstellt eine neue Snapshot-Registry mit einer Zeitstempel-Closure (State-Passing per `Fn() -> u64`).
    pub fn with_time_fn<F>(time_fn: F) -> Self
    where
        F: Fn() -> u64 + Send + Sync + 'static,
    {
        struct ClosureClock<F>(F);
        impl<F: Fn() -> u64 + Send + Sync + 'static> Clock for ClosureClock<F> {
            fn now_unix_nanos(&self) -> u64 {
                (self.0)()
            }
            fn monotonic_nanos(&self) -> u64 {
                (self.0)()
            }
        }
        Self::with_clock(StdArc::new(ClosureClock(time_fn)))
    }

    /// Liefert eine Referenz auf den aktiven Zeitport ([`Clock`]).
    pub fn clock(&self) -> &StdArc<dyn Clock> {
        &self.inner.clock
    }

    /// Liefert die aktuelle Konfiguration der Registry.
    pub fn config(&self) -> SnapshotRegistryConfig {
        *self.inner.config.lock()
    }

    /// Setzt eine neue Konfiguration für die Registry.
    pub fn set_config(&mut self, config: SnapshotRegistryConfig) {
        *self.inner.config.lock() = config;
    }

    /// Liefert die Untergrenze für Garbage Collection (älteste aktive Snapshot-Sequenz).
    /// Entspricht dem Vertrag für Store-Kompaktierung und ist äquivalent zu `min_read_snapshot()`.
    #[inline]
    pub fn oldest_active_snapshot(&self) -> Option<u64> {
        self.min_read_snapshot()
    }

    /// Versucht, einen Lese-Snapshot zu registrieren.
    ///
    /// Im Gegensatz zu `register` schlägt diese Methode fail-closed mit `ContextraError::LimitExceeded` fehl,
    /// wenn die konfigurierte Maximalanzahl aktiver Snapshots (`max_active_snapshots`) erreicht ist.
    pub fn try_register(&self, seq_no: u64) -> Result<SnapshotGuard> {
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.try_register_at(seq_no, now_nanos)
    }

    /// Versucht, einen Lese-Snapshot zu einem expliziten Nanosekunden-Zeitstempel zu registrieren.
    pub fn try_register_at(&self, seq_no: u64, at_nanos: u64) -> Result<SnapshotGuard> {
        self.try_register_for_tenant_at(None, seq_no, at_nanos)
    }

    /// Versucht, einen Lese-Snapshot für einen bestimmten Mandanten zu registrieren.
    pub fn try_register_for_tenant(&self, tenant: TenantId, seq_no: u64) -> Result<SnapshotGuard> {
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.try_register_for_tenant_at(Some(tenant), seq_no, now_nanos)
    }

    fn insert_meta_locked(
        &self,
        active: &mut BTreeMap<u64, Vec<SnapshotMeta>>,
        kind: RegistrationKind,
        tenant: Option<TenantId>,
        seq_no: u64,
        at_nanos: u64,
    ) -> (RegistrationId, Arc<AtomicBool>) {
        let id = RegistrationId(self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let revoked = Arc::new(AtomicBool::new(false));
        active.entry(seq_no).or_default().push(SnapshotMeta {
            id,
            kind,
            tenant,
            created_at: at_nanos,
            revoked: Arc::clone(&revoked),
        });
        self.inner.update_min(active);
        (id, revoked)
    }

    fn register_guard_unbounded(
        &self,
        tenant: Option<TenantId>,
        seq_no: u64,
        at_nanos: u64,
    ) -> SnapshotGuard {
        let seq_no = seq_no & !TOMBSTONE_BIT;
        let mut active = self.inner.active.lock();
        let (id, revoked) = self.insert_meta_locked(
            &mut active,
            RegistrationKind::Guard,
            tenant,
            seq_no,
            at_nanos,
        );
        SnapshotGuard {
            registry: Arc::clone(&self.inner),
            id,
            seq_no,
            tenant,
            revoked,
        }
    }

    /// Versucht, einen Lese-Snapshot für einen Mandanten zu einem expliziten Zeitstempel zu registrieren.
    pub fn try_register_for_tenant_at(
        &self,
        tenant: Option<TenantId>,
        seq_no: u64,
        at_nanos: u64,
    ) -> Result<SnapshotGuard> {
        let seq_no = seq_no & !TOMBSTONE_BIT;
        let max_active = self.config().max_active_snapshots;
        let mut active = self.inner.active.lock();

        let total_active: usize = active.values().map(|v| v.len()).sum();
        if total_active >= max_active {
            return Err(ContextraError::limit_exceeded(
                max_active,
                format!(
                    "Snapshot registry capacity exceeded ({} active snapshots >= max {})",
                    total_active, max_active
                ),
            ));
        }

        let (id, revoked) = self.insert_meta_locked(
            &mut active,
            RegistrationKind::Guard,
            tenant,
            seq_no,
            at_nanos,
        );
        Ok(SnapshotGuard {
            registry: Arc::clone(&self.inner),
            id,
            seq_no,
            tenant,
            revoked,
        })
    }

    /// Registriert einen Lese-Snapshot und liefert einen RAII-Guard ([`SnapshotGuard`]) zurück.
    ///
    /// Sobald der Guard den Gültigkeitsbereich verlässt (Drop), wird der Snapshot
    /// automatisch deregistriert.
    ///
    /// ### Ablauf:
    /// 1. Zeitstempel über die Systemuhr erfassen.
    /// 2. Delegieren an [`SnapshotRegistry::register_at`].
    pub fn register(&self, seq_no: u64) -> SnapshotGuard {
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.register_at(seq_no, now_nanos)
    }

    /// Registriert einen Lese-Snapshot für einen bestimmten Mandanten.
    pub fn register_for_tenant(&self, tenant: TenantId, seq_no: u64) -> SnapshotGuard {
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.register_for_tenant_at(tenant, seq_no, now_nanos)
    }

    /// Registriert einen Lese-Snapshot für einen bestimmten Mandanten mit explizitem Zeitstempel.
    pub fn register_for_tenant_at(
        &self,
        tenant: TenantId,
        seq_no: u64,
        at_nanos: u64,
    ) -> SnapshotGuard {
        self.register_guard_unbounded(Some(tenant), seq_no, at_nanos)
    }

    /// Registriert einen Lese-Snapshot mit explizitem Zeitstempel ohne Mandantenzuordnung.
    pub fn register_at(&self, seq_no: u64, at_nanos: u64) -> SnapshotGuard {
        self.register_guard_unbounded(None, seq_no, at_nanos)
    }

    /// Liefert die kleinste Sequenznummer aller derzeit aktiven Snapshots (`u64::MAX`, falls keine aktiv).
    #[inline]
    pub fn min_active_seqno(&self) -> u64 {
        self.inner.min_active_seqno.load(Ordering::Acquire)
    }

    /// Wie [`Self::min_active_seqno`], jedoch ohne dauerhafte Pins: die Grenze für physisches
    /// Löschen (`L-4`).
    #[cfg(not(contextra_loom))]
    #[inline]
    pub(crate) fn min_reader_seqno(&self) -> u64 {
        self.inner.min_reader_seqno.load(Ordering::Acquire)
    }

    /// Liefert die kleinste Snapshot-Sequenznummer als `Option<u64>` (ohne Sentinel).
    #[inline]
    pub fn min_read_snapshot(&self) -> Option<u64> {
        let val = self.inner.min_active_seqno.load(Ordering::Acquire);
        if val == NO_ACTIVE_SNAPSHOT_SEQ {
            None
        } else {
            Some(val)
        }
    }

    /// Berechnet die minimale Sequenznummer für die Kompaktierung (GC-Grenze) ohne Sentinel.
    #[inline]
    pub fn min_for_compaction(&self, current_seq: u64) -> u64 {
        self.min_read_snapshot().unwrap_or(current_seq)
    }

    /// Pinnt die aktuell sichtbare Sequenz atomar zur `active`-Sperre (`I-4`, `D-79`, Loom **L1**).
    ///
    /// Lädt `visible.load(Ordering::Acquire)` **innerhalb** von `active.lock()`, sodass
    /// [`Self::gc_horizon`] niemals einen gleichzeitig gepinnten kleineren Snapshot überholt.
    pub fn pin_current(&self, visible: &AtomicU64) -> SnapshotGuard {
        let now_nanos = self.inner.clock.monotonic_nanos();
        let mut active = self.inner.active.lock();
        let seq_no = visible.load(Ordering::Acquire) & !TOMBSTONE_BIT;
        let (id, revoked) = self.insert_meta_locked(
            &mut active,
            RegistrationKind::Guard,
            None,
            seq_no,
            now_nanos,
        );
        SnapshotGuard {
            registry: Arc::clone(&self.inner),
            id,
            seq_no,
            tenant: None,
            revoked,
        }
    }

    /// Wie [`Self::pin_current`], jedoch mandantenbezogen und fail-closed bei Kapazitätslimit (`I-4`).
    pub fn try_pin_current(
        &self,
        tenant: Option<TenantId>,
        visible: &AtomicU64,
    ) -> Result<SnapshotGuard> {
        let now_nanos = self.inner.clock.monotonic_nanos();
        let max_active = self.config().max_active_snapshots;
        let mut active = self.inner.active.lock();
        let seq_no = visible.load(Ordering::Acquire) & !TOMBSTONE_BIT;

        let total_active: usize = active.values().map(|v| v.len()).sum();
        if total_active >= max_active {
            return Err(ContextraError::limit_exceeded(
                max_active,
                format!(
                    "Snapshot registry capacity exceeded ({} active snapshots >= max {})",
                    total_active, max_active
                ),
            ));
        }

        let (id, revoked) = self.insert_meta_locked(
            &mut active,
            RegistrationKind::Guard,
            tenant,
            seq_no,
            now_nanos,
        );
        Ok(SnapshotGuard {
            registry: Arc::clone(&self.inner),
            id,
            seq_no,
            tenant,
            revoked,
        })
    }

    // Nur die Löschung braucht das; unter Loom gibt es sie nicht (`lib.rs`).
    #[cfg(not(contextra_loom))]
    /// Trennmarke zwischen bisherigen und späteren Registrierungen für
    /// [`Self::min_older_than`]. Die `active`-Sperre ordnet sie gegen jedes Registrieren.
    pub(crate) fn registration_mark(&self) -> u64 {
        let _active = self.inner.active.lock();
        self.inner.next_id.load(Ordering::Relaxed)
    }

    #[cfg(not(contextra_loom))]
    /// Kleinste Sequenz `<= up_to`, die ein vor `mark` entstandener Leser (`Guard`) noch hält.
    /// Dauerhafte Pins zählen nicht: Sie verfallen nie und hielten die Löschung für immer auf.
    /// Diese Menge kann nur schrumpfen, ein Warten auf sie kann also nicht ausgehungert werden.
    pub(crate) fn min_older_than(&self, mark: u64, up_to: u64) -> Option<u64> {
        let active = self.inner.active.lock();
        active
            .range(..=up_to)
            .find(|(_, metas)| {
                metas
                    .iter()
                    .any(|meta| meta.kind == RegistrationKind::Guard && meta.id.0 < mark)
            })
            .map(|(&seq, _)| seq)
    }

    /// Berechnet `min(visible, active.min())` unter derselben `active`-Sperre wie
    /// [`Self::pin_current`] (`I-4`, `D-79`, Loom **L1**).
    pub fn gc_horizon(&self, visible: &AtomicU64) -> u64 {
        let active = self.inner.active.lock();
        let vis = visible.load(Ordering::Acquire) & !TOMBSTONE_BIT;
        match active.keys().next().copied() {
            Some(min_active) => vis.min(min_active),
            None => vis,
        }
    }

    /// Widerruft alle Registrierungen (`Guard` und `Pin`) des Mandanten im Bereich
    /// `seq ∈ range ∧ seq <= gated_seq`.
    ///
    /// Mandantenlose Registrierungen (`tenant == None`) bleiben bewusst erhalten (K-21);
    /// der Kernel behandelt sie über das Gate und nutzt [`SnapshotRegistry::revoke_covering_report`].
    ///
    /// # Fehler / # Crash
    /// Fehlt nie und panikt nicht.
    pub fn revoke_covering(
        &self,
        tenant: TenantId,
        range: std::ops::Range<u64>,
        gated_seq: u64,
    ) -> usize {
        self.revoke_covering_report(tenant, range, gated_seq)
            .revoked
    }

    /// Widerruft alle Registrierungen (`Guard` und `Pin`) des Mandanten im Bereich
    /// `seq ∈ range ∧ seq <= gated_seq` und liefert einen [`RevokeReport`].
    ///
    /// Setzt für jede entfernte Registrierung das atomare `revoked`-Flag (`Release`),
    /// sodass lebende [`SnapshotGuard`]s über [`SnapshotGuard::is_revoked`] abbrechen können.
    ///
    /// Mandantenlose Registrierungen (`tenant == None`) bleiben bewusst erhalten (K-21);
    /// ihre Anzahl und kleinste Sequenznummer im Bereich werden im Bericht ausgewiesen,
    /// damit der Kernel sie über das Gate bzw. `OverlappingSnapshotPinned` behandeln kann.
    ///
    /// # Fehler / # Crash
    /// Fehlt nie und panikt nicht.
    pub fn revoke_covering_report(
        &self,
        tenant: TenantId,
        range: std::ops::Range<u64>,
        gated_seq: u64,
    ) -> RevokeReport {
        if range.is_empty() || gated_seq < range.start {
            return RevokeReport {
                revoked: 0,
                retained_tenantless: 0,
                retained_min_seq: None,
            };
        }

        let upper = (range.end - 1).min(gated_seq);
        let mut active = self.inner.active.lock();
        let mut revoked = 0usize;
        let mut retained_tenantless = 0usize;
        let mut retained_min_seq: Option<u64> = None;
        let mut empty_keys = Vec::new();

        for (&seq, metas) in active.range_mut(range.start..=upper) {
            metas.retain(|meta| {
                if meta.tenant == Some(tenant) {
                    meta.revoked.store(true, Ordering::Release);
                    revoked += 1;
                    false
                } else {
                    if meta.tenant.is_none() {
                        retained_tenantless += 1;
                        retained_min_seq = Some(retained_min_seq.map_or(seq, |m| m.min(seq)));
                    }
                    true
                }
            });
            if metas.is_empty() {
                empty_keys.push(seq);
            }
        }

        for seq in empty_keys {
            active.remove(&seq);
        }

        if revoked > 0 {
            self.inner.update_min(&active);
        }

        RevokeReport {
            revoked,
            retained_tenantless,
            retained_min_seq,
        }
    }

    /// Liefert alle aktiven Registrierungen mit `seq <= up_to`, aufsteigend nach Sequenz.
    /// Höchstens `limit` Einträge.
    ///
    /// Dient der Gate-Ende-Prüfung (I-9) und Diagnose ohne Schlüsselmaterial.
    /// Der `active`-Mutex wird nur für die Dauer des Kopierens gehalten.
    ///
    /// # Fehler / # Crash
    /// Fehlt nie und panikt nicht.
    pub fn blockers_up_to(&self, up_to: u64, limit: usize) -> Vec<Blocker> {
        if limit == 0 {
            return Vec::new();
        }
        let now_nanos = self.inner.clock.monotonic_nanos();
        let active = self.inner.active.lock();
        let mut blockers = Vec::with_capacity(limit.min(active.len()));

        'outer: for (&seq, metas) in active.range(..=up_to) {
            for meta in metas {
                if blockers.len() >= limit {
                    break 'outer;
                }
                blockers.push(Blocker {
                    seq,
                    kind: meta.kind,
                    tenant: meta.tenant,
                    age: Duration::from_nanos(now_nanos.saturating_sub(meta.created_at)),
                });
            }
        }

        blockers
    }

    /// Dauerhaftes Pinnen einer Sequenznummer (z. B. für SAOS Checkpoints oder Backups),
    /// ohne einen RAII-Guard zu halten.
    ///
    /// Muss manuell über [`SnapshotRegistry::unpin`] wieder freigegeben werden.
    pub fn pin(&self, seq_no: u64) {
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.pin_at(seq_no, now_nanos);
    }

    /// Pinnt eine Sequenznummer für einen Mandanten bezogen auf die aktuelle Systemuhr.
    pub fn pin_for_tenant(&self, tenant: TenantId, seq_no: u64) {
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.pin_for_tenant_at(tenant, seq_no, now_nanos);
    }

    /// Pinnt eine Sequenznummer für einen Mandanten zu einem expliziten Zeitstempel.
    pub fn pin_for_tenant_at(&self, tenant: TenantId, seq_no: u64, at_nanos: u64) {
        let seq_no = seq_no & !TOMBSTONE_BIT;
        let mut active = self.inner.active.lock();
        self.insert_meta_locked(
            &mut active,
            RegistrationKind::Pin,
            Some(tenant),
            seq_no,
            at_nanos,
        );
    }

    /// Pinnt eine Sequenznummer zu einem expliziten Zeitstempel.
    pub fn pin_at(&self, seq_no: u64, at_nanos: u64) {
        let seq_no = seq_no & !TOMBSTONE_BIT;
        let mut active = self.inner.active.lock();
        self.insert_meta_locked(&mut active, RegistrationKind::Pin, None, seq_no, at_nanos);
    }

    /// Hebt die älteste [`RegistrationKind::Pin`]-Registrierung für `seq_no` auf
    /// und aktualisiert den minimal aktiven Wasserstand.
    ///
    /// Berührt niemals [`RegistrationKind::Guard`]-Registrierungen. Existiert kein
    /// Pin für `seq_no`, ist der Aufruf ein No-op.
    pub fn unpin(&self, seq_no: u64) {
        let seq_no = seq_no & !TOMBSTONE_BIT;
        let mut active = self.inner.active.lock();
        if let Some(metas) = active.get_mut(&seq_no) {
            if let Some((pos, _)) = metas
                .iter()
                .enumerate()
                .filter(|(_, m)| m.kind == RegistrationKind::Pin)
                .min_by_key(|(_, m)| (m.created_at, m.id))
            {
                metas.swap_remove(pos);
                if metas.is_empty() {
                    active.remove(&seq_no);
                }
                self.inner.update_min(&active);
            }
        }
    }

    /// Findet den am längsten aktiven Snapshot bezüglich des Nanosekunden-Zeitstempels `now_nanos`.
    ///
    /// Liefert `Some((seq_no, duration))` oder `None`, falls aktuell keine Snapshots aktiv sind.
    /// Dient der Diagnose von "hängenden" Lese-Transaktionen, die die Garbage Collection blockieren.
    pub fn longest_active_pin_at(&self, now_nanos: u64) -> Option<(u64, Duration)> {
        let active = self.inner.active.lock();
        let mut longest: Option<(u64, Duration)> = None;

        for (&seq_no, metas) in active.iter() {
            for meta in metas {
                let duration = Duration::from_nanos(now_nanos.saturating_sub(meta.created_at));
                match longest {
                    None => longest = Some((seq_no, duration)),
                    Some((_, max_duration)) if duration > max_duration => {
                        longest = Some((seq_no, duration));
                    }
                    _ => {}
                }
            }
        }

        longest
    }

    /// Findet den am längsten aktiven Snapshot bezogen auf die aktuelle Systemuhr.
    pub fn longest_active_pin(&self) -> Option<(u64, Duration)> {
        self.longest_active_pin_at(self.inner.clock.monotonic_nanos())
    }

    /// Bereinigt überalterte Registrierungen gemäß [`ReapPolicy`] bezogen auf `now_nanos`.
    ///
    /// - `Pin`-Registrierungen älter als `policy.max_pin_age` werden entfernt.
    /// - `Guard`-Registrierungen werden nur entfernt, wenn `policy.max_guard_age = Some(..)`
    ///   gesetzt ist und ihr Alter diesen Schwellenwert überschreitet.
    /// - Für jede entfernte Registrierung wird `revoked = true` (`Release`) gesetzt.
    /// - Aktualisiert `min_active_seqno` und liefert die entfernten Einträge sortiert nach
    ///   `(seq, age)`.
    ///
    /// # Fehler / # Crash
    /// Fehlt nie und panikt nicht.
    /// Widerruft Lese-Snapshots, die älter als `max_snapshot_age` (60 s, `D-103`) sind.
    /// Dauerhafte Pins verfallen nicht; nur [`Self::unpin`] gibt sie frei.
    pub fn reap_expired_now(&self) -> Vec<Reaped> {
        let max_age = self.inner.config.lock().max_snapshot_age;
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.reap_expired(
            ReapPolicy {
                max_pin_age: Duration::MAX,
                max_guard_age: Some(max_age),
            },
            now_nanos,
        )
    }

    /// Widerruft alle Registrierungen älter als die Frist aus `policy` (`D-103`)
    /// und liefert die widerrufenen Einträge zurück.
    pub fn reap_expired(&self, policy: ReapPolicy, now_nanos: u64) -> Vec<Reaped> {
        let max_pin_nanos = u64::try_from(policy.max_pin_age.as_nanos()).unwrap_or(u64::MAX);
        let max_guard_nanos = policy
            .max_guard_age
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));

        let mut reaped = Vec::new();
        let mut active = self.inner.active.lock();
        let mut seqs_to_remove = Vec::new();

        for (&seq, metas) in active.iter_mut() {
            metas.retain(|meta| {
                let age_nanos = now_nanos.saturating_sub(meta.created_at);
                let expired = match meta.kind {
                    RegistrationKind::Pin => age_nanos > max_pin_nanos,
                    RegistrationKind::Guard => {
                        max_guard_nanos.is_some_and(|max_g| age_nanos > max_g)
                    }
                };
                if expired {
                    meta.revoked.store(true, Ordering::Release);
                    reaped.push(Reaped {
                        seq,
                        kind: meta.kind,
                        tenant: meta.tenant,
                        age: Duration::from_nanos(age_nanos),
                    });
                    false
                } else {
                    true
                }
            });
            if metas.is_empty() {
                seqs_to_remove.push(seq);
            }
        }

        for seq in seqs_to_remove {
            active.remove(&seq);
        }

        if !reaped.is_empty() {
            self.inner.update_min(&active);
            reaped.sort_by_key(|r| (r.seq, r.age));
        }

        reaped
    }

    /// Bereinigt und entfernt alle aktiven Snapshot-Pins und Guards, die älter als `max_pin_duration` sind
    /// (ohne Bericht, nur Tests; neue Aufrufer nutzen [`SnapshotRegistry::reap_expired`]).
    ///
    /// ### Ablauf:
    /// 1. Berechne Schwellenwert in Nanosekunden.
    /// 2. Iteriere über alle aktiven Snapshots und entferne überalterte Zeitstempel.
    /// 3. Entferne leere Einträge vollständig aus der Map.
    /// 4. Aktualisiere `min_active_seqno` atomar.
    /// 5. Gib die sortierte, deduplizierte Liste aller entfernten Sequenznummern zurück.
    pub fn reap_expired_pins_at(&self, max_pin_duration: Duration, now_nanos: u64) -> Vec<u64> {
        let max_nanos = u64::try_from(max_pin_duration.as_nanos()).unwrap_or(u64::MAX);
        let mut expired_seqs = Vec::new();
        let mut active = self.inner.active.lock();

        let mut seqs_to_remove = Vec::new();
        for (&seq_no, metas) in active.iter_mut() {
            metas.retain(|meta| {
                if now_nanos.saturating_sub(meta.created_at) > max_nanos {
                    meta.revoked.store(true, Ordering::Release);
                    expired_seqs.push(seq_no);
                    false
                } else {
                    true
                }
            });
            if metas.is_empty() {
                seqs_to_remove.push(seq_no);
            }
        }

        for seq in seqs_to_remove {
            active.remove(&seq);
        }

        self.inner.update_min(&active);
        expired_seqs.sort_unstable();
        expired_seqs.dedup();
        expired_seqs
    }

    /// Bereinigt alle überalterten Snapshot-Pins und Guards bezogen auf die aktuelle Uhrzeit
    /// (ohne Bericht, nur Tests; neue Aufrufer nutzen [`SnapshotRegistry::reap_expired`]).
    pub fn reap_expired_pins(&self, max_pin_duration: Duration) -> Vec<u64> {
        let now_nanos = self.inner.clock.monotonic_nanos();
        self.reap_expired_pins_at(max_pin_duration, now_nanos)
    }
}

impl Inner {
    // Interne Freigabe ausschließlich über die eindeutige RegistrationId.
    // Wird die ID nicht gefunden (bereits entzogen oder gereapt), ist dies ein No-op.
    pub(crate) fn release_by_id(&self, seq_no: u64, id: RegistrationId) {
        let seq_no = seq_no & !TOMBSTONE_BIT;
        let mut active = self.active.lock();
        if let Some(metas) = active.get_mut(&seq_no) {
            if let Some(pos) = metas.iter().position(|m| m.id == id) {
                metas.swap_remove(pos);
                if metas.is_empty() {
                    active.remove(&seq_no);
                }
                self.update_min(&active);
            }
        }
    }

    // Aktualisiert die atomare minimale Sequenznummer.
    // NOTE: u64::MAX ist der korrekte Standardwert, wenn keine Snapshots aktiv sind.
    // Dadurch darf die LSM-Compaction ALLE Tombstones aufräumen, da alle Datensätze seq_no < u64::MAX haben.
    // Ordering::Release stellt sicher, dass alle Vorab-Änderungen an der Datenstruktur für Leser sichtbar werden.
    fn update_min(&self, active: &BTreeMap<u64, Vec<SnapshotMeta>>) {
        let min = active
            .keys()
            .next()
            .copied()
            .unwrap_or(NO_ACTIVE_SNAPSHOT_SEQ);
        self.min_active_seqno.store(min, Ordering::Release);
        let reader = active
            .iter()
            .find(|(_, metas)| metas.iter().any(|m| m.kind == RegistrationKind::Guard))
            .map_or(NO_ACTIVE_SNAPSHOT_SEQ, |(&seq, _)| seq);
        self.min_reader_seqno.store(reader, Ordering::Release);
    }
}

/// RAII-Guard (Resource Acquisition Is Initialization) für einen aktiven Lese-Snapshot.
///
/// Hält einen Snapshot in der [`SnapshotRegistry`] gepinnt, solange die Instanz existiert.
/// Beim Verlassen des Gültigkeitsbereichs (`Drop`) wird der Snapshot automatisch deregistriert.
pub struct SnapshotGuard {
    registry: Arc<Inner>,
    id: RegistrationId,
    seq_no: u64,
    tenant: Option<TenantId>,
    revoked: Arc<AtomicBool>,
}

impl SnapshotGuard {
    /// Liefert die Sequenznummer, die durch diesen Guard geschützt wird.
    pub fn seq_no(&self) -> u64 {
        self.seq_no
    }

    /// Typisierte `CommitSeq` dieses Snapshots. `seq_no` stammt aus `visible_seq`, das nur
    /// mit `CommitSeq`s aus WAL-Frames veröffentlicht wird; die Rückwandlung bleibt im Store
    /// beim `D-94`-Dekoder, Aufrufer brauchen kein `CommitSeq::from_wire`.
    pub fn commit_seq(&self) -> contextra_types::CommitSeq {
        crate::vis_table::ins_from_wire(self.seq_no)
    }

    /// Liefert den zugeordneten Mandanten, falls angegeben.
    pub fn tenant(&self) -> Option<TenantId> {
        self.tenant
    }

    /// Prüft, ob dieser Snapshot durch [`SnapshotRegistry::revoke_covering`] oder
    /// [`SnapshotRegistry::reap_expired`] widerrufen wurde (`Acquire`-Load).
    ///
    /// # Fehler / # Crash
    /// Fehlt nie und panikt nicht.
    pub fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }

    /// Prüft, ob der Snapshot noch gültig ist; liefert `SnapshotExpired { seq }`, falls widerrufen (`D-103`).
    pub fn check_valid(&self) -> Result<()> {
        if self.is_revoked() {
            return Err(ContextraError::SnapshotExpired { seq: self.seq_no });
        }
        Ok(())
    }
}

impl Drop for SnapshotGuard {
    // Automatische Deregistrierung beim Droppen des Guards über die eindeutige ID.
    fn drop(&mut self) {
        self.registry.release_by_id(self.seq_no, self.id);
    }
}

#[cfg(all(test, not(contextra_loom)))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests;
