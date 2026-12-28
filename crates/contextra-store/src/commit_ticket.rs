//! Executor-agnostisches [`CommitTicket`] ohne `tokio`, `futures` und `unsafe`
//! (`SPEC-IMPL-8R §8.1`, `B-541`).
//!
//! Ein [`CommitTicket`] ist die Store-seitige Umsetzung von
//! [`contextra_ports::commit_sink::CommitHandle`]. Es wird paarweise mit einem
//! [`CommitCompleter`] über [`CommitTicket::pair`] erzeugt: Der Schreibpfad
//! übergibt das Ticket an den Aufrufer und schließt es nach `fdatasync` bzw.
//! Ablehnung über [`CommitCompleter::complete`] ab. Wird der Completer ohne
//! Ergebnis verworfen, meldet das Ticket fail-closed
//! [`CommitOutcome::DurabilityOutcomeUnknown`].

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use contextra_ports::commit_applier::CommitOutcome;
use contextra_ports::commit_sink::{CommitHandle, CommitStatus};
use parking_lot::{Condvar, Mutex};

struct TicketSlot {
    outcome: Option<CommitOutcome>,
    waker: Option<Waker>,
    status: CommitStatus,
}

type SharedSlot = Arc<(Mutex<TicketSlot>, Condvar)>;

/// Ticket eines angenommenen Commits (`0 tokio`, `0 futures`, `0 unsafe`).
///
/// Implementiert [`Future<Output = CommitOutcome>`] und [`CommitHandle`].
/// Das Ergebnis kann genau einmal über [`Self::wait`],
/// [`Self::wait_timeout`] oder `.await` entnommen werden; [`Self::poll_seq`]
/// bleibt nicht-blockierend und liest den Stand über einen lock-freien
/// `Acquire`-Fastpath ab, solange der Commit noch offen ist.
#[must_use = "erst das Warten auf das Ticket sagt die Dauerhaftigkeit zu"]
pub struct CommitTicket {
    done: Arc<AtomicBool>,
    state: SharedSlot,
}

/// Schreibseite zu einem [`CommitTicket`].
///
/// Schließt das zugehörige Ticket genau einmal über [`Self::complete`] ab.
/// Wird der Completer ohne Aufruf von [`Self::complete`] gedroppt, setzt er
/// das Ticket fail-closed auf [`CommitOutcome::DurabilityOutcomeUnknown`] und
/// weckt alle Wartenden außerhalb des Mutex.
pub struct CommitCompleter {
    done: Arc<AtomicBool>,
    state: SharedSlot,
    completed: bool,
}

impl fmt::Debug for CommitTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitTicket")
            .field("done", &self.done.load(Ordering::Acquire))
            .finish()
    }
}

impl fmt::Debug for CommitCompleter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitCompleter")
            .field("completed", &self.completed)
            .field("done", &self.done.load(Ordering::Acquire))
            .finish()
    }
}

fn status_of(outcome: &CommitOutcome) -> CommitStatus {
    match outcome {
        CommitOutcome::Committed(receipt) => CommitStatus::Committed(receipt.seq),
        CommitOutcome::Rejected(_) => CommitStatus::Rejected,
        CommitOutcome::DurabilityOutcomeUnknown { .. } => CommitStatus::OutcomeUnknown,
    }
}

fn unknown_outcome(reason: &'static str) -> CommitOutcome {
    CommitOutcome::DurabilityOutcomeUnknown {
        reason: reason.into(),
    }
}

impl CommitTicket {
    /// Erzeugt ein neues Ticket-Paar `(CommitTicket, CommitCompleter)`.
    pub fn pair() -> (Self, CommitCompleter) {
        let done = Arc::new(AtomicBool::new(false));
        let state = Arc::new((
            Mutex::new(TicketSlot {
                outcome: None,
                waker: None,
                status: CommitStatus::Pending,
            }),
            Condvar::new(),
        ));
        let ticket = Self {
            done: Arc::clone(&done),
            state: Arc::clone(&state),
        };
        let completer = CommitCompleter {
            done,
            state,
            completed: false,
        };
        (ticket, completer)
    }

    /// Blockiert den aktuellen Thread bis zum Ausgang des Commits.
    pub fn wait(self) -> CommitOutcome {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock();
        while !self.done.load(Ordering::Acquire) {
            cvar.wait(&mut guard);
        }
        guard
            .outcome
            .take()
            .unwrap_or_else(|| unknown_outcome("CommitTicket-Ergebnis wurde bereits ausgelesen"))
    }

