//! # Lebensdauer eines `LsmStorage` (WP-L1, `R-4`, `D-27`, `DEC-25`, `DEC-43`)
//!
//! [`StoreLifetime`] bündelt die drei Dinge, deren Reihenfolge beim Herunterfahren zählt:
//!
//! 1. die exklusive Verzeichnissperre (`DirLock`),
//! 2. den [`TaskTracker`] aller Hintergrund-Tasks (Pressure-Monitor, Compaction-Loop),
//! 3. das [`CancellationToken`], mit dem diese Tasks beendet werden.
//!
//! **Invariante (Anti-Pattern „DirLock vor `tracker.wait()` droppen“):** Jeder über
//! [`StoreSpawner::spawn`] gestartete Task hält einen Anteil an der Sperre, bis er fertig ist.
//! Die Sperre fällt daher erst, wenn sowohl der `LsmStorage` als auch der letzte interne Task
//! weg sind. Ein zweiter `open()` auf demselben Verzeichnis kann nie mit einem noch laufenden
//! Compaction-Loop der alten Instanz überlappen.
//!
//! Die Sperrdatei wird beim `Drop` nicht gelöscht (`R-4`).
//!
//! Die Sperre selbst liefert `contextra_sys::DirLock`, siehe [`StoreDirLock`].

use crate::util::StoreDirLock;
use contextra_ports::Clock;
use contextra_types::{ContextraError, DurabilityMode, Result};
use parking_lot::{Condvar, Mutex};
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Erste Wartezeit zwischen zwei Sperrversuchen; verdoppelt sich bis [`MAX_LOCK_BACKOFF`].
const INITIAL_LOCK_BACKOFF: Duration = Duration::from_millis(1);
/// Obergrenze des Backoffs zwischen zwei Sperrversuchen.
const MAX_LOCK_BACKOFF: Duration = Duration::from_millis(50);

/// Berechnet nach einem fehlgeschlagenen Sperrversuch die nächste Wartezeit oder liefert
/// `AlreadyLocked`, wenn die Frist abgelaufen ist.
fn next_lock_wait(
    dir: &Path,
    wait: Duration,
    deadline: u64,
    clock: &dyn Clock,
    backoff: &mut Duration,
) -> Result<Duration> {
    let now = clock.monotonic_nanos();
    if now >= deadline {
        return Err(ContextraError::AlreadyLocked {
            path: format!(
                "{} (Sperre nach {} ms nicht frei)",
                dir.display(),
                wait.as_millis()
            )
            .into(),
        });
    }
    let remaining = Duration::from_nanos(deadline.saturating_sub(now));
    let sleep_for = (*backoff).min(remaining);
    *backoff = backoff.saturating_mul(2).min(MAX_LOCK_BACKOFF);
    Ok(sleep_for)
}

/// Erwirbt die Verzeichnissperre synchron und wartet bei Belegung gebunden bis `wait` (`0-tokio`-Pfad).
///
/// Teilt Backoff- und Fristlogik mit [`acquire_dir_lock`].
///
/// # Errors
/// `ContextraError::AlreadyLocked`, wenn die Sperre bis zum Fristablauf belegt bleibt;
/// I/O- bzw. Plattformfehler aus [`StoreDirLock::try_acquire`].
// Übergangspfad D-194: wird in M-4b/M-4c vom synchronen Store-Öffnen aufgerufen.
#[allow(dead_code)]
pub(crate) fn acquire_dir_lock_sync(
    dir: &Path,
    durability_mode: DurabilityMode,
    wait: Duration,
    clock: &dyn Clock,
) -> Result<StoreDirLock> {
    let wait_nanos = u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX);
    let deadline = clock.monotonic_nanos().saturating_add(wait_nanos);
    let mut backoff = INITIAL_LOCK_BACKOFF;
    loop {
        if let Some(lock) = StoreDirLock::try_acquire(dir, durability_mode)? {
            return Ok(lock);
        }
        let sleep_for = next_lock_wait(dir, wait, deadline, clock, &mut backoff)?;
        std::thread::sleep(sleep_for);
    }
}

