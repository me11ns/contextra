//! Ressourcen- und Token-Budgetverwaltung für Contextra.
//!
//! # Architektur-Rolle: Ring 0 (Budget- und Backpressure-Management)
//!
//! Dieses Modul überwacht und steuert den Ressourcenverbrauch:
//! - `TokenBudget`: Atomares Tracking und RAII-Reservierung (`Reservation`) von LLM-Tokens
//!   zur Vermeidung von Obergrenzenüberschreitungen und Double-Spending.
//! - `ResourceTracker`: Speicherüberwachung (RAM) mit automatischem Backpressure-Signal
//!   (`has_memory_capacity`), wenn die 95%-Grenze erreicht wird.
//!
//! - `SearchBudget`/`DegradedSignal`: Fristgebundene Suche (`B-45a`, `D-186`).
//!
//! # Invarianten
//! - Atomare Zähler mit `Ordering::Acquire`, `Ordering::Release` und `compare_exchange_weak`.
//! - Sättigende Subtraktion (`saturating_sub`) verhindert Underflow-Wrapping bei Speicherfreigaben.

//! # Architektur
//! Implementiert den `ResourceTracker`, der den Speicherverbrauch überwacht
//! und Backpressure-Signale an die Storage-Engines sendet.
//!
//! # Invarianten
//! - Der Speicherverbrauch wird atomar getrackt.
//! - Überschreitet der Verbrauch 95% des Budgets, wird `MemoryBudgetExceeded` geworfen.

use crate::error::{ContextraError, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Strategie für Token-Budget-Management.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum BudgetStrategy {
    /// Konservativ: 80% des Limits als sicherer Puffer (Standard)
    Conservative,
    /// Aggressiv: 95% des Limits nutzen
    Aggressive,
    /// Exakt: Angabe des verfügbaren Fensters direkt
    Exact(usize),
}

/// Token budget configuration for LLM context management.
#[derive(Debug)]
pub struct TokenBudget {
    /// Maximum total token limit.
    pub limit: usize,
    /// Strategy for calculating usable context window.
    pub strategy: BudgetStrategy,
    /// Reserved tokens for system prompt and generated answer.
    pub reserved: usize,
    /// Currently consumed tokens.
    consumed: AtomicUsize,
}

impl Clone for TokenBudget {
    fn clone(&self) -> Self {
        Self {
            limit: self.limit,
            strategy: self.strategy.clone(),
            reserved: self.reserved,
            consumed: AtomicUsize::new(self.consumed.load(Ordering::Acquire)),
        }
    }
}

impl PartialEq for TokenBudget {
    fn eq(&self, other: &Self) -> bool {
        self.limit == other.limit
            && self.strategy == other.strategy
            && self.reserved == other.reserved
            && self.consumed.load(Ordering::Acquire) == other.consumed.load(Ordering::Acquire)
    }
}

impl Serialize for TokenBudget {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct TokenBudgetSer<'a> {
            limit: usize,
            strategy: &'a BudgetStrategy,
            reserved: usize,
            consumed: usize,
        }

        let helper = TokenBudgetSer {
            limit: self.limit,
            strategy: &self.strategy,
            reserved: self.reserved,
            consumed: self.consumed.load(Ordering::Acquire),
        };
        helper.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TokenBudget {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct TokenBudgetDe {
            limit: usize,
            strategy: BudgetStrategy,
            reserved: usize,
            consumed: usize,
        }

        let helper = TokenBudgetDe::deserialize(deserializer)?;
        Ok(Self {
            limit: helper.limit,
            strategy: helper.strategy,
            reserved: helper.reserved,
            consumed: AtomicUsize::new(helper.consumed),
        })
    }
}

/// RAII reservation structure for guaranteed atomicity & drop-refund against double-spend.
#[derive(Debug)]
pub struct Reservation<'a> {
    budget: &'a TokenBudget,
    amount: usize,
    settled: AtomicBool,
}

