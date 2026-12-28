//! # Sperren mit Rang als Typparameter (`INV-LOCK-1`, `SPEC §4 R-5`, `B-533`)
//!
//! Wer eine Sperre nimmt, legt einen [`LockScope`] vor. Er trägt den höchsten gehaltenen Rang,
//! und `const { assert!(RANK > HELD) }` lässt eine falsche Reihenfolge nicht übersetzen. Die
//! Prüfung feuert erst bei der Codeerzeugung, `cargo check` allein genügt nicht.
//!
//! Solange ein Guard lebt, ist der vorgelegte Scope ausgeliehen; weiter geht es nur über den
//! Scope des Guards. Dafür sorgt das leere `Drop` von [`Held`]: Ohne es endete die Ausleihe mit
//! der letzten Nutzung, und unter dem noch gesperrten Guard ließe sich ein kleinerer Rang nehmen.
//!
//! Aufsteigende Ränge übersetzen:
//!
//! ```
//! use contextra_store::lsm::ranked_mutex::{LockScope, RankedMutex};
//! let low = RankedMutex::<u32, 20>::new(0);
//! let high = RankedMutex::<u32, 30>::new(0);
//! LockScope::with_root(|root| {
//!     let mut a = low.lock(root);
//!     let _b = high.lock(a.scope_mut());
//! })
//! .unwrap();
//! ```
//!
//! Kleinerer Rang unter größerem nicht:
//!
//! ```compile_fail
//! use contextra_store::lsm::ranked_mutex::{LockScope, RankedMutex};
//! let low = RankedMutex::<u32, 20>::new(0);
//! let high = RankedMutex::<u32, 30>::new(0);
//! LockScope::with_root(|root| {
//!     let mut a = high.lock(root);
//!     let _b = low.lock(a.scope_mut());
//! })
//! .unwrap();
//! ```
//!
//! Gleicher Rang nicht:
//!
//! ```compile_fail
//! use contextra_store::lsm::ranked_mutex::{LockScope, RankedMutex};
//! let one = RankedMutex::<u32, 30>::new(0);
//! let two = RankedMutex::<u32, 30>::new(0);
//! LockScope::with_root(|root| {
//!     let mut a = one.lock(root);
//!     let _b = two.lock(a.scope_mut());
//! })
//! .unwrap();
//! ```
//!
//! Am Guard vorbei über den äußeren Scope nicht, auch wenn der Guard nicht mehr benutzt wird:
//!
//! ```compile_fail
//! use contextra_store::lsm::ranked_mutex::{LockScope, RankedMutex};
//! let low = RankedMutex::<u32, 20>::new(0);
//! let high = RankedMutex::<u32, 30>::new(0);
//! LockScope::with_root(|root| {
//!     let _a = high.lock(root);
//!     let _b = low.lock(root);
//! })
//! .unwrap();
//! ```
//!
//! Nach der Freigabe ist der Scope wieder frei:
//!
//! ```
//! use contextra_store::lsm::ranked_mutex::{LockScope, RankedMutex};
//! let low = RankedMutex::<u32, 20>::new(0);
//! let high = RankedMutex::<u32, 30>::new(0);
//! LockScope::with_root(|root| {
//!     let a = high.lock(root);
//!     drop(a);
//!     let _b = low.lock(root);
//! })
//! .unwrap();
//! ```

use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::time::Duration;

use contextra_types::{ContextraError, Result};