/// Erwirbt die Verzeichnissperre und wartet bei Belegung gebunden bis `wait`.
///
/// Der Fristablauf wird über `clock` gemessen (P28: Zeit nur über den Clock-Port); zwischen
/// den Versuchen wird mit exponentiellem Backoff geschlafen. `wait == 0` heißt: genau ein Versuch.
///
/// Typischer Fall für Warten: Ein vorheriger Halter wurde ohne `close()` gedroppt, seine
/// Hintergrund-Tasks beenden sich gerade und geben die Sperre in Kürze frei.
///
/// # Errors
/// `ContextraError::AlreadyLocked`, wenn die Sperre bis zum Fristablauf belegt bleibt;
/// I/O- bzw. Plattformfehler aus [`StoreDirLock::try_acquire`].
pub(crate) async fn acquire_dir_lock(
    dir: &Path,
    durability_mode: DurabilityMode,
    wait: Duration,
    clock: &dyn Clock,
) -> Result<StoreDirLock> {
    let wait_nanos = u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX);
    let deadline = clock.monotonic_nanos().saturating_add(wait_nanos);
    let mut backoff = INITIAL_LOCK_BACKOFF;
    loop {
        if let Some(lock) = StoreDirLock::try_acquire(dir, durability_mode)? {
            return Ok(lock);
        }
        let sleep_for = next_lock_wait(dir, wait, deadline, clock, &mut backoff)?;
        tokio::time::sleep(sleep_for).await;
    }
}

/// `0-tokio`-Abbruchsignal auf Basis von `AtomicBool` + `parking_lot::{Mutex, Condvar}`.
///
/// Erlaubt wartenden `std::thread`-Hintergrundschleifen (z. B. `MaintActor`, `CommitActor`,
/// `SystemPressureMonitor::run_sync`), sofort bei [`StoreLifetime::cancel`] aufzuwachen,
/// ohne das volle Intervall abzuwarten.
#[derive(Debug)]
pub(crate) struct SyncCancel {
    cancelled: AtomicBool,
    mu: Mutex<()>,
    cv: Condvar,
}

impl SyncCancel {
    pub(crate) fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    /// Setzt das Abbruchsignal idempotent und weckt alle wartenden Threads.
    pub(crate) fn cancel(&self) {
        let _guard = self.mu.lock();
        self.cancelled.store(true, Ordering::Release);
        self.cv.notify_all();
    }

