//! Observability Mandate (v17 Teil 11 & Teil 2.2):
//! SystemPressureMonitor tracks backpressure levels (Normal/Elevated/Critical) and emits gauge metric
//! `lsm_backpressure_level` via `MetricsSink` (0.0 = Normal, 1.0 = Elevated, 2.0 = Critical).
//! Measurement point scope:
//! - Commit-Latenz & Backpressure-Level: Covered by Prompt 13 (`contextra-store`)
//! - Suchlatenz je Signal: Prompt 14
//! - Rebuild-Dauer (HNSW): Prompt 15
//! - Checkpoint-Dauer & DLQ-Tiefe: Prompt 25
//!
//! INTEGRATION GUIDE:
//! 1. In LsmStorage::new(): SystemPressureMonitor::run() is spawned as a background task
//!    monitoring group-commit follower queue depth (`wal_queue_depth_fn`).
//! 2. In Collection::insert(): pressure_rx.borrow().pressure_level != Critical is checked;
//!    if Critical: tokio::time::sleep(backpressure_delay).await before insert.
//! 3. In contextra-embed/TextEmbedder: pressure_rx subscriber handles Critical state for embeddings.
//!
//! IMPLEMENTATION NOTES & LIMITATIONS:
//! - `wal_queue_depth`: Fully implemented in `LsmStorage` via AtomicUsize tracking pending
//!   group-commit followers awaiting disk write/notification.
//! - `scheduler_queue_depth`: Measures Tokio async scheduler global queue depth ratio
//!   (`metrics.global_queue_depth()`).
//! - `blocking_util`: Measures blocking thread pool utilization/saturation ratio (0.0–1.0).
//!   Note: Direct inspection of Tokio blocking pool internal thread counts/queue depth requires
//!   the `tokio_unstable` flag (unstable Tokio metrics API). To maintain standard stable toolchain
//!   compatibility without `cfg(tokio_unstable)`, `blocking_util` is measured dynamically using a
//!   lightweight probe task (`spawn_blocking`) with dispatch latency tracking and timeout probe,
//!   reflecting real execution queue contention and pool saturation.
//! - `embedding_queue_depth`: Defaults to `0/0` in `LsmStorage` because `contextra-store` is a pure
//!   KV engine decoupled from embedding crates (`contextra-embed` / `contextra-candle`), which manage
//!   their own semaphore permits.