use crate::sync::{Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Rang des leeren Scopes; keine Sperre darf ihn tragen.
pub const RANK_ROOT: u8 = 0;
/// Einmalige Verdichtung bis zum Entfernen ihrer Eingaben (`L-4`).
/// (Hinweis: in `lock_order.rs` als `u32 = 40` geführt.)
pub const RANK_COMPACTION_GATE: u8 = 7;
/// Lese-/Schreib-Tor zwischen Verdichtung/Segment-Merge und Siegel (`B-595`).
/// (Hinweis: in `lock_order.rs` als `u32 = 50` geführt.)
pub const RANK_REWRITE_GATE: u8 = 9;
/// Serialisiert Flush-Commit, Segment-Merge-Publikation und Erase-Umschaltung.
/// (Hinweis: in `lock_order.rs` als `u32 = 100` geführt.)
pub const RANK_FLUSH_MUTEX: u8 = 10;
/// Serialisiert Erasure-Phasen und Journal-Fortschreibung.
/// (Hinweis: in `lock_order.rs` als `u32 = 150` geführt.)
pub const RANK_ERASURE_KERNEL: u8 = 14;
/// Schützt Manifest-Batch-Publikation gegen gleichzeitige Katalog-Umschaltungen.
/// (Hinweis: in `lock_order.rs` als `u32 = 350` geführt.)
pub const RANK_CATALOG_MUTEX: u8 = 20;
/// Schützt aktive/immutable MemTables im RAM; kurze Haltedauer ohne Datei-I/O.
/// (Hinweis: in `lock_order.rs` als `u32 = 400` geführt.)
pub const RANK_STATE_RWLOCK: u8 = 24;
/// Schützt die aktuelle SSTable-Liste im RAM; Leser klonen nur Arc-Handles.
/// (Hinweis: in `lock_order.rs` als `u32 = 600` geführt.)
pub const RANK_SSTABLES_RWLOCK: u8 = 26;
/// Serialisiert Subject-DEK-/Hold-DEK-Operationen auf `keys/subjects.kdb`.
/// (Hinweis: in `lock_order.rs` als `u32 = 250` geführt; liegt dort vor `catalog_mutex`,
/// im am Code erhobenen `LOCK_INVENTORY` dagegen hinter `sstables` wegen
/// `StoreErasureKernel::state -> KeyRegistry::rotation_lock -> Manifest::store`.)
pub const RANK_KEY_REGISTRY: u8 = 28;
/// Serialisiert Manifest-Appends und Rollover inkl. durablem `fsync`.
/// (Hinweis: in `lock_order.rs` als `u32 = 800` geführt; liegt dort hinter
/// `MemTable::shards`, im `LOCK_INVENTORY` jedoch strikt davor.)
pub const RANK_MANIFEST_MUTEX: u8 = 32;
/// Schreibreihenfolge der Pending-Delete-Liste; wird über Datei-I/O gehalten.
pub const RANK_PENDING_IO: u8 = 38;
/// Einträge der Pending-Delete-Liste, nie über I/O.
pub const RANK_PENDING_DEL: u8 = 40;
/// Weck- und Stoppsignal des Aufräum-Arbeiters.
pub const RANK_PENDING_SIGNAL: u8 = 41;
/// Shards der In-Memory-MemTable; Blattsperre ohne Datei-I/O.
pub const RANK_MEMTABLE_SHARDS: u8 = 50;
/// S3-FIFO-Block-Cache-Shard; Blattsperre ohne Datei-I/O.
pub const RANK_BLOCK_CACHE: u8 = 52;
/// Legal-Hold-Koordinator; liegt strikt vor `StoreGate::snap`.
pub const RANK_HOLD_COORD: u8 = 53;
/// ReadGate-Snapshot; darf unter `HoldCoordinator::state` genommen werden.
pub const RANK_ERASURE_GATE: u8 = 54;
/// Synchrones Pin-/Snapshot-Register, nie über `.await`.
/// (Hinweis: in `lock_order.rs` als `u32 = 970` geführt.)
pub const RANK_SNAPSHOT_REGISTRY: u8 = 56;

#[cfg(not(contextra_loom))]
std::thread_local! {
    static ROOT_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Loom-Threads teilen sich einen OS-Thread.
#[cfg(contextra_loom)]
loom::thread_local! {
    static ROOT_ACTIVE: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

/// Zeuge ohne Inhalt für den höchsten gehaltenen Rang (`!Send`, `!Sync`).
pub struct LockScope<const HELD: u8> {
    _not_send: PhantomData<*mut ()>,
}

impl<const HELD: u8> LockScope<HELD> {
    fn token() -> Self {
        Self {
            _not_send: PhantomData,
        }
    }
}

struct RootReset;

impl Drop for RootReset {
    fn drop(&mut self) {
        ROOT_ACTIVE.with(|active| active.set(false));
    }
}

impl LockScope<RANK_ROOT> {
    /// Einstieg je Thread. Ein zweiter, verschachtelter Scope umginge die Prüfung.
    ///
    /// # Fehler
    /// [`ContextraError::Internal`], wenn auf diesem Thread schon ein Scope offen ist.
    pub fn with_root<R>(f: impl FnOnce(&mut Self) -> R) -> Result<R> {
        if ROOT_ACTIVE.with(|active| active.replace(true)) {
            return Err(ContextraError::Internal(
                "INV-LOCK-1: verschachteltes LockScope::with_root".into(),
            ));
        }
        let _reset = RootReset;
        Ok(f(&mut Self::token()))
    }
}

/// Bindet die Ausleihe des äußeren Scopes an die Lebenszeit des Guards.
struct Held<'s, const RANK: u8> {
    scope: LockScope<RANK>,
    _parent: PhantomData<&'s mut ()>,
}

impl<const RANK: u8> Held<'_, RANK> {
    fn new() -> Self {
        Self {
            scope: LockScope::token(),
            _parent: PhantomData,
        }
    }
}

// Absichtlich leer, siehe Modulkopf. Nicht entfernen.
impl<const RANK: u8> Drop for Held<'_, RANK> {
    fn drop(&mut self) {}
}

