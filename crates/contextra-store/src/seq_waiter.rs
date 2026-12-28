//! Executor-agnostisches Sequenznummern-Signal (`B-541`, `SPEC-IMPL-8R` §8.2).
//!
//! Ersetzt `tokio::sync::watch::Receiver<CommitSeq>` (`watch_visible_seq()`) durch eine
//! `0-tokio`- und `0-futures`-Implementierung mit lock-freiem `Acquire`-Fastpath,
//! synchronem `Condvar`-Warten und [`SeqChangedFuture`].

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use contextra_types::CommitSeq;
use parking_lot::{Condvar, Mutex};

/// Monotones Signal für sichtbare Commit-Sequenznummern (`0 tokio`, `0 futures`, `0 unsafe`).
///
/// Klone teilen denselben Atomzähler und dieselbe Warteliste.
#[derive(Clone, Debug)]
pub struct SeqWaiter {
    current: Arc<AtomicU64>,
    waiters: Arc<(Mutex<Vec<Waker>>, Condvar)>,
}

impl SeqWaiter {
    /// Erzeugt einen neuen [`SeqWaiter`] mit dem Startwert `initial`.
    #[must_use]
    pub fn new(initial: CommitSeq) -> Self {
        Self {
            current: Arc::new(AtomicU64::new(initial.as_u64())),
            waiters: Arc::new((Mutex::new(Vec::new()), Condvar::new())),
        }
    }

    /// Liefert den aktuell sichtbaren Stand (lock-freier `Acquire`-Fastpath).
    #[inline]
    #[must_use]
    pub fn current(&self) -> CommitSeq {
        CommitSeq::from_wire(self.current.load(Ordering::Acquire))
    }

    /// Hebt den Stand monoton auf mindestens `seq` an und weckt alle Wartenden.
    ///
    /// Alle `Waker` werden unter dem Mutex entnommen, der Guard wird **vor**
    /// `notify_all()` und allen `waker.wake()`-Aufrufen freigegeben, damit ein
    /// synchrones Re-Polling im `wake()` nicht in einen Deadlock läuft.
    pub fn publish(&self, seq: CommitSeq) {
        let prev = self.current.fetch_max(seq.as_u64(), Ordering::AcqRel);
        if seq.as_u64() <= prev {
            return;
        }
        let (lock, cvar) = &*self.waiters;
        let wakers = {
            let mut guard = lock.lock();
            std::mem::take(&mut *guard)
        };
        cvar.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    /// Wartet synchron, bis der sichtbare Stand mindestens `target` erreicht.
    #[must_use]
    pub fn wait_at_least(&self, target: CommitSeq) -> CommitSeq {
        let target_raw = target.as_u64();
        let cur = self.current.load(Ordering::Acquire);
        if cur >= target_raw {
            return CommitSeq::from_wire(cur);
        }
        let (lock, cvar) = &*self.waiters;
        let mut guard = lock.lock();
        cvar.wait_while(&mut guard, |_| {
            self.current.load(Ordering::Acquire) < target_raw
        });
        drop(guard);
        CommitSeq::from_wire(self.current.load(Ordering::Acquire))
    }

    /// Wartet synchron höchstens `timeout`, bis der Stand mindestens `target` erreicht.
    ///
    /// Nutzt direkt [`Condvar::wait_while_for`] ohne `SystemClock`/`Instant::now`
    /// (`ST-15`/`P28`).
    #[must_use]
    pub fn wait_at_least_timeout(&self, target: CommitSeq, timeout: Duration) -> Option<CommitSeq> {
        let target_raw = target.as_u64();
        let cur = self.current.load(Ordering::Acquire);
        if cur >= target_raw {
            return Some(CommitSeq::from_wire(cur));
        }
        let (lock, cvar) = &*self.waiters;
        let mut guard = lock.lock();
        let result = cvar.wait_while_for(
            &mut guard,
            |_| self.current.load(Ordering::Acquire) < target_raw,
            timeout,
        );
        drop(guard);
        if result.timed_out() {
            let after = self.current.load(Ordering::Acquire);
            if after >= target_raw {
                Some(CommitSeq::from_wire(after))
            } else {
                None
            }
        } else {
            Some(CommitSeq::from_wire(self.current.load(Ordering::Acquire)))
        }
    }

    /// Liefert ein Future, das auflöst, sobald der Stand strikt größer als `seen` ist.
    #[must_use]
    pub fn changed(&self, seen: CommitSeq) -> SeqChangedFuture {
        SeqChangedFuture {
            waiter: self.clone(),
            seen: seen.as_u64(),
        }
    }
}

/// Future von [`SeqWaiter::changed`], das bei `current > seen` auflöst (`Send + Unpin`).
#[derive(Debug)]
pub struct SeqChangedFuture {
    waiter: SeqWaiter,
    seen: u64,
}

impl Future for SeqChangedFuture {
    type Output = CommitSeq;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let cur = self.waiter.current.load(Ordering::Acquire);
        if cur > self.seen {
            return Poll::Ready(CommitSeq::from_wire(cur));
        }
        let (lock, _) = &*self.waiter.waiters;
        let mut guard = lock.lock();
        // Erneute Prüfung unter dem Lock schließt das Zeitfenster gegen verlorene Weckrufe.
        let cur = self.waiter.current.load(Ordering::Acquire);
        if cur > self.seen {
            return Poll::Ready(CommitSeq::from_wire(cur));
        }
        let waker = cx.waker();
        if !guard.iter().any(|existing| existing.will_wake(waker)) {
            guard.push(waker.clone());
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::task::Wake;

    struct LockProbeWaker {
        waiter: SeqWaiter,
        woken: AtomicBool,
        lock_was_free: AtomicBool,
    }

    impl Wake for LockProbeWaker {
        fn wake(self: Arc<Self>) {
            let (lock, _) = &*self.waiter.waiters;
            let free = lock.try_lock().is_some();
            self.lock_was_free.store(free, Ordering::Release);
            self.woken.store(true, Ordering::Release);
        }
    }

    fn seq(v: u64) -> CommitSeq {
        CommitSeq::from_wire(v)
    }

    #[test]
    fn publish_und_current_sind_monoton() {
        let waiter = SeqWaiter::new(seq(10));
        assert_eq!(waiter.current(), seq(10));

        waiter.publish(seq(5));
        assert_eq!(waiter.current(), seq(10));

        waiter.publish(seq(10));
        assert_eq!(waiter.current(), seq(10));

        waiter.publish(seq(42));
        assert_eq!(waiter.current(), seq(42));

        let clone = waiter.clone();
        clone.publish(seq(20));
        assert_eq!(waiter.current(), seq(42));
    }

    #[test]
    fn wait_at_least_weckt_ueber_thread() {
        let waiter = SeqWaiter::new(seq(0));
        let publisher = waiter.clone();

        let handle = std::thread::spawn(move || {
            publisher.publish(seq(3));
            publisher.publish(seq(7));
        });

        let reached = waiter.wait_at_least(seq(7));
        assert_eq!(reached, seq(7));
        handle.join().unwrap();
    }

    #[test]
    fn wait_at_least_timeout_treffer_und_ablauf() {
        let waiter = SeqWaiter::new(seq(1));

        // Fastpath: bereits erreicht.
        assert_eq!(
            waiter.wait_at_least_timeout(seq(1), Duration::from_millis(5)),
            Some(seq(1))
        );

        // Ablauf: Stand bleibt unter Ziel.
        assert_eq!(
            waiter.wait_at_least_timeout(seq(5), Duration::from_millis(15)),
            None
        );

        // Treffer vor Ablauf.
        let publisher = waiter.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            publisher.publish(seq(9));
        });