    /// Prüft synchron, ob abgebrochen wurde.
    // Übergangspfad D-194: wird in M-4b/M-4c und Tests genutzt.
    #[allow(dead_code)]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Wartet höchstens `timeout` oder bis [`Self::cancel`] aufgerufen wurde.
    /// Gibt `true` zurück, wenn abgebrochen wurde.
    // Übergangspfad D-194: wird in M-4b/M-4c von `SystemPressureMonitor::run_sync` genutzt.
    #[allow(dead_code)]
    pub(crate) fn wait_timeout(&self, timeout: Duration) -> bool {
        let mut guard = self.mu.lock();
        if self.cancelled.load(Ordering::Acquire) {
            return true;
        }
        let result = self.cv.wait_for(&mut guard, timeout);
        if result.timed_out() {
            return self.cancelled.load(Ordering::Acquire);
        }
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Geteilter Anteil an der Verzeichnissperre; der letzte Drop oder `close()` gibt sie frei.
type DirLockShare = Arc<Mutex<Option<StoreDirLock>>>;
/// Geteilte Liste der synchronen Hintergrund-Threads (`0-tokio`-Pfad).
type ThreadList = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// Lebensdauer-Bündel eines `LsmStorage`: Sperre, Task-Tracker und Abbruch-Token.
#[derive(Debug)]
pub(crate) struct StoreLifetime {
    /// `None`, sobald `close()` die Sperre freigegeben hat (`PS-F06`).
    dir_lock: DirLockShare,
    tracker: TaskTracker,
    cancel: CancellationToken,
    sync_cancel: Arc<SyncCancel>,
    threads: ThreadList,
}

impl StoreLifetime {
    /// Übernimmt eine bereits erworbene Sperre.
    pub(crate) fn new(dir_lock: StoreDirLock) -> Self {
        Self {
            dir_lock: Arc::new(Mutex::new(Some(dir_lock))),
            tracker: TaskTracker::new(),
            cancel: CancellationToken::new(),
            sync_cancel: Arc::new(SyncCancel::new()),
            threads: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Spawner für interne Hintergrund-Tasks (halten jeweils einen Sperranteil).
    pub(crate) fn spawner(&self) -> StoreSpawner {
        StoreSpawner {
            dir_lock: Arc::clone(&self.dir_lock),
            tracker: self.tracker.clone(),
            cancel: self.cancel.clone(),
            sync_cancel: Arc::clone(&self.sync_cancel),
            threads: Arc::clone(&self.threads),
        }
    }

    /// Signalisiert allen Tasks und Threads das Beenden (idempotent, synchron; auch aus `Drop`).
    pub(crate) fn cancel(&self) {
        self.sync_cancel.cancel();
        self.cancel.cancel();
    }

    /// Prüft synchron (`0-tokio`), ob der Store bereits abgebrochen wurde.
    // Übergangspfad D-194: wird in M-4b/M-4c genutzt.
    #[allow(dead_code)]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.sync_cancel.is_cancelled()
    }

    /// Bricht alle Tasks ab und wartet, bis jeder getrackte Task beendet ist.
    pub(crate) async fn shutdown(&self) {
        self.sync_cancel.cancel();
        self.cancel.cancel();
        self.tracker.close();
        self.tracker.wait().await;
    }

    /// Bricht alle synchronen Hintergrund-Threads ab und wartet auf deren Beendigung (`0-tokio`-Pfad).
    ///
    /// Für den Übergang (`D-194`, `M-4b`/`M-4c`): Bei gemischtem Betrieb vorher [`Self::shutdown`]
    /// aufrufen, damit auch asynchrone Tasks beendet sind.
    // Übergangspfad D-194: wird in M-4b/M-4c genutzt.
    #[allow(dead_code)]
    pub(crate) fn shutdown_sync(&self) {
        self.sync_cancel.cancel();
        self.cancel.cancel();
        let handles = std::mem::take(&mut *self.threads.lock());
        for handle in handles {
            let name = handle.thread().name().unwrap_or("unnamed").to_owned();
            if let Err(err) = handle.join() {
                tracing::warn!(
                    thread = %name,
                    error = ?err,
                    "Hintergrund-Thread mit Panic beendet"
                );
            }
        }
    }

    /// Gibt die Verzeichnissperre frei, auch wenn noch Anteile leben. Nur nach
    /// [`Self::shutdown`] aufrufen: Dann läuft kein Task mehr, und der Store nimmt keine
    /// Schreibzugriffe mehr an.
    pub(crate) fn release_lock(&self) {
        drop(self.dir_lock.lock().take());
    }
}

/// Startet interne Hintergrund-Tasks eines Stores; es gibt keinen anderen Weg (WP-L1:
/// 0 untracked `tokio::spawn`, statisch geprüft durch `tests/core/no_untracked_spawn.rs`).
#[derive(Debug, Clone)]
pub(crate) struct StoreSpawner {
    dir_lock: DirLockShare,
    tracker: TaskTracker,
    cancel: CancellationToken,
    // Übergangspfad D-194: wird in M-4b/M-4c über `sync_cancel()`/`spawn_thread()` gelesen.
    #[allow(dead_code)]
    sync_cancel: Arc<SyncCancel>,
    #[allow(dead_code)]
    threads: ThreadList,
}

impl StoreSpawner {
    /// Abbruch-Token, auf das der Task reagieren muss.
    pub(crate) fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// `0-tokio`-Abbruchsignal für `std::thread`-Hintergrundschleifen.
    // Übergangspfad D-194: wird in M-4b/M-4c genutzt.
    #[allow(dead_code)]
    pub(crate) fn sync_cancel(&self) -> Arc<SyncCancel> {
        Arc::clone(&self.sync_cancel)
    }

    /// Prüft synchron (`0-tokio`), ob abgebrochen wurde.
    // Übergangspfad D-194: wird in M-4b/M-4c genutzt.
    #[allow(dead_code)]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.sync_cancel.is_cancelled()
    }

    /// Startet einen benannten Hintergrund-Thread (`0-tokio`-Pfad). Der Thread hält die
    /// Verzeichnissperre bis zu seinem Ende und wird über [`StoreLifetime::shutdown_sync`]
    /// abgewartet.
    ///
    /// # Errors
    /// Gibt `std::io::Error` zurück, falls das Betriebssystem keinen Thread anlegen konnte.
    // Übergangspfad D-194: wird in M-4b/M-4c genutzt.
    #[allow(dead_code)]
    pub(crate) fn spawn_thread<F>(&self, name: impl Into<String>, work: F) -> std::io::Result<()>
    where
        F: FnOnce() + Send + 'static,
    {
        let lock_share = Arc::clone(&self.dir_lock);
        let handle = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                work();
                drop(lock_share);
            })?;
        self.threads.lock().push(handle);
        Ok(())
    }