/// Mutex mit festem Rang.
#[derive(Debug)]
pub struct RankedMutex<T, const RANK: u8> {
    inner: Mutex<T>,
}

impl<T, const RANK: u8> RankedMutex<T, RANK> {
    /// Neue Sperre.
    pub fn new(value: T) -> Self {
        const { assert!(RANK > RANK_ROOT, "INV-LOCK-1: Rang 0 ist reserviert") };
        Self {
            inner: Mutex::new(value),
        }
    }

    /// Sperrt. Übersetzt nur bei `RANK > HELD`.
    pub fn lock<'m, 's, const HELD: u8>(
        &'m self,
        _scope: &'s mut LockScope<HELD>,
    ) -> RankedMutexGuard<'m, 's, T, RANK> {
        const { assert!(RANK > HELD, "INV-LOCK-1: Rang muss strikt steigen") };
        RankedMutexGuard {
            guard: self.inner.lock(),
            held: Held::new(),
        }
    }

    /// Sperrt ohne zu blockieren. Übersetzt nur bei `RANK > HELD`.
    pub fn try_lock<'m, 's, const HELD: u8>(
        &'m self,
        _scope: &'s mut LockScope<HELD>,
    ) -> Option<RankedMutexGuard<'m, 's, T, RANK>> {
        const { assert!(RANK > HELD, "INV-LOCK-1: Rang muss strikt steigen") };
        self.inner.try_lock().map(|guard| RankedMutexGuard {
            guard,
            held: Held::new(),
        })
    }
}

/// Guard von [`RankedMutex`].
pub struct RankedMutexGuard<'m, 's, T, const RANK: u8> {
    guard: MutexGuard<'m, T>,
    held: Held<'s, RANK>,
}

impl<T, const RANK: u8> RankedMutexGuard<'_, '_, T, RANK> {
    /// Daten und Scope zugleich, für das Nehmen höherer Sperren.
    pub fn split_mut(&mut self) -> (&mut T, &mut LockScope<RANK>) {
        (&mut self.guard, &mut self.held.scope)
    }

    /// Scope für das Nehmen höherer Sperren.
    pub fn scope_mut(&mut self) -> &mut LockScope<RANK> {
        &mut self.held.scope
    }

    /// Wartet auf `cv`; der Rang bleibt belegt.
    #[must_use]
    pub fn wait(self, cv: &Condvar) -> Self {
        let Self { guard, held } = self;
        Self {
            guard: cv.wait(guard),
            held,
        }
    }