use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const WAL_QUEUE_CRITICAL_THRESHOLD: usize = 500;
pub const WAL_QUEUE_ELEVATED_THRESHOLD: usize = 100;
pub const SCHEDULER_QUEUE_CRITICAL: f32 = 0.85;
pub const SCHEDULER_QUEUE_ELEVATED: f32 = 0.60;
pub const BLOCKING_UTIL_CRITICAL: f32 = SCHEDULER_QUEUE_CRITICAL;
pub const BLOCKING_UTIL_ELEVATED: f32 = SCHEDULER_QUEUE_ELEVATED;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureLevel {
    Normal,
    Elevated, // Warnung: System unter Last
    Critical, // Backpressure aktiv: neue Inserts verlangsamen
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressureSample {
    pub wal_queue_depth: usize,
    pub scheduler_queue_depth: f32,
    pub blocking_util: f32,
    pub embedding_queue_depth: usize,
    pub max_embedding_permits: usize,
}

/// Berechnet die Backpressure-Stufe rein aus den Rohmesswerten (frei von `tokio`),
/// damit auch synchrone Hintergrund-Threads (z. B. `MaintActor`) dieselbe Logik nutzen.
/// Prüft zuerst `Critical`, dann `Elevated`, andernfalls `Normal`.
pub fn compute_pressure_level(sample: PressureSample) -> PressureLevel {
    if sample.scheduler_queue_depth > SCHEDULER_QUEUE_CRITICAL
        || sample.blocking_util > BLOCKING_UTIL_CRITICAL
        || sample.wal_queue_depth > WAL_QUEUE_CRITICAL_THRESHOLD
        || (sample.max_embedding_permits > 0 && sample.embedding_queue_depth == 0)
    {
        PressureLevel::Critical
    } else if sample.scheduler_queue_depth > SCHEDULER_QUEUE_ELEVATED
        || sample.blocking_util > BLOCKING_UTIL_ELEVATED
        || sample.wal_queue_depth > WAL_QUEUE_ELEVATED_THRESHOLD
    {
        PressureLevel::Elevated
    } else {
        PressureLevel::Normal
    }
}

/// Wandelt eine Rohmessung synchron in ein vollständiges `SystemPressure`-Ergebnis um.
pub fn evaluate_pressure_sample(sample: PressureSample) -> SystemPressure {
    SystemPressure {
        wal_queue_depth: sample.wal_queue_depth,
        scheduler_queue_depth: sample.scheduler_queue_depth,
        blocking_util: sample.blocking_util,
        embedding_queue_depth: sample.embedding_queue_depth,
        pressure_level: compute_pressure_level(sample),
    }
}

/// Meldet `blocking_util` sowie ggf. einen Stufenwechsel an `metrics_sink` und per `tracing`.
/// Rein synchron (`0 tokio`), gemeinsam genutzt vom Tokio- und `std::thread`-Sampler.
fn record_pressure_transition(
    previous_level: PressureLevel,
    pressure: &SystemPressure,
    metrics_sink: Option<&Arc<parking_lot::RwLock<Arc<dyn contextra_ports::MetricsSink>>>>,
) -> PressureLevel {
    if let Some(sink_lock) = metrics_sink {
        let sink = sink_lock.read();
        sink.record_gauge(
            "lsm_blocking_pool_utilization",
            pressure.blocking_util as f64,
            &[],
        );

        if pressure.pressure_level != previous_level {
            let (gauge_val, level_str) = match pressure.pressure_level {
                PressureLevel::Normal => (0.0, "Normal"),
                PressureLevel::Elevated => (1.0, "Elevated"),
                PressureLevel::Critical => (2.0, "Critical"),
            };

            sink.record_gauge("lsm_backpressure_level", gauge_val, &[("level", level_str)]);
        }
    }

    if pressure.pressure_level != previous_level {
        tracing::info!(
            previous_level = ?previous_level,
            new_level = ?pressure.pressure_level,
            wal_depth = pressure.wal_queue_depth,
            scheduler_queue_depth = pressure.scheduler_queue_depth,
            blocking_util = pressure.blocking_util,
            embedding_queue = pressure.embedding_queue_depth,
            "SystemPressure level transitioned"
        );
        pressure.pressure_level
    } else {
        previous_level
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemPressure {
    pub wal_queue_depth: usize,
    pub scheduler_queue_depth: f32, // 0.0–1.0 (Tokio global scheduler queue depth ratio)
    pub blocking_util: f32,         // 0.0–1.0 (Blocking pool workload / utilization ratio)
    pub embedding_queue_depth: usize, // via Semaphore-Permits
    pub pressure_level: PressureLevel,
}

pub struct SystemPressureMonitor {
    pressure_tx: tokio::sync::watch::Sender<SystemPressure>,
    pub pressure_rx: tokio::sync::watch::Receiver<SystemPressure>,
    sampling_interval: Duration,
    pub(crate) clock: Arc<dyn contextra_ports::Clock>,
}

impl SystemPressureMonitor {
    pub fn new(sampling_interval: Duration) -> Self {
        Self::new_with_clock(sampling_interval, crate::io_seam::StoreEnv::system().clock)
    }

    pub fn new_with_clock(
        sampling_interval: Duration,
        clock: Arc<dyn contextra_ports::Clock>,
    ) -> Self {
        let default_pressure = SystemPressure {
            wal_queue_depth: 0,
            scheduler_queue_depth: 0.0,
            blocking_util: 0.0,
            embedding_queue_depth: 0,
            pressure_level: PressureLevel::Normal,
        };
        let (pressure_tx, pressure_rx) = tokio::sync::watch::channel(default_pressure);
        Self {
            pressure_tx,
            pressure_rx,
            sampling_interval,
            clock,
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn contextra_ports::Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn compute_pressure(
        &self,
        wal_depth: usize,
        scheduler_queue_depth: f32,
        blocking_util: f32,
        embedding_queue: usize,
        max_permits: usize,
    ) -> SystemPressure {
        evaluate_pressure_sample(PressureSample {
            wal_queue_depth: wal_depth,
            scheduler_queue_depth,
            blocking_util,
            embedding_queue_depth: embedding_queue,
            max_embedding_permits: max_permits,
        })
    }

    /// Synchroner Sampler-Loop ohne `tokio`-Laufzeit (`0-tokio`-Zielpfad für `std::thread`).
    ///
    /// Nutzt dieselben reinen Funktionen ([`evaluate_pressure_sample`], [`compute_pressure_level`])
    /// und Metrik-Übergänge wie [`Self::run_with_metrics_sink`]. Wacht bei `cancel.cancel()`
    /// sofort auf. `scheduler_util_fn` und `blocking_util_fn` liefern die Auslastung (0.0–1.0)
    /// aus dem jeweiligen Laufzeitkontext (im reinen Thread-Betrieb typischerweise `0.0`).
    // Übergangspfad D-194: wird in M-4b/M-4c vom `MaintActor`-Thread aufgerufen.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn run_sync(
        &self,
        cancel: &crate::lifetime::SyncCancel,
        wal_queue_depth_fn: impl Fn() -> usize,
        scheduler_util_fn: impl Fn() -> f32,
        blocking_util_fn: impl Fn() -> f32,
        embedding_permits_fn: impl Fn() -> usize,
        max_embedding_permits: usize,
        metrics_sink: Option<&Arc<parking_lot::RwLock<Arc<dyn contextra_ports::MetricsSink>>>>,
    ) {
        let mut last_level = PressureLevel::Normal;

        if let Some(sink_lock) = metrics_sink {
            sink_lock
                .read()
                .record_gauge("lsm_backpressure_level", 0.0, &[("level", "Normal")]);
        }

        while !cancel.wait_timeout(self.sampling_interval) {
            let pressure = evaluate_pressure_sample(PressureSample {
                wal_queue_depth: wal_queue_depth_fn(),
                scheduler_queue_depth: scheduler_util_fn(),
                blocking_util: blocking_util_fn(),
                embedding_queue_depth: embedding_permits_fn(),
                max_embedding_permits,
            });
            last_level = record_pressure_transition(last_level, &pressure, metrics_sink);
            self.pressure_tx.send_replace(pressure);
        }
    }

    pub async fn run(
        self,
        cancellation: CancellationToken,
        wal_queue_depth_fn: impl Fn() -> usize + Send + 'static,
        embedding_permits_fn: impl Fn() -> usize + Send + 'static,
        max_embedding_permits: usize,
    ) {
        self.run_with_metrics_sink(
            cancellation,
            wal_queue_depth_fn,
            embedding_permits_fn,
            max_embedding_permits,
            None,
        )
        .await
    }

    pub async fn run_with_metrics_sink(
        self,
        cancellation: CancellationToken,
        wal_queue_depth_fn: impl Fn() -> usize + Send + 'static,
        embedding_permits_fn: impl Fn() -> usize + Send + 'static,
        max_embedding_permits: usize,
        metrics_sink: Option<Arc<parking_lot::RwLock<Arc<dyn contextra_ports::MetricsSink>>>>,
    ) {
        let mut last_level = PressureLevel::Normal;

        // Emit initial gauge status for Normal pressure level (0.0)
        if let Some(ref sink_lock) = metrics_sink {
            sink_lock
                .read()
                .record_gauge("lsm_backpressure_level", 0.0, &[("level", "Normal")]);
        }

        loop {
            tokio::select! {
                _ = cancellation.cancelled() => break,
                _ = tokio::time::sleep(self.sampling_interval) => {
                    let metrics = tokio::runtime::Handle::current().metrics();
                    let active_tasks = metrics.num_workers() as f32;
                    let queue_depth = metrics.global_queue_depth() as f32;
                    let scheduler_queue_depth = if queue_depth > 0.0 {
                        (queue_depth / (active_tasks + queue_depth)).min(1.0)
                    } else {
                        0.0
                    };

                    // Sample blocking thread pool utilization using a probe task with timeout.
                    // Probe measures task execution/dispatch latency through the blocking queue.
                    let sample_start_nanos = self.clock.monotonic_nanos();
                    let blocking_probe = tokio::task::spawn_blocking(|| {
                        // Minimal work in blocking thread
                    });
                    let blocking_util = match tokio::time::timeout(Duration::from_millis(100), blocking_probe).await {
                        Ok(Ok(())) => {
                            let elapsed_nanos = self.clock.monotonic_nanos().saturating_sub(sample_start_nanos);
                            let elapsed_secs = (elapsed_nanos as f32) / 1_000_000_000.0;
                            // Latency > 10ms indicates elevated blocking queue contention; > 50ms indicates critical.
                            (elapsed_secs / 0.05).min(1.0)
                        }
                        _ => 1.0, // Timeout or join error indicates blocking pool saturation
                    };

                    let pressure = self.compute_pressure(
                        wal_queue_depth_fn(),
                        scheduler_queue_depth,
                        blocking_util,
                        embedding_permits_fn(),
                        max_embedding_permits,
                    );

                    last_level =
                        record_pressure_transition(last_level, &pressure, metrics_sink.as_ref());

                    self.pressure_tx.send_replace(pressure);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn test_compute_pressure_thresholds() {
        let monitor = SystemPressureMonitor::new(Duration::from_millis(100));

        // Normal state
        let normal = monitor.compute_pressure(50, 0.2, 0.1, 5, 10);
        assert_eq!(normal.pressure_level, PressureLevel::Normal);

        // Elevated states
        let elevated_wal = monitor.compute_pressure(150, 0.2, 0.1, 5, 10);
        assert_eq!(elevated_wal.pressure_level, PressureLevel::Elevated);

        let elevated_util = monitor.compute_pressure(50, 0.7, 0.1, 5, 10);
        assert_eq!(elevated_util.pressure_level, PressureLevel::Elevated);

        let elevated_blocking = monitor.compute_pressure(50, 0.2, 0.7, 5, 10);
        assert_eq!(elevated_blocking.pressure_level, PressureLevel::Elevated);

        // Critical states
        let critical_wal = monitor.compute_pressure(501, 0.2, 0.1, 5, 10);
        assert_eq!(critical_wal.pressure_level, PressureLevel::Critical);

        let critical_util = monitor.compute_pressure(50, 0.9, 0.1, 5, 10);
        assert_eq!(critical_util.pressure_level, PressureLevel::Critical);

        let critical_blocking = monitor.compute_pressure(50, 0.2, 0.9, 5, 10);
        assert_eq!(critical_blocking.pressure_level, PressureLevel::Critical);

        let critical_permits = monitor.compute_pressure(50, 0.2, 0.1, 0, 10);
        assert_eq!(critical_permits.pressure_level, PressureLevel::Critical);
    }

    #[test]
    fn test_compute_pressure_level_boundary_values() {
        // Exakte Schwellenwerte bleiben noch auf der niedrigeren Stufe (striktes `>`).
        let at_elevated_wal = PressureSample {
            wal_queue_depth: WAL_QUEUE_ELEVATED_THRESHOLD,
            scheduler_queue_depth: SCHEDULER_QUEUE_ELEVATED,
            blocking_util: BLOCKING_UTIL_ELEVATED,
            embedding_queue_depth: 0,
            max_embedding_permits: 0, // deaktiviert, darf kein Critical auslösen
        };
        assert_eq!(
            compute_pressure_level(at_elevated_wal),
            PressureLevel::Normal
        );

        // Knapp über Elevated-Schwellenwerten → Elevated.
        let just_above_wal = PressureSample {
            wal_queue_depth: WAL_QUEUE_ELEVATED_THRESHOLD + 1,
            ..at_elevated_wal
        };
        assert_eq!(
            compute_pressure_level(just_above_wal),
            PressureLevel::Elevated
        );

        // Exakt auf Critical-Schwellenwerten → noch Elevated.
        let at_critical_bounds = PressureSample {
            wal_queue_depth: WAL_QUEUE_CRITICAL_THRESHOLD,
            scheduler_queue_depth: SCHEDULER_QUEUE_CRITICAL,
            blocking_util: BLOCKING_UTIL_CRITICAL,
            embedding_queue_depth: 1,
            max_embedding_permits: 1,
        };
        assert_eq!(
            compute_pressure_level(at_critical_bounds),
            PressureLevel::Elevated
        );

        // Knapp über Critical-WAL-Schwelle → Critical.
        let just_above_critical_wal = PressureSample {
            wal_queue_depth: WAL_QUEUE_CRITICAL_THRESHOLD + 1,
            ..at_critical_bounds
        };
        assert_eq!(
            compute_pressure_level(just_above_critical_wal),
            PressureLevel::Critical
        );
    }

    #[test]
    fn test_compute_pressure_level_precedence_and_evaluate() {
        // Critical übertrumpft gleichzeitige Elevated-Signale; Felder bleiben unverändert erhalten.
        let sample = PressureSample {
            wal_queue_depth: WAL_QUEUE_ELEVATED_THRESHOLD + 5,
            scheduler_queue_depth: SCHEDULER_QUEUE_ELEVATED + 0.05,
            blocking_util: BLOCKING_UTIL_CRITICAL + 0.01,
            embedding_queue_depth: 2,
            max_embedding_permits: 4,
        };
        let evaluated = evaluate_pressure_sample(sample);
        assert_eq!(evaluated.pressure_level, PressureLevel::Critical);
        assert_eq!(evaluated.wal_queue_depth, sample.wal_queue_depth);
        assert_eq!(
            evaluated.scheduler_queue_depth,
            sample.scheduler_queue_depth
        );
        assert_eq!(evaluated.blocking_util, sample.blocking_util);
        assert_eq!(
            evaluated.embedding_queue_depth,
            sample.embedding_queue_depth
        );

        // Ohne aktive Embedding-Permits bleibt bei normalen Werten Normal bestehen.
        let idle = evaluate_pressure_sample(PressureSample {
            wal_queue_depth: 0,
            scheduler_queue_depth: 0.0,
            blocking_util: 0.0,
            embedding_queue_depth: 0,
            max_embedding_permits: 0,
        });
        assert_eq!(idle.pressure_level, PressureLevel::Normal);
    }

    #[test]
    fn test_run_sync_updates_and_cancels_without_tokio() {
        let monitor = Arc::new(SystemPressureMonitor::new(Duration::from_millis(10)));
        let rx = monitor.pressure_rx.clone();
        let cancel = Arc::new(crate::lifetime::SyncCancel::new());
        let wal_depth = Arc::new(AtomicUsize::new(WAL_QUEUE_CRITICAL_THRESHOLD + 50));

        let m = Arc::clone(&monitor);
        let c = Arc::clone(&cancel);
        let w = Arc::clone(&wal_depth);
        let handle = std::thread::spawn(move || {
            m.run_sync(
                &c,
                move || w.load(Ordering::Relaxed),
                || 0.0,
                || 0.0,
                || 10,
                10,
                None,
            );
        });

        let mut observed_critical = false;
        for _ in 0..50 {
            if rx.borrow().pressure_level == PressureLevel::Critical {
                observed_critical = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            observed_critical,
            "run_sync muss Critical-Stufe ohne Tokio-Runtime melden"
        );

        cancel.cancel();
        handle.join().expect("join");
    }

    #[tokio::test]
    async fn test_monitor_run_cancellation() {
        let monitor = SystemPressureMonitor::new(Duration::from_millis(50));
        let cancellation = CancellationToken::new();
        let cancel_token = cancellation.clone();

        let handle = tokio::spawn(async move {
            monitor.run(cancel_token, || 0, || 10, 10).await;
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        cancellation.cancel();

        let res = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(
            res.is_ok(),
            "Monitor run loop should terminate cleanly on cancellation"
        );
    }

    #[tokio::test]
    async fn test_watch_receiver_updates() {
        let monitor = SystemPressureMonitor::new(Duration::from_millis(50));
        let mut rx = monitor.pressure_rx.clone();
        let cancellation = CancellationToken::new();
        let cancel_token = cancellation.clone();

        let wal_depth = Arc::new(AtomicUsize::new(10));
        let wal_depth_clone = Arc::clone(&wal_depth);

        let handle = tokio::spawn(async move {
            monitor
                .run(
                    cancel_token,
                    move || wal_depth_clone.load(Ordering::Relaxed),
                    || 10,
                    10,
                )
                .await;
        });

        // Initial state
        assert_eq!(rx.borrow().wal_queue_depth, 0);

        // Update wal depth to critical
        wal_depth.store(600, Ordering::Relaxed);

        // Wait for change on watch receiver
        rx.changed().await.unwrap();
        let updated = rx.borrow().clone();
        assert_eq!(updated.wal_queue_depth, 600);
        assert_eq!(updated.pressure_level, PressureLevel::Critical);

        cancellation.cancel();
        let _ = handle.await;
    }

    #[test]
    fn test_blocking_pool_load_triggers_pressure() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .expect("runtime")
            .block_on(async {
                let monitor = SystemPressureMonitor::new(Duration::from_millis(20));
                let _clock = monitor.clock.clone();
                let mut rx = monitor.pressure_rx.clone();
                let cancellation = CancellationToken::new();
                let cancel_token = cancellation.clone();

                let handle = tokio::spawn(async move {
                    monitor.run(cancel_token, || 0, || 10, 10).await;
                });

                // Den einzigen Blocking-Thread belegen, bis der Test ihn freigibt.
                let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
                let handles = vec![tokio::task::spawn_blocking(move || {
                    let _ = release_rx.recv();
                })];

                // Wait for SystemPressureMonitor to detect blocking queue delay/saturation
                let mut reacted = false;
                let start_nanos = _clock.monotonic_nanos();
                while _clock.monotonic_nanos().saturating_sub(start_nanos) < 2_000_000_000 {
                    if rx.changed().await.is_ok() {
                        let p = rx.borrow().clone();
                        if p.blocking_util > BLOCKING_UTIL_ELEVATED
                            || p.pressure_level != PressureLevel::Normal
                        {
                            reacted = true;
                            break;
                        }
                    }
                }

                assert!(
                    reacted,
                    "SystemPressureMonitor should react to simulated blocking pool saturation"
                );

                cancellation.cancel();
                let _ = handle.await;
                drop(release_tx);
                for h in handles {
                    let _ = h.await;
                }
            });
    }
}