    /// Führt `future` losgelöst vom Aufrufer zu Ende (WP-T2): Wird der Aufrufer verworfen,
    /// läuft der Task weiter; `close()` wartet auf ihn. Für Abschnitte, die Platte und
    /// Speicher gemeinsam ändern und deshalb nicht halb ausgeführt werden dürfen.
    pub(crate) fn run_to_completion<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let lock_share = Arc::clone(&self.dir_lock);
        self.tracker.spawn(async move {
            let output = future.await;
            drop(lock_share);
            output
        })
    }

    /// Startet blockierende Arbeit, deren Ergebnis erst später abgeholt wird. Sie hält die
    /// Verzeichnissperre selbst: Wird der Aufrufer vorher verworfen, schreibt sie nie in ein
    /// Verzeichnis, das schon ein anderer Store geöffnet hat.
    pub(crate) fn spawn_blocking<F, T>(&self, work: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let lock_share = Arc::clone(&self.dir_lock);
        self.tracker.spawn_blocking(move || {
            let output = work();
            drop(lock_share);
            output
        })
    }

    /// Spawnt `future` im Tracker; der Task hält die Verzeichnissperre bis zu seinem Ende.
    pub(crate) fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let lock_share = Arc::clone(&self.dir_lock);
        self.tracker.spawn(async move {
            future.await;
            drop(lock_share);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn sync_cancel_wakes_immediately() {
        let cancel = Arc::new(SyncCancel::new());
        assert!(!cancel.is_cancelled());

        let worker_cancel = Arc::clone(&cancel);
        let handle = std::thread::spawn(move || worker_cancel.wait_timeout(Duration::from_secs(5)));

        // Kurz warten, damit der Worker sicher im wait_for blockiert.
        std::thread::sleep(Duration::from_millis(10));
        cancel.cancel();

        let woken = handle.join().expect("join");
        assert!(woken);
        assert!(cancel.is_cancelled());
        assert!(cancel.wait_timeout(Duration::from_millis(1)));
    }

    #[test]
    fn sync_cancel_timeout_returns_false_when_running() {
        let cancel = SyncCancel::new();
        assert!(!cancel.wait_timeout(Duration::from_millis(5)));
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn store_lifetime_spawn_thread_and_shutdown_sync() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock = StoreDirLock::try_acquire(dir.path(), DurabilityMode::Synced)
            .expect("try_acquire")
            .expect("lock free");
        let lifetime = StoreLifetime::new(lock);
        let spawner = lifetime.spawner();
        let cancel = spawner.sync_cancel();
        let completed = Arc::new(AtomicUsize::new(0));
        let completed_worker = Arc::clone(&completed);

        spawner
            .spawn_thread("test-sync-worker", move || {
                let _cancelled = cancel.wait_timeout(Duration::from_secs(5));
                completed_worker.fetch_add(1, Ordering::Release);
            })
            .expect("spawn_thread");

        assert!(!lifetime.is_cancelled());
        lifetime.shutdown_sync();
        assert!(lifetime.is_cancelled());
        assert_eq!(completed.load(Ordering::Acquire), 1);
        lifetime.release_lock();

        // Nach release_lock muss die Sperre sofort wieder frei sein.
        let reacquired =
            StoreDirLock::try_acquire(dir.path(), DurabilityMode::Synced).expect("reacquire");
        assert!(reacquired.is_some());
    }
}