    /// Wie [`Self::wait`] mit Obergrenze; `true`, wenn die Frist ablief.
    #[must_use]
    pub fn wait_timeout(self, cv: &Condvar, timeout: Duration) -> (Self, bool) {
        let Self { guard, held } = self;
        let (guard, timed_out) = cv.wait_timeout(guard, timeout);
        (Self { guard, held }, timed_out)
    }
}

impl<T, const RANK: u8> Deref for RankedMutexGuard<'_, '_, T, RANK> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T, const RANK: u8> DerefMut for RankedMutexGuard<'_, '_, T, RANK> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

/// `RwLock` mit festem Rang.
#[derive(Debug)]
pub struct RankedRwLock<T, const RANK: u8> {
    inner: RwLock<T>,
}

impl<T, const RANK: u8> RankedRwLock<T, RANK> {
    /// Neue Sperre.
    pub fn new(value: T) -> Self {
        const { assert!(RANK > RANK_ROOT, "INV-LOCK-1: Rang 0 ist reserviert") };
        Self {
            inner: RwLock::new(value),
        }
    }

    /// Lesesperre. Übersetzt nur bei `RANK > HELD`.
    pub fn read<'m, 's, const HELD: u8>(
        &'m self,
        _scope: &'s mut LockScope<HELD>,
    ) -> RankedRwLockReadGuard<'m, 's, T, RANK> {
        const { assert!(RANK > HELD, "INV-LOCK-1: Rang muss strikt steigen") };
        RankedRwLockReadGuard {
            guard: self.inner.read(),
            held: Held::new(),
        }
    }

    /// Lesesperre ohne zu blockieren. Übersetzt nur bei `RANK > HELD`.
    pub fn try_read<'m, 's, const HELD: u8>(
        &'m self,
        _scope: &'s mut LockScope<HELD>,
    ) -> Option<RankedRwLockReadGuard<'m, 's, T, RANK>> {
        const { assert!(RANK > HELD, "INV-LOCK-1: Rang muss strikt steigen") };
        self.inner.try_read().map(|guard| RankedRwLockReadGuard {
            guard,
            held: Held::new(),
        })
    }

    /// Schreibsperre. Übersetzt nur bei `RANK > HELD`.
    pub fn write<'m, 's, const HELD: u8>(
        &'m self,
        _scope: &'s mut LockScope<HELD>,
    ) -> RankedRwLockWriteGuard<'m, 's, T, RANK> {
        const { assert!(RANK > HELD, "INV-LOCK-1: Rang muss strikt steigen") };
        RankedRwLockWriteGuard {
            guard: self.inner.write(),
            held: Held::new(),
        }
    }

    /// Schreibsperre ohne zu blockieren. Übersetzt nur bei `RANK > HELD`.
    pub fn try_write<'m, 's, const HELD: u8>(
        &'m self,
        _scope: &'s mut LockScope<HELD>,
    ) -> Option<RankedRwLockWriteGuard<'m, 's, T, RANK>> {
        const { assert!(RANK > HELD, "INV-LOCK-1: Rang muss strikt steigen") };
        self.inner.try_write().map(|guard| RankedRwLockWriteGuard {
            guard,
            held: Held::new(),
        })
    }