    /// Blockiert höchstens `timeout` bis zum Ausgang des Commits.
    ///
    /// Steht das Ergebnis bei Fristablauf bereits fest, wird es geliefert;
    /// andernfalls lautet der Rückgabewert fail-closed
    /// [`CommitOutcome::DurabilityOutcomeUnknown`], niemals `Rejected`.
    pub fn wait_timeout(self, timeout: Duration) -> CommitOutcome {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock();
        if !self.done.load(Ordering::Acquire) {
            let _timed_out =
                cvar.wait_while_for(&mut guard, |_| !self.done.load(Ordering::Acquire), timeout);
        }
        if self.done.load(Ordering::Acquire) {
            return guard.outcome.take().unwrap_or_else(|| {
                unknown_outcome("CommitTicket-Ergebnis wurde bereits ausgelesen")
            });
        }
        unknown_outcome("Zeitüberschreitung beim Warten auf CommitTicket")
    }

    /// Fragt den aktuellen Stand ohne Blockieren und ohne Verbrauch des Tickets ab.
    pub fn poll_seq(&self) -> CommitStatus {
        if !self.done.load(Ordering::Acquire) {
            return CommitStatus::Pending;
        }
        let (lock, _) = &*self.state;
        lock.lock().status
    }
}

impl CommitCompleter {
    /// Schließt das zugehörige [`CommitTicket`] mit `outcome` ab und weckt
    /// Wartende erst nach Freigabe des Mutex.
    pub fn complete(mut self, outcome: CommitOutcome) {
        self.completed = true;
        self.finish(outcome);
    }

    fn finish(&self, outcome: CommitOutcome) {
        let status = status_of(&outcome);
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock();
        guard.status = status;
        guard.outcome = Some(outcome);
        let waker = guard.waker.take();
        // `Release` paart sich mit dem `Acquire`-Fastpath in `poll`/`poll_seq`.
        self.done.store(true, Ordering::Release);
        // Erst nach Freigabe des Locks wecken, damit Aufgeweckte nicht sofort blockieren.
        drop(guard);
        cvar.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Drop for CommitCompleter {
    fn drop(&mut self) {
        if !self.completed {
            self.finish(unknown_outcome(
                "CommitCompleter wurde ohne Ergebnis verworfen",
            ));
        }
    }
}

impl Future for CommitTicket {
    type Output = CommitOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (lock, _) = &*self.state;
        if self.done.load(Ordering::Acquire) {
            let mut guard = lock.lock();
            return Poll::Ready(guard.outcome.take().unwrap_or_else(|| {
                unknown_outcome("CommitTicket-Ergebnis wurde bereits ausgelesen")
            }));
        }

        let mut guard = lock.lock();
        if let Some(outcome) = guard.outcome.take() {
            return Poll::Ready(outcome);
        }
        match &mut guard.waker {
            Some(existing) => existing.clone_from(cx.waker()),
            None => guard.waker = Some(cx.waker().clone()),
        }
        if let Some(outcome) = guard.outcome.take() {
            guard.waker = None;
            return Poll::Ready(outcome);
        }
        Poll::Pending
    }
}

impl CommitHandle for CommitTicket {
    fn wait(self: Box<Self>) -> CommitOutcome {
        (*self).wait()
    }

    fn wait_timeout(self: Box<Self>, timeout: Duration) -> CommitOutcome {
        (*self).wait_timeout(timeout)
    }