/// `floor(limit * zaehler / nenner)` für echte Anteile (`zaehler < nenner`) ohne Überlauf.
fn anteil(limit: usize, zaehler: usize, nenner: usize) -> usize {
    // Ganze Vielfache und Rest getrennt: beide Produkte bleiben unter `limit` bzw. `nenner²`.
    (limit / nenner) * zaehler + (limit % nenner) * zaehler / nenner
}

impl TokenBudget {
    /// Creates a new token budget with an exact max limit and reserve tokens.
    pub fn new(max_tokens: usize, reserve_tokens: usize) -> Self {
        Self {
            limit: max_tokens,
            strategy: BudgetStrategy::Exact(max_tokens),
            reserved: reserve_tokens,
            consumed: AtomicUsize::new(0),
        }
    }

    /// Reserviert Token für System-Prompt und Antwort.
    pub fn with_reserved(mut self, system_tokens: usize, answer_tokens: usize) -> Self {
        self.reserved = system_tokens.saturating_add(answer_tokens);
        self
    }

    /// Sets the budget strategy.
    pub fn with_strategy(mut self, strategy: BudgetStrategy) -> Self {
        self.strategy = strategy;
        self
    }

    /// Calculates the effective token limit based on strategy.
    pub fn effective_limit(&self) -> usize {
        match self.strategy {
            BudgetStrategy::Conservative => anteil(self.limit, 4, 5),
            BudgetStrategy::Aggressive => anteil(self.limit, 19, 20),
            BudgetStrategy::Exact(n) => n,
        }
    }

    /// Returns tokens still available after subtracting reserved and consumed tokens.
    pub fn available(&self) -> usize {
        self.effective_limit()
            .saturating_sub(self.reserved)
            .saturating_sub(self.consumed.load(Ordering::Acquire))
    }

    /// Records `tokens` as consumed, reducing future availability.
    pub fn consume(&self, tokens: usize) {
        loop {
            let current = self.consumed.load(Ordering::Acquire);
            let next = current.saturating_add(tokens);
            if self
                .consumed
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }
    }

    /// Reserviert `amount` Tokens atomar. Schlägt fehl, wenn das verfügbare Budget
    /// (limit - reserved - consumed) unterschritten würde.
    ///
    /// # Errors
    /// [`ContextraError::LimitExceeded`], wenn das Budget nicht reicht oder leer ist.
    pub fn reserve(&self, amount: usize) -> Result<Reservation<'_>> {
        loop {
            let current_consumed = self.consumed.load(Ordering::Acquire);
            let effective = self.effective_limit();
            let avail = effective
                .saturating_sub(self.reserved)
                .saturating_sub(current_consumed);

            if avail == 0 || avail < amount {
                return Err(ContextraError::limit_exceeded(
                    effective,
                    format!("token budget (available: {avail}, required: {amount})"),
                ));
            }

            let next_consumed = current_consumed.saturating_add(amount);
            if self
                .consumed
                .compare_exchange_weak(
                    current_consumed,
                    next_consumed,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return Ok(Reservation {
                    budget: self,
                    amount,
                    settled: AtomicBool::new(false),
                });
            }
        }
    }

    /// Returns total tokens consumed so far.
    pub fn consumed(&self) -> usize {
        self.consumed.load(Ordering::Acquire)
    }
}

impl<'a> Reservation<'a> {
    /// Bestätigt den Verbrauch endgültig. Nach `settle()` erfolgt bei Drop KEINE Rückerstattung mehr.
    ///
    /// # Compile-time Duplicate Call Prevention
    /// `settle(self)` consumes `self` by value. A second `settle()` call on the same reservation instance
    /// is compile-time impossible due to Rust ownership transfer semantics.
    pub fn settle(self) {
        self.settled.store(true, Ordering::Release);
    }
}

impl<'a> Drop for Reservation<'a> {
    /// Falls NICHT `settle()` aufgerufen meinte (z. B. wegen eines vorzeitigen `?`-Returns
    /// im Aufrufer), wird die reservierte Menge atomar zurückerstattet.
    fn drop(&mut self) {
        if !self.settled.load(Ordering::Acquire) {
            loop {
                let current = self.budget.consumed.load(Ordering::Acquire);
                let next = current.saturating_sub(self.amount);
                if self
                    .budget
                    .consumed
                    .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    break;
                }
            }
        }
    }
}