    /// Liest alle Sperren in `locks` in fester Indexreihenfolge unter demselben Rang.
    ///
    /// Übersetzt nur bei `RANK > HELD`. Durch die feste Reihenfolge `0..N` (von
    /// `[T; N]::map` garantiert) entsteht zwischen zwei Sammel-Lesern kein Zyklus;
    /// Schreiber dürfen niemals mehr als eine Instanz dieses Rangs gleichzeitig halten.
    pub fn read_all<'m, 's, const N: usize, const HELD: u8>(
        locks: [&'m Self; N],
        _scope: &'s mut LockScope<HELD>,
    ) -> RankedRwLockReadAllGuard<'m, 's, T, N, RANK> {
        const { assert!(RANK > HELD, "INV-LOCK-1: Rang muss strikt steigen") };
        // `guards` vor `held`: erst alle Sperren freigeben, dann die Scope-Ausleihe.
        RankedRwLockReadAllGuard {
            guards: locks.map(|lock| lock.inner.read()),
            held: Held::new(),
        }
    }
}

/// Sammel-Lese-Guard für mehrere [`RankedRwLock`] desselben Rangs in fester Indexreihenfolge.
pub struct RankedRwLockReadAllGuard<'m, 's, T, const N: usize, const RANK: u8> {
    guards: [RwLockReadGuard<'m, T>; N],
    held: Held<'s, RANK>,
}

impl<'m, T, const N: usize, const RANK: u8> RankedRwLockReadAllGuard<'m, '_, T, N, RANK> {
    /// Die gehaltenen Lese-Guards in Erwerbsreihenfolge.
    pub fn guards(&self) -> &[RwLockReadGuard<'m, T>; N] {
        &self.guards
    }

    /// Scope für das Nehmen höherer Sperren.
    pub fn scope_mut(&mut self) -> &mut LockScope<RANK> {
        &mut self.held.scope
    }
}

/// Lese-Guard von [`RankedRwLock`].
pub struct RankedRwLockReadGuard<'m, 's, T, const RANK: u8> {
    guard: RwLockReadGuard<'m, T>,
    held: Held<'s, RANK>,
}

impl<T, const RANK: u8> RankedRwLockReadGuard<'_, '_, T, RANK> {
    /// Daten und Scope zugleich.
    pub fn split(&mut self) -> (&T, &mut LockScope<RANK>) {
        (&self.guard, &mut self.held.scope)
    }

    /// Scope für das Nehmen höherer Sperren.
    pub fn scope_mut(&mut self) -> &mut LockScope<RANK> {
        &mut self.held.scope
    }
}

impl<T, const RANK: u8> Deref for RankedRwLockReadGuard<'_, '_, T, RANK> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

/// Schreib-Guard von [`RankedRwLock`].
pub struct RankedRwLockWriteGuard<'m, 's, T, const RANK: u8> {
    guard: RwLockWriteGuard<'m, T>,
    held: Held<'s, RANK>,
}

impl<T, const RANK: u8> RankedRwLockWriteGuard<'_, '_, T, RANK> {
    /// Daten und Scope zugleich.
    pub fn split_mut(&mut self) -> (&mut T, &mut LockScope<RANK>) {
        (&mut self.guard, &mut self.held.scope)
    }

