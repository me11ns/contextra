//! Kooperatives I/O-Budget und Token-Bucket-Ratenbegrenzung (WP-4.0, §7.6).
//!
//! Kapselt den deterministischen Token-Bucket für reguläre Compaction.

use contextra_ports::clock::Clock;
use std::sync::Arc;
use std::time::Duration;

/// Deterministischer Token-Bucket für I/O-Ratenbegrenzung.
///
/// Kapselt die exakte Arithmetik aus der Compaction-Schleife (`compaction/engine.rs`),
/// sodass bestehende Ratenbegrenzungs-Tests (`compaction_io_rate_limit.rs`) verhaltensgleich bleiben.
pub(crate) struct TokenBucket {
    bytes_written: u64,
    last_reset_nanos: u64,
    max_bps: u64,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for TokenBucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenBucket")
            .field("bytes_written", &self.bytes_written)
            .field("last_reset_nanos", &self.last_reset_nanos)
            .field("max_bps", &self.max_bps)
            .finish_non_exhaustive()
    }
}

impl TokenBucket {
    /// Erzeugt einen neuen Token-Bucket mit `max_bps` (0 = unbegrenzt).
    pub(crate) fn new(max_bps: u64, clock: Arc<dyn Clock>) -> Self {
        let now = clock.monotonic_nanos();
        Self {
            bytes_written: 0,
            last_reset_nanos: now,
            max_bps,
            clock,
        }
    }

    /// Verbucht `bytes` und liefert eine optionale Wartezeit zurück, falls das Budget überschritten wurde.
    ///
    /// Hält keine Locks über `.await`; der Aufrufer schläft bei `Some(delay)` und ruft danach
    /// [`Self::on_sleep_complete`] auf.
    pub(crate) fn charge_step(&mut self, bytes: u64) -> Option<Duration> {
        self.charge_step_with_limit(bytes, self.max_bps)
    }

    /// Wie [`Self::charge_step`], jedoch mit einem dynamischen effektiven Limit `effective_bps`.
    pub(crate) fn charge_step_with_limit(
        &mut self,
        bytes: u64,
        effective_bps: u64,
    ) -> Option<Duration> {
        if effective_bps == 0 {
            return None;
        }
        self.bytes_written = self.bytes_written.saturating_add(bytes);
        let elapsed_nanos = self
            .clock
            .monotonic_nanos()
            .saturating_sub(self.last_reset_nanos);
        let elapsed = Duration::from_nanos(elapsed_nanos);
        let target = Duration::from_secs_f64(self.bytes_written as f64 / effective_bps as f64);
        if target > elapsed {
            Some((target - elapsed).min(Duration::from_millis(100)))
        } else {
            None
        }
    }

    /// Aktualisiert den Token-Bucket nach Ablauf einer Wartezeit.
    pub(crate) fn on_sleep_complete(&mut self) {
        self.on_sleep_complete_with_limit(self.max_bps);
    }

    /// Aktualisiert den Token-Bucket nach Ablauf einer Wartezeit mit effektivem Limit.
    pub(crate) fn on_sleep_complete_with_limit(&mut self, effective_bps: u64) {
        if effective_bps == 0 {
            self.last_reset_nanos = self.clock.monotonic_nanos();
            return;
        }
        let now = self.clock.monotonic_nanos();
        let total_elapsed_nanos = now.saturating_sub(self.last_reset_nanos);
        let total_elapsed = Duration::from_nanos(total_elapsed_nanos);
        let allowed_bytes =
            crate::util::saturating_f64_to_u64(total_elapsed.as_secs_f64() * effective_bps as f64);
        self.bytes_written = self.bytes_written.saturating_sub(allowed_bytes);
        self.last_reset_nanos = now;
    }

    /// Verbucht `bytes` asynchron und wartet bei Bedarf kooperativ.
    ///
    /// `D-194`-Hülle: wird weiterhin aus `compaction/engine.rs` (`MergeWriter::write_entry`)
    /// aufgerufen; die `tokio::time::sleep`-Abhängigkeit bleibt bestehen, bis die Compaction auf
    /// den synchronen Schritt-Pfad (`charge_step` + `on_sleep_complete`) umgestellt ist
    /// (Welle M-4c).
    pub(crate) async fn charge(&mut self, bytes: u64) {
        if let Some(delay) = self.charge_step(bytes) {
            tokio::time::sleep(delay).await;
            self.on_sleep_complete();
        }
    }
}