        assert_eq!(
            waiter.wait_at_least_timeout(seq(5), Duration::from_secs(2)),
            Some(seq(9))
        );
        handle.join().unwrap();
    }

    #[test]
    fn seq_changed_future_fastpath_und_waker_ausserhalb_des_locks() {
        let waiter = SeqWaiter::new(seq(4));

        // Typ muss Send + Unpin erfüllen.
        fn assert_send_unpin<T: Future<Output = CommitSeq> + Send + Unpin>() {}
        assert_send_unpin::<SeqChangedFuture>();

        // Fastpath: current (4) > seen (2).
        let probe_fast = Arc::new(LockProbeWaker {
            waiter: waiter.clone(),
            woken: AtomicBool::new(false),
            lock_was_free: AtomicBool::new(false),
        });
        let waker_fast = Waker::from(Arc::clone(&probe_fast));
        let mut cx_fast = Context::from_waker(&waker_fast);
        let mut fut_fast = waiter.changed(seq(2));
        assert_eq!(
            Pin::new(&mut fut_fast).poll(&mut cx_fast),
            Poll::Ready(seq(4))
        );
        assert!(!probe_fast.woken.load(Ordering::Acquire));

        // Langsamer Pfad: current (4) == seen (4) -> registrieren, dann publish -> Wake außerhalb Lock.
        let probe = Arc::new(LockProbeWaker {
            waiter: waiter.clone(),
            woken: AtomicBool::new(false),
            lock_was_free: AtomicBool::new(false),
        });
        let waker = Waker::from(Arc::clone(&probe));
        let mut cx = Context::from_waker(&waker);
        let mut fut = waiter.changed(seq(4));
        assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Pending);

        waiter.publish(seq(4));
        assert!(!probe.woken.load(Ordering::Acquire));

        waiter.publish(seq(5));
        assert!(probe.woken.load(Ordering::Acquire));
        assert!(probe.lock_was_free.load(Ordering::Acquire));
        assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(seq(5)));
    }
}