    /// Scope für das Nehmen höherer Sperren.
    pub fn scope_mut(&mut self) -> &mut LockScope<RANK> {
        &mut self.held.scope
    }
}

impl<T, const RANK: u8> Deref for RankedRwLockWriteGuard<'_, '_, T, RANK> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T, const RANK: u8> DerefMut for RankedRwLockWriteGuard<'_, '_, T, RANK> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

/// Eintrag des [`LOCK_INVENTORY`].
#[derive(Debug, Clone, Copy)]
pub struct LockEntry {
    /// Sperre als `Typ::feld`.
    pub name: &'static str,
    /// Rang aus der heutigen Schachtelung.
    pub rank: u8,
    /// Ob unter der Sperre Datei-I/O läuft.
    pub io_under_lock: bool,
}

const fn entry(name: &'static str, rank: u8, io_under_lock: bool) -> LockEntry {
    LockEntry {
        name,
        rank,
        io_under_lock,
    }
}

/// Alle Sperren des Stores (ohne Testcode), aufsteigend nach Rang.
///
/// Die Ränge folgen den am Code erhobenen Schachtelungen ([`NESTINGS`]); Blattsperren haben
/// eigene Ränge, damit keine zwei unbemerkt verschachtelbar gelten. Bis alle auf
/// [`RankedMutex`]/[`RankedRwLock`] umgestellt sind, prüft `lock_order` die alten Ränge zur
/// Laufzeit.
pub const LOCK_INVENTORY: &[LockEntry] = &[
    entry(
        "CompactionEngine::single_flight",
        RANK_COMPACTION_GATE,
        true,
    ),
    entry("LsmPins::counts", 8, true),
    entry("LsmStorage::rewrite_gate", RANK_REWRITE_GATE, true),
    entry("LsmStorage::flush_mutex", RANK_FLUSH_MUTEX, true),
    entry("StoreErasureKernel::state", RANK_ERASURE_KERNEL, true),
    entry("LsmStorage::catalog_mutex", RANK_CATALOG_MUTEX, true),
    entry("LsmStorage::state", RANK_STATE_RWLOCK, false),
    entry("LsmStorage::sstables", RANK_SSTABLES_RWLOCK, false),
    entry("KeyRegistry::rotation_lock", RANK_KEY_REGISTRY, true),
    entry("LsmStorage::sealed_wal_paths", 30, true),
    entry("Manifest::store", RANK_MANIFEST_MUTEX, true),
    entry("Manifest::state", 34, false),
    entry("PendingDelete::io_lock", RANK_PENDING_IO, true),
    entry("PendingDelete::state", RANK_PENDING_DEL, false),
    entry("PendingSignal::state", RANK_PENDING_SIGNAL, false),
    entry("FileLeaseRegistry::active", 42, false),
    entry("StoreIo::ledger", 44, true),
    entry("FileLedger::inner", 46, false),
    entry("MemTable::shards", RANK_MEMTABLE_SHARDS, false),
    entry("S3FifoCacheBackend::state", RANK_BLOCK_CACHE, false),
    entry("HoldCoordinator::state", RANK_HOLD_COORD, false),
    entry("StoreGate::snap", RANK_ERASURE_GATE, false),
    entry("SnapshotRegistry::active", RANK_SNAPSHOT_REGISTRY, false),
    entry("SnapshotRegistry::config", 58, false),
    entry("Pipeline::time_index", 60, false),
    entry("StoreErasureKernel::status_cache", 62, false),
    entry("StoreErasureKernel::open_views_cache", 64, false),
    entry("StoreErasureKernel::sealed_flags_cache", 66, false),
    entry("StoreErasureKernel::global_collapse", 68, false),
    entry("Clock-Zellen (clock)", 70, false),
    entry("Journal::file", 72, true),
    entry("LsmStorage::staged_ssts", 74, false),
    entry("LsmStorage::wal_anchor", 76, false),
    entry("StoreErasureKernel::quarantine_first_seen", 78, true),
    entry("StoreErasureKernel::holds", 79, true),
    entry("Reserve::lock", 80, true),
    entry("KeyRegistry::store", 81, true),
    entry("TokenBucket::state", 82, false),
    entry("MetricsSink-Zellen (metrics_sink)", 84, false),
    entry("StaticKeyMaterialSource::key_stream", 86, false),
    entry("TxBuffer::shards", 88, false),
    entry("TxBuffer::key_shards", 89, false),
    entry("StoreLifetime::dir_lock", 90, false),
    entry("MemoryStore::staged", 91, false),
    entry("MemoryStore::data", 92, false),
    entry("MemoryStore::last_tx", 93, false),
    entry("wal::fault::rules", 94, false),
    entry("wal::fault::sync", 95, false),
    entry("wal::fault::torn", 96, false),
    entry("wal::fault::sync_block", 97, false),
    entry("wal::fault::drop_after_sync_id", 98, false),
];

/// Am Code beobachtete Schachtelungen `(gehalten, darunter genommen)`.
pub const NESTINGS: &[(&str, &str)] = &[
    (
        "CompactionEngine::single_flight",
        "LsmStorage::rewrite_gate",
    ),
    (
        "CompactionEngine::single_flight",
        "LsmStorage::catalog_mutex",
    ),
    ("CompactionEngine::single_flight", "LsmStorage::sstables"),
    ("LsmPins::counts", "SnapshotRegistry::active"),
    ("LsmStorage::rewrite_gate", "LsmStorage::flush_mutex"),
    ("LsmStorage::rewrite_gate", "LsmStorage::catalog_mutex"),
    ("LsmStorage::rewrite_gate", "LsmStorage::sstables"),
    ("LsmStorage::rewrite_gate", "StoreErasureKernel::state"),
    ("LsmStorage::flush_mutex", "LsmStorage::catalog_mutex"),
    ("LsmStorage::flush_mutex", "LsmStorage::state"),
    ("LsmStorage::flush_mutex", "LsmStorage::sstables"),
    ("LsmStorage::flush_mutex", "Manifest::state"),
    ("LsmStorage::flush_mutex", "LsmStorage::staged_ssts"),
    ("LsmStorage::flush_mutex", "LsmStorage::wal_anchor"),
    ("LsmStorage::catalog_mutex", "LsmStorage::wal_anchor"),
    ("StoreErasureKernel::state", "Journal::file"),
    ("StoreErasureKernel::state", "KeyRegistry::rotation_lock"),
    ("StoreErasureKernel::state", "HoldCoordinator::state"),
    ("StoreErasureKernel::state", "StoreGate::snap"),
    ("StoreErasureKernel::state", "StoreErasureKernel::holds"),
    ("HoldCoordinator::state", "StoreGate::snap"),
    ("StoreErasureKernel::state", "SnapshotRegistry::active"),
    ("StoreErasureKernel::state", "Clock-Zellen (clock)"),
    (
        "StoreErasureKernel::state",
        "StoreErasureKernel::status_cache",
    ),
    (
        "StoreErasureKernel::state",
        "StoreErasureKernel::global_collapse",
    ),
    ("LsmStorage::catalog_mutex", "LsmStorage::state"),
    ("LsmStorage::catalog_mutex", "LsmStorage::sstables"),
    ("LsmStorage::catalog_mutex", "LsmStorage::sealed_wal_paths"),
    ("LsmStorage::catalog_mutex", "Manifest::store"),
    ("LsmStorage::catalog_mutex", "PendingDelete::io_lock"),
    ("LsmStorage::catalog_mutex", "LsmStorage::staged_ssts"),
    ("LsmStorage::state", "LsmStorage::sstables"),
    ("LsmStorage::state", "LsmStorage::sealed_wal_paths"),
    ("LsmStorage::state", "MemTable::shards"),
    ("LsmStorage::sealed_wal_paths", "Manifest::state"),
    ("LsmStorage::sealed_wal_paths", "PendingDelete::io_lock"),
    ("KeyRegistry::rotation_lock", "Manifest::store"),
    ("KeyRegistry::rotation_lock", "KeyRegistry::store"),
    ("Manifest::store", "Manifest::state"),
    ("Manifest::store", "StoreIo::ledger"),
    ("PendingDelete::io_lock", "PendingDelete::state"),
    ("PendingDelete::io_lock", "PendingSignal::state"),
    ("PendingDelete::io_lock", "FileLeaseRegistry::active"),
    ("PendingDelete::io_lock", "StoreIo::ledger"),
    ("StoreIo::ledger", "FileLedger::inner"),
    (
        "StoreErasureKernel::status_cache",
        "StoreErasureKernel::open_views_cache",
    ),
    (
        "StoreErasureKernel::status_cache",
        "StoreErasureKernel::sealed_flags_cache",
    ),
    (
        "StoreErasureKernel::open_views_cache",
        "StoreErasureKernel::sealed_flags_cache",
    ),
    ("MemoryStore::data", "MemoryStore::last_tx"),
    ("wal::fault::rules", "wal::fault::torn"),
];

#[cfg(all(test, not(contextra_loom)))]
mod tests {
    use super::*;