impl Default for TokenBudget {
    fn default() -> Self {
        Self {
            limit: 8192,
            strategy: BudgetStrategy::Conservative,
            reserved: 512,
            consumed: AtomicUsize::new(0),
        }
    }
}

/// Resource budget for memory management.
#[derive(Debug, Clone, Copy)]
pub struct ResourceBudget {
    /// Maximum allowed memory usage in bytes.
    pub memory_limit: u64,
}

impl Default for ResourceBudget {
    fn default() -> Self {
        Self {
            memory_limit: 2 * 1024 * 1024 * 1024, // 2GB
        }
    }
}

/// Tracks resource usage against a budget.
#[derive(Debug)]
pub struct ResourceTracker {
    /// The configured budget.
    budget: ResourceBudget,
    /// Current memory usage in bytes.
    memory_used: std::sync::atomic::AtomicU64,
}

impl Default for ResourceTracker {
    fn default() -> Self {
        Self::new(ResourceBudget::default())
    }
}

impl ResourceTracker {
    /// Creates a new ResourceTracker with the given budget.
    pub fn new(budget: ResourceBudget) -> Self {
        Self {
            budget,
            memory_used: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Attempts to consume `bytes` of memory from the tracked budget.
    ///
    /// # Errors
    /// Returns `Err(ContextraError::MemoryBudgetExceeded)` if consuming `bytes`
    /// exceeds the configured memory limit.
    pub fn consume_memory(&self, bytes: u64) -> Result<()> {
        loop {
            let current = self.memory_used.load(std::sync::atomic::Ordering::Acquire);
            // Ein Überlauf liegt immer über dem Limit, auch bei `u64::MAX`.
            let next = current.checked_add(bytes);
            let Some(next) = next.filter(|n| *n <= self.budget.memory_limit) else {
                return Err(ContextraError::MemoryBudgetExceeded {
                    used_mb: current.saturating_add(bytes) / (1024 * 1024),
                    limit_mb: self.budget.memory_limit / (1024 * 1024),
                });
            };
            if self
                .memory_used
                .compare_exchange(
                    current,
                    next,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
            {
                return Ok(());
            }
        }
    }

    /// Releases memory from the budget. Uses saturating subtraction to prevent
    /// atomic underflow (wrapping to `u64::MAX`) which would permanently block
    /// all future allocations. (FIND-COR-002)
    pub fn release_memory(&self, bytes: u64) {
        loop {
            let current = self.memory_used.load(std::sync::atomic::Ordering::Acquire);

            // SD-05-COR-001: Underflow protection for the atomic counter.
            // We saturate to 0 instead of wrapping to preserve system stability.

            let new_val = current.saturating_sub(bytes);
            if self
                .memory_used
                .compare_exchange(
                    current,
                    new_val,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
            {
                break;
            }
        }
    }

    /// Returns current memory usage in bytes.
    pub fn memory_used(&self) -> u64 {
        self.memory_used.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns a reference to the configured resource budget.
    pub fn budget(&self) -> &ResourceBudget {
        &self.budget
    }

    /// Returns true if memory usage is below 95% of the limit.
    pub fn has_memory_capacity(&self) -> bool {
        let limit = self.budget.memory_limit;
        // Wie `anteil`, in `u64`: 95 % ohne Überlauf.
        let threshold = (limit / 100) * 95 + (limit % 100) * 95 / 100;
        self.memory_used() < threshold
    }
}

pub use crate::constants::DEADLINE_CHECK_STRIDE;

/// Komponente, die bei Fristablauf oder Engpass ein Degradierungssignal auslöst (`D-186`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum DegradedSignal {
    /// Wartezeit auf einen Such-Slot war erschöpft.
    AdmissionQueue,
    /// Aufbau des Suchbereichs (`QueryScope`) wurde unterbrochen.
    Scope,
    /// Volltextsuche lieferte ein Teilergebnis.
    Text,
    /// Vektorsuche lieferte ein Teilergebnis.
    Vector,
    /// Die Graph-Suche wurde abgebrochen oder ausgelassen.
    Graph,
    /// Einbetten der Suchanfrage fiel aus oder überschritt die Frist.
    Embedder,
    /// Nachladen von Treffertexten wurde wegen Fristablauf gekürzt.
    Hydration,
    /// Ein Index holt noch auf und ist nur teilweise sichtbar.
    IndexCatchingUp,
}

/// Geteiltes Suchbudget mit harter Frist und 80-%-Signalgrenze (`B-45a`, `D-186`).
///
/// Klone teilen sich denselben Abbruchzustand (`cancel`).
#[derive(Debug, Clone)]
pub struct SearchBudget {
    /// Monotone Startzeit in Nanosekunden (`Clock::monotonic_nanos`).
    pub start_ns: u64,
    /// Harte Gesamtfrist in Nanosekunden (über `saturating_add` berechnet).
    pub deadline_ns: u64,
    /// Frist für parallele Suchsignale (80 % des Gesamtbudgets ab `start_ns`).
    pub signal_deadline_ns: u64,
    /// Gemeinsames Abbruchflag über alle Klone hinweg.
    pub cancel: Arc<AtomicBool>,
}

impl SearchBudget {
    /// Erzeugt ein Budget ab `start_ns` für die Gesamtdauer `total`.
    #[must_use]
    pub fn new(start_ns: u64, total: Duration) -> Self {
        let total_ns = u64::try_from(total.as_nanos()).unwrap_or(u64::MAX);
        let signal_ns = total_ns / 5 * 4;
        Self {
            start_ns,
            deadline_ns: start_ns.saturating_add(total_ns),
            signal_deadline_ns: start_ns.saturating_add(signal_ns),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    /// `true`, wenn `now_ns >= deadline_ns` oder über `cancel` abgebrochen wurde.
    #[must_use]
    pub fn is_expired(&self, now_ns: u64) -> bool {
        now_ns >= self.deadline_ns || self.is_cancelled()
    }

    /// Wie [`Self::is_expired`], aber mit der früheren Grenze der Signalsuche: Der Rest des
    /// Budgets gehört Fusion und Hydration.
    #[must_use]
    pub fn signal_expired(&self, now_ns: u64) -> bool {
        now_ns >= self.signal_deadline_ns || self.is_expired(now_ns)
    }

    /// Verbleibende Zeit bis zur Gesamtfrist; `0` nach Ablauf oder Abbruch.
    #[must_use]
    pub fn remaining_ns(&self, now_ns: u64) -> u64 {
        if self.is_cancelled() {
            0
        } else {
            self.deadline_ns.saturating_sub(now_ns)
        }
    }

    /// Bricht die Suche ab; wirkt auf alle Klone.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// `true` nach [`Self::cancel`] an diesem oder einem Klon.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn test_resource_tracker_basic() {
        let budget = ResourceBudget { memory_limit: 1000 };
        let tracker = ResourceTracker::new(budget);

        assert_eq!(tracker.memory_used(), 0);
        assert!(tracker.has_memory_capacity());

        tracker.consume_memory(500).expect("should consume"); // expect
        assert_eq!(tracker.memory_used(), 500);
        assert!(tracker.has_memory_capacity()); // 50% < 95%

        tracker.release_memory(200);
        assert_eq!(tracker.memory_used(), 300);
    }

    #[test]
    fn test_budget_exceeded() {
        let budget = ResourceBudget { memory_limit: 1000 };
        let tracker = ResourceTracker::new(budget);

        tracker.consume_memory(900).expect("should consume"); // expect
        let result = tracker.consume_memory(200);

        assert!(result.is_err());
        match result.err().unwrap() {
            // unwrap
            // unwrap
            ContextraError::MemoryBudgetExceeded { limit_mb, .. } => {
                // used_mb = (900 + 200) / 1024*1024 = 0 in this case because limit is tiny
                assert_eq!(limit_mb, 0);
            }
            _ => panic!("Expected MemoryBudgetExceeded error"),
        }
    }

    #[test]
    fn test_capacity_threshold() {
        let budget = ResourceBudget { memory_limit: 1000 };
        let tracker = ResourceTracker::new(budget);

        tracker.consume_memory(949).expect("ok"); // expect
        assert!(tracker.has_memory_capacity()); // 94.9% < 95%

        tracker.consume_memory(1).expect("ok"); // expect
        assert!(!tracker.has_memory_capacity()); // 95% is not < 95%
    }

    #[test]
    fn test_concurrent_consumption() {
        let budget = ResourceBudget {
            memory_limit: 10000,
        };
        let tracker = std::sync::Arc::new(ResourceTracker::new(budget));

        let mut handlers = Vec::new();
        for _ in 0..10 {
            let t = tracker.clone();
            handlers.push(std::thread::spawn(move || {
                for _ in 0..100 {
                    t.consume_memory(10).expect("consume"); // expect
                }
            }));
        }

        for h in handlers {
            h.join().unwrap(); // unwrap
        }

        assert_eq!(tracker.memory_used(), 10000);
        assert!(tracker.consume_memory(1).is_err());
    }

    #[test]
    fn test_release_memory_underflow_safety() {
        let budget = ResourceBudget { memory_limit: 1000 };
        let tracker = ResourceTracker::new(budget);

        // Underflow: release 10 when 0 used
        tracker.release_memory(10);
        assert_eq!(
            tracker.memory_used(),
            0,
            "Counter should saturate at 0, not wrap to MAX"
        );

        // Verify we can still consume memory (wrap would make memory_used > limit)
        tracker
            .consume_memory(500)
            .expect("Should still allow consumption after underflow"); // expect
        assert_eq!(tracker.memory_used(), 500);
    }

    #[test]
    fn test_consume_memory_overflow_prevention() {
        let budget = ResourceBudget { memory_limit: 1000 };
        let tracker = ResourceTracker::new(budget);

        // Try to consume more than u64::MAX (total)
        let result = tracker.consume_memory(u64::MAX);
        assert!(result.is_err());

        // Now test if current + bytes overflows u64
        tracker.consume_memory(500).unwrap(); // unwrap
        let result = tracker.consume_memory(u64::MAX - 100);
        assert!(result.is_err());
    }

    #[test]
    fn test_token_budget_conservative_reserved() {
        let b = TokenBudget::new(128_000, 0).with_strategy(BudgetStrategy::Conservative);
        // 80% of 128_000 = 102_400
        assert_eq!(b.effective_limit(), 102_400);

        let b2 = b.with_reserved(1000, 2000);
        assert_eq!(b2.reserved, 3000);
        assert_eq!(b2.available(), 102_400 - 3000);
    }

    #[test]
    fn test_token_budget_edge_cases() {
        let budget = TokenBudget::new(100, 20);
        assert_eq!(budget.effective_limit(), 100);
        assert_eq!(budget.available(), 80);

        // Consume more than available limit -> available saturates at 0
        budget.consume(90);
        assert_eq!(budget.consumed(), 90);
        assert_eq!(budget.available(), 0);

        // Consume with overflow attempt saturates at usize::MAX
        budget.consume(usize::MAX - 10);
        assert_eq!(budget.consumed(), usize::MAX);
        assert_eq!(budget.available(), 0);

        // Default TokenBudget
        let default_b = TokenBudget::default();
        assert_eq!(default_b.limit, 8192);
        assert_eq!(default_b.reserved, 512);
        assert_eq!(default_b.consumed(), 0);
    }

    #[test]
    fn test_token_budget_strategies() {
        let b = TokenBudget {
            limit: 10_000,
            strategy: BudgetStrategy::Aggressive,
            reserved: 500,
            consumed: AtomicUsize::new(100),
        };
        // 95% of 10_000 = 9500
        assert_eq!(b.effective_limit(), 9500);
        // 9500 - 500 - 100 = 8900
        assert_eq!(b.available(), 8900);

        let b_exact = b.with_strategy(BudgetStrategy::Exact(4000));
        assert_eq!(b_exact.effective_limit(), 4000);
        assert_eq!(b_exact.available(), 3400);
    }

    #[test]
    fn test_reservation_successful_settle() {
        let budget = TokenBudget::new(1000, 100);
        assert_eq!(budget.available(), 900);

        let reservation = budget.reserve(200).expect("reservation should succeed");
        assert_eq!(budget.available(), 700);
        assert_eq!(budget.consumed(), 200);

        reservation.settle();
        assert_eq!(budget.available(), 700);
        assert_eq!(budget.consumed(), 200);
    }

    #[test]
    fn test_reservation_drop_refund() {
        let budget = TokenBudget::new(1000, 100);
        assert_eq!(budget.available(), 900);

        {
            let _res = budget.reserve(300).expect("reservation should succeed");
            assert_eq!(budget.available(), 600);
            assert_eq!(budget.consumed(), 300);
            // Drop without settle()
        }

        assert_eq!(budget.available(), 900);
        assert_eq!(budget.consumed(), 0);
    }

    #[test]
    fn test_reservation_over_budget_leaves_consumed_unchanged() {
        let budget = TokenBudget::new(1000, 100);
        assert_eq!(budget.available(), 900);

        let res = budget.reserve(950);
        assert!(res.is_err());
        assert_eq!(budget.available(), 900);
        assert_eq!(budget.consumed(), 0);
    }

    #[test]
    fn test_reservation_concurrent_double_spend() {
        let budget = TokenBudget::new(1000, 100);
        // Available: 900
        let req_amount = 600; // Two concurrent requests for 600 will total 1200 > 900

        let (success_count, fail_count) = std::thread::scope(|s| {
            let t1 = s.spawn(|| budget.reserve(req_amount));
            let t2 = s.spawn(|| budget.reserve(req_amount));

            let res1 = t1.join().unwrap(); // unwrap
            let res2 = t2.join().unwrap(); // unwrap

            let mut succ = 0;
            let mut fail = 0;

            if let Ok(r1) = res1 {
                r1.settle();
                succ += 1;
            } else {
                fail += 1;
            }

            if let Ok(r2) = res2 {
                r2.settle();
                succ += 1;
            } else {
                fail += 1;
            }

            (succ, fail)
        });

        assert_eq!(success_count, 1);
        assert_eq!(fail_count, 1);
        assert_eq!(budget.consumed(), 600);
    }
}

#[cfg(test)]
mod such_budget_tests {
    use super::*;

    #[test]
    fn budget_abgelaufen_bei_now_gleich_deadline() {
        let budget = SearchBudget::new(1_000, Duration::from_millis(100));
        assert_eq!(budget.deadline_ns, 100_001_000);
        assert_eq!(budget.signal_deadline_ns, 80_001_000);
        assert!(!budget.is_expired(100_000_999));
        assert!(budget.is_expired(budget.deadline_ns));
    }

    #[test]
    fn budget_saturiert_bei_ueberlauf() {
        let budget = SearchBudget::new(u64::MAX - 10, Duration::from_secs(10));
        assert_eq!(budget.deadline_ns, u64::MAX);
    }

    #[test]
    fn signalgrenze_liegt_vor_der_gesamtfrist() {
        let budget = SearchBudget::new(0, Duration::from_nanos(100));
        assert!(!budget.signal_expired(79));
        assert!(budget.signal_expired(80));
        assert!(!budget.is_expired(80));
        assert_eq!(budget.remaining_ns(80), 20);
        assert_eq!(budget.remaining_ns(101), 0);
    }

    #[test]
    fn cancel_beendet_beide_grenzen() {
        let budget = SearchBudget::new(0, Duration::from_secs(1));
        let klon = budget.clone();
        assert!(!klon.is_cancelled());
        budget.cancel();
        assert!(klon.is_cancelled());
        assert!(klon.signal_expired(0) && klon.is_expired(0));
        assert_eq!(klon.remaining_ns(0), 0);
    }

    #[test]
    fn abbruch_wirkt_ueber_klone() {
        let budget = SearchBudget::new(0, Duration::from_secs(5));
        let clone = budget.clone();
        assert!(!clone.cancel.load(Ordering::Acquire));
        budget.cancel.store(true, Ordering::Release);
        assert!(clone.cancel.load(Ordering::Acquire));
        assert!(clone.is_expired(1));
    }
}