    fn poll_seq(&self) -> CommitStatus {
        Self::poll_seq(self)
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread;
    use std::time::Duration;

    use contextra_ports::commit_applier::{CommitOutcome, CommitReceipt};
    use contextra_ports::commit_sink::{CommitHandle, CommitStatus};
    use contextra_types::{CommitSeq, ContextraError};

    use super::{CommitTicket, SharedSlot};

    struct ProbeWaker {
        wakes: AtomicUsize,
        lock_free_on_wake: AtomicBool,
        state: SharedSlot,
    }

    impl Wake for ProbeWaker {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            // Prüft direkt, dass `complete` den Mutex vor `waker.wake()` freigegeben hat.
            let (lock, _) = &*self.state;
            let free = lock.try_lock().is_some();
            self.lock_free_on_wake.store(free, Ordering::Release);
            self.wakes.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn committed(seq: u64) -> CommitOutcome {
        CommitOutcome::Committed(CommitReceipt {
            seq: CommitSeq::from_wire(seq),
            slots: Vec::new(),
        })
    }

    #[test]
    fn ticket_erfuellt_commit_handle_trait_bounds() {
        fn pruefe<T: CommitHandle + Send + Unpin>() {}
        pruefe::<CommitTicket>();
    }

    #[test]
    fn wait_und_poll_seq_vor_und_nach_complete() {
        let (ticket, completer) = CommitTicket::pair();
        assert_eq!(ticket.poll_seq(), CommitStatus::Pending);

        completer.complete(committed(42));
        assert_eq!(
            ticket.poll_seq(),
            CommitStatus::Committed(CommitSeq::from_wire(42))
        );

        let receipt = ticket.wait().into_receipt().unwrap();
        assert_eq!(receipt.seq, CommitSeq::from_wire(42));
    }

    #[test]
    fn wait_und_poll_seq_bei_rejected() {
        let (ticket, completer) = CommitTicket::pair();
        completer.complete(CommitOutcome::Rejected(ContextraError::Overloaded {
            retry_after_ms: 10,
        }));
        assert_eq!(ticket.poll_seq(), CommitStatus::Rejected);

        assert!(matches!(
            ticket.wait(),
            CommitOutcome::Rejected(ContextraError::Overloaded { retry_after_ms: 10 })
        ));
    }

    #[test]
    fn wait_timeout_laeuft_ab_und_complete_liefert_danach() {
        let (ticket, completer) = CommitTicket::pair();
        let outcome = Box::new(ticket).wait_timeout(Duration::from_millis(20));
        assert!(matches!(
            outcome,
            CommitOutcome::DurabilityOutcomeUnknown { .. }
        ));
        // Nach Fristablauf darf ein späteres `complete` weder blockieren noch paniken.
        completer.complete(committed(7));

        let (ticket2, completer2) = CommitTicket::pair();
        completer2.complete(committed(9));
        let outcome2 = Box::new(ticket2).wait_timeout(Duration::from_millis(50));
        assert_eq!(outcome2.into_result().unwrap(), CommitSeq::from_wire(9));
    }

    #[test]
    fn future_poll_registriert_waker_und_weckt_ausserhalb_des_locks() {
        let (mut ticket, completer) = CommitTicket::pair();
        let probe = Arc::new(ProbeWaker {
            wakes: AtomicUsize::new(0),
            lock_free_on_wake: AtomicBool::new(false),
            state: Arc::clone(&ticket.state),
        });
        let waker = Waker::from(Arc::clone(&probe));
        let mut cx = Context::from_waker(&waker);

        let first = std::pin::Pin::new(&mut ticket).poll(&mut cx);
        assert!(matches!(first, Poll::Pending));
        assert_eq!(probe.wakes.load(Ordering::Acquire), 0);

        completer.complete(committed(123));
        assert_eq!(probe.wakes.load(Ordering::Acquire), 1);
        assert!(
            probe.lock_free_on_wake.load(Ordering::Acquire),
            "waker.wake() darf nicht unter gehaltenem Mutex aufgerufen werden"
        );

        let second = std::pin::Pin::new(&mut ticket).poll(&mut cx);
        match second {
            Poll::Ready(outcome) => {
                assert_eq!(outcome.into_result().unwrap(), CommitSeq::from_wire(123));
            }
            Poll::Pending => panic!("zweiter Poll nach complete muss Ready liefern"),
        }
        // `poll_seq` bewahrt den gemeldeten Stand auch nach Entnahme des Ergebnisses.
        assert_eq!(
            ticket.poll_seq(),
            CommitStatus::Committed(CommitSeq::from_wire(123))
        );
    }

    #[test]
    fn drop_completer_ohne_complete_meldet_unbekannt() {
        let (ticket, completer) = CommitTicket::pair();
        drop(completer);
        assert_eq!(ticket.poll_seq(), CommitStatus::OutcomeUnknown);
        assert!(matches!(
            ticket.wait(),
            CommitOutcome::DurabilityOutcomeUnknown { .. }
        ));

        let (mut ticket2, completer2) = CommitTicket::pair();
        let probe = Arc::new(ProbeWaker {
            wakes: AtomicUsize::new(0),
            lock_free_on_wake: AtomicBool::new(false),
            state: Arc::clone(&ticket2.state),
        });
        let waker = Waker::from(Arc::clone(&probe));
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(
            std::pin::Pin::new(&mut ticket2).poll(&mut cx),
            Poll::Pending
        ));
        drop(completer2);
        assert_eq!(probe.wakes.load(Ordering::Acquire), 1);
        assert!(probe.lock_free_on_wake.load(Ordering::Acquire));
        assert!(matches!(
            std::pin::Pin::new(&mut ticket2).poll(&mut cx),
            Poll::Ready(CommitOutcome::DurabilityOutcomeUnknown { .. })
        ));
    }

    #[test]
    fn nebenlaeufiges_complete_aus_thread_und_wait() {
        let (ticket, completer) = CommitTicket::pair();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            completer.complete(committed(99));
        });

        let boxed: Box<dyn CommitHandle> = Box::new(ticket);
        let outcome = boxed.wait();
        handle.join().unwrap();
        assert_eq!(outcome.into_result().unwrap(), CommitSeq::from_wire(99));
    }
}