    fn rank(name: &str) -> Option<u8> {
        LOCK_INVENTORY
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.rank)
    }

    #[test]
    fn inventar_ist_streng_aufsteigend_und_deckt_jede_schachtelung() {
        assert!(LOCK_INVENTORY
            .windows(2)
            .all(|w| matches!(w, [a, b] if a.rank < b.rank)));
        for (outer, inner) in NESTINGS {
            let (o, i) = (rank(outer), rank(inner));
            assert!(o.is_some() && i.is_some(), "{outer} -> {inner}: unbekannt");
            assert!(o < i, "{outer} -> {inner}: Rang fällt");
        }
    }

    #[test]
    fn zweiter_root_scope_wird_abgewiesen_und_danach_wieder_erlaubt() {
        let nested = LockScope::with_root(|_| LockScope::with_root(|_| ()).is_err());
        assert!(matches!(nested, Ok(true)));
        assert!(LockScope::with_root(|_| ()).is_ok());
    }

    #[test]
    fn read_all_liest_gleichen_rang_in_indexreihenfolge_und_gibt_scope_weiter() {
        let shards: [RankedRwLock<u32, RANK_MEMTABLE_SHARDS>; 3] = [
            RankedRwLock::new(10),
            RankedRwLock::new(20),
            RankedRwLock::new(30),
        ];
        let inner = RankedMutex::<u32, RANK_BLOCK_CACHE>::new(42);
        let result = LockScope::with_root(|root| {
            let mut guards = RankedRwLock::read_all([&shards[0], &shards[1], &shards[2]], root);
            let sum: u32 = guards.guards().iter().map(|g| **g).sum();
            let cache_val = *inner.lock(guards.scope_mut());
            (sum, cache_val)
        });
        assert!(matches!(result, Ok((60, 42))));
    }

    #[test]
    fn try_zugriffe_und_scope_mut_funktionieren_aufsteigend() {
        let mtx = RankedMutex::<u32, RANK_CATALOG_MUTEX>::new(7);
        let rw = RankedRwLock::<u32, RANK_STATE_RWLOCK>::new(11);
        let inner = RankedMutex::<u32, RANK_SSTABLES_RWLOCK>::new(13);

        let result = LockScope::with_root(|root| {
            let mut m = mtx.try_lock(root);
            let m_guard = m.as_mut().map(|g| **g);
            let vals = m.as_mut().map(|g| {
                let mut r = rw.try_read(g.scope_mut());
                let r_val = r.as_ref().map(|rg| **rg);
                let inner_val = r.as_mut().map(|rg| *inner.lock(rg.scope_mut()));
                (r_val, inner_val)
            });
            drop(m);
            let mut w = rw.try_write(root);
            let w_inner = w.as_mut().map(|wg| {
                **wg += 1;
                *inner.lock(wg.scope_mut())
            });
            (m_guard, vals, w.as_ref().map(|wg| **wg), w_inner)
        });

        assert!(matches!(
            result,
            Ok((Some(7), Some((Some(11), Some(13))), Some(12), Some(13)))
        ));
    }

    #[test]
    fn try_zugriffe_liefern_none_bei_gehaltener_sperre() {
        let mtx = RankedMutex::<u32, RANK_CATALOG_MUTEX>::new(1);
        let rw = RankedRwLock::<u32, RANK_STATE_RWLOCK>::new(2);

        let res = std::thread::scope(|s| {
            LockScope::with_root(|root| {
                let mut m = mtx.lock(root);
                let _w = rw.write(m.scope_mut());
                let other_mtx = s.spawn(|| LockScope::with_root(|r| mtx.try_lock(r).is_none()));
                let other_read = s.spawn(|| LockScope::with_root(|r| rw.try_read(r).is_none()));
                let other_write = s.spawn(|| LockScope::with_root(|r| rw.try_write(r).is_none()));
                (
                    other_mtx.join().ok(),
                    other_read.join().ok(),
                    other_write.join().ok(),
                )
            })
        });

        assert!(matches!(
            res,
            Ok((Some(Ok(true)), Some(Ok(true)), Some(Ok(true))))
        ));
    }
}
