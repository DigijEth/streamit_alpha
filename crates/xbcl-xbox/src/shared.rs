//! The thread-safe kernel: this is where waiting actually blocks.
//!
//! [`Kernel`] never blocks; when a call can't finish it hands back
//! [`Outcome::Wait`]. `SharedKernel` is the layer every game thread calls
//! through. It owns the kernel *and* the game's memory behind one lock,
//! runs the call, and if the answer is "wait", parks the host thread on a
//! condition variable until the wait can finish or its timeout runs out.
//!
//! One big lock is deliberately boring. Kernel calls are short, the waiting
//! happens *outside* the lock (that's what the condvar does), and a single
//! lock can't deadlock against itself. If profiling ever says otherwise,
//! this is the one file to change.
//!
//! After every call we wake everybody: any call might have signaled an
//! event or freed a critical section, and each sleeper just re-checks its
//! own condition. Wasteful in theory, fine for a game's handful of threads.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::kernel::{Kernel, Outcome, STATUS_SUCCESS, STATUS_TIMEOUT};
use crate::memory::GuestMemory;
use crate::threads::{ThreadEvent, ThreadId};
use crate::waits::{Timeout, WaitPoll, WaitSpec, WaitTarget};

struct Inner<M> {
    kernel: Kernel,
    memory: M,
}

pub struct SharedKernel<M: GuestMemory + Send> {
    inner: Mutex<Inner<M>>,
    changed: Condvar,
}

impl<M: GuestMemory + Send> SharedKernel<M> {
    pub fn new(kernel: Kernel, memory: M) -> Self {
        Self { inner: Mutex::new(Inner { kernel, memory }), changed: Condvar::new() }
    }

    // A thread that panicked while holding the lock shouldn't take every
    // other game thread down with it; the data is still consistent enough
    // for the rest to wind down.
    fn lock(&self) -> MutexGuard<'_, Inner<M>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs a kernel call as `thread`, blocking if it has to wait. The
    /// outcome is never [`Outcome::Wait`]: by the time this returns, the
    /// wait is over.
    pub fn call(&self, thread: ThreadId, ordinal: u32, args: &[u32]) -> Outcome {
        let mut guard = self.lock();
        guard.kernel.set_current_thread(thread);
        let inner = &mut *guard;
        let first = inner.kernel.call(&mut inner.memory, ordinal, args);
        // Something may have changed for the sleepers whatever we did.
        self.changed.notify_all();
        match first {
            Outcome::Wait(spec) => self.block(guard, thread, spec),
            other => other,
        }
    }

    fn block(&self, mut guard: MutexGuard<'_, Inner<M>>, thread: ThreadId, spec: WaitSpec) -> Outcome {
        let WaitSpec { target, timeout } = spec;
        let deadline = match timeout {
            Timeout::After(d) => Some(Instant::now() + d),
            _ => None,
        };
        loop {
            guard.kernel.set_current_thread(thread); // other threads changed it while we slept
            let inner = &mut *guard;
            if let WaitPoll::Ready(status) = inner.kernel.poll_wait(&mut inner.memory, &target) {
                self.changed.notify_all(); // taking an object can change what others see
                return Outcome::Return(status);
            }
            guard = match deadline {
                None => {
                    // Timers expire by the clock, not by a call, so a waiter on one
                    // has to look again every so often.
                    let timer = matches!(target, WaitTarget::Dispatcher(a) if guard.kernel.is_timer_at(a));
                    if timer {
                        self.changed.wait_timeout(guard, Duration::from_millis(2)).unwrap_or_else(|e| e.into_inner()).0
                    } else {
                        self.changed.wait(guard).unwrap_or_else(|e| e.into_inner())
                    }
                }
                Some(end) => {
                    let now = Instant::now();
                    if now >= end {
                        // A sleep that runs its full length is a success;
                        // any other wait that does is a timeout.
                        return Outcome::Return(if target == WaitTarget::Sleep { STATUS_SUCCESS } else { STATUS_TIMEOUT });
                    }
                    let mut slice = end - now;
                    if matches!(target, WaitTarget::Dispatcher(a) if guard.kernel.is_timer_at(a)) {
                        slice = slice.min(Duration::from_millis(2));
                    }
                    self.changed.wait_timeout(guard, slice).unwrap_or_else(|e| e.into_inner()).0
                }
            };
        }
    }

    /// The thread events queued so far; the runner starts and stops host
    /// threads from these.
    pub fn take_thread_events(&self) -> Vec<ThreadEvent> {
        self.lock().kernel.take_thread_events()
    }

    /// Looks at (or sets up) the kernel and memory directly, e.g. to mount
    /// the game's files before any thread runs.
    pub fn with<R>(&self, f: impl FnOnce(&mut Kernel, &mut M) -> R) -> R {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let result = f(&mut inner.kernel, &mut inner.memory);
        self.changed.notify_all();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exports::by_name;
    use crate::memory::FlatMemory;
    use std::sync::Arc;
    use std::time::Duration;

    const BASE: u32 = 0x1000;

    fn ord(name: &str) -> u32 {
        by_name(name).unwrap_or_else(|| panic!("no export called {name}")).ordinal as u32
    }

    fn shared() -> Arc<SharedKernel<FlatMemory>> {
        let kernel = Kernel::new((0x10_0000, 0x1_0000), (0x20_0000, 0x1_0000));
        Arc::new(SharedKernel::new(kernel, FlatMemory::new(0, 0x4000)))
    }

    /// Makes an event and returns its handle.
    fn event(k: &SharedKernel<FlatMemory>, synchronization: bool, signaled: bool) -> u32 {
        let out = BASE;
        let r = k.call(1, ord("NtCreateEvent"), &[out, 0, u32::from(synchronization), u32::from(signaled)]);
        assert_eq!(r, Outcome::Return(0));
        k.with(|_, m| m.read_u32(out).unwrap())
    }

    /// Puts a relative timeout (in milliseconds) in guest memory, returns its address.
    fn timeout_ms(k: &SharedKernel<FlatMemory>, at: u32, ms: i64) -> u32 {
        k.with(|_, m| m.write_u64(at, (-(ms * 10_000)) as u64));
        at
    }

    #[test]
    fn a_signaled_event_satisfies_a_wait_at_once() {
        let k = shared();
        let e = event(&k, false, true);
        assert_eq!(k.call(1, ord("NtWaitForSingleObject"), &[e, 0, 0]), Outcome::Return(0));
    }

    #[test]
    fn an_unsignaled_event_times_out() {
        let k = shared();
        let e = event(&k, false, false);
        let t = timeout_ms(&k, 0x2000, 30);
        let started = Instant::now();
        assert_eq!(k.call(1, ord("NtWaitForSingleObject"), &[e, 0, t]), Outcome::Return(STATUS_TIMEOUT));
        assert!(started.elapsed() >= Duration::from_millis(25), "it really waited");
    }

    #[test]
    fn a_zero_timeout_polls() {
        let k = shared();
        let e = event(&k, false, false);
        k.with(|_, m| m.write_u64(0x2000, 0));
        assert_eq!(k.call(1, ord("NtWaitForSingleObject"), &[e, 0, 0x2000]), Outcome::Return(STATUS_TIMEOUT));
    }

    #[test]
    fn another_thread_setting_the_event_wakes_the_waiter() {
        let k = shared();
        let e = event(&k, false, false);
        let waiter = {
            let k = Arc::clone(&k);
            std::thread::spawn(move || k.call(2, ord("NtWaitForSingleObject"), &[e, 0, 0]))
        };
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(k.call(1, ord("NtSetEvent"), &[e, 0]), Outcome::Return(0));
        assert_eq!(waiter.join().unwrap(), Outcome::Return(0));
    }

    #[test]
    fn an_auto_reset_event_lets_exactly_one_waiter_through() {
        let k = shared();
        let e = event(&k, true, false);
        let t = timeout_ms(&k, 0x2000, 200);
        let waiters: Vec<_> = (2..4)
            .map(|id| {
                let k = Arc::clone(&k);
                std::thread::spawn(move || k.call(id, ord("NtWaitForSingleObject"), &[e, 0, t]))
            })
            .collect();
        std::thread::sleep(Duration::from_millis(40));
        k.call(1, ord("NtSetEvent"), &[e, 0]);
        let results: Vec<_> = waiters.into_iter().map(|w| w.join().unwrap()).collect();
        let through = results.iter().filter(|r| **r == Outcome::Return(0)).count();
        assert_eq!(through, 1, "{results:?}");
        assert!(results.contains(&Outcome::Return(STATUS_TIMEOUT)));
    }

    #[test]
    fn wait_any_reports_which_object_and_wait_all_needs_every_one() {
        let k = shared();
        let a = event(&k, false, false);
        let b = k.with(|_, m| {
            m.write_u32(0x2100, 0);
            0
        });
        let _ = b;
        let b = {
            k.call(1, ord("NtCreateEvent"), &[BASE + 4, 0, 0, 1]);
            k.with(|_, m| m.read_u32(BASE + 4).unwrap())
        };
        k.with(|_, m| {
            m.write_u32(0x2100, a);
            m.write_u32(0x2104, b);
        });
        k.with(|_, m| m.write_u64(0x2000, 0));
        // wait type 1 = any: b is signaled, so index 1.
        assert_eq!(k.call(1, ord("NtWaitForMultipleObjectsEx"), &[2, 0x2100, 1, 0, 0, 0x2000]), Outcome::Return(1));
        // wait type 0 = all: a isn't, so with a zero timeout it times out.
        assert_eq!(k.call(1, ord("NtWaitForMultipleObjectsEx"), &[2, 0x2100, 0, 0, 0, 0x2000]), Outcome::Return(STATUS_TIMEOUT));
    }

    #[test]
    fn a_bad_handle_is_an_error_not_a_hang() {
        let k = shared();
        assert_eq!(k.call(1, ord("NtWaitForSingleObject"), &[0x1234, 0, 0]), Outcome::Return(crate::kernel::STATUS_INVALID_HANDLE));
    }

    #[test]
    fn sleeping_takes_the_time_and_succeeds() {
        let k = shared();
        let t = timeout_ms(&k, 0x2000, 30);
        let started = Instant::now();
        assert_eq!(k.call(1, ord("KeDelayExecutionThread"), &[0, 0, t]), Outcome::Return(0));
        assert!(started.elapsed() >= Duration::from_millis(25));
    }

    #[test]
    fn creating_a_thread_queues_a_start_and_the_handle_waits_for_its_exit() {
        let k = shared();
        // handle out, ext, stack, tls, id out, start, context, suspended, debugger, system routine
        let args = [BASE, 0, 0, 0, BASE + 4, 0x40_0000, 0xABCD, 0, 0, 0];
        assert_eq!(k.call(1, ord("PsCreateSystemThreadEx"), &args), Outcome::Return(0));
        let (handle, id) = k.with(|_, m| (m.read_u32(BASE).unwrap(), m.read_u32(BASE + 4).unwrap()));
        let events = k.take_thread_events();
        assert_eq!(events.len(), 1);
        let ThreadEvent::Start(spec) = events[0] else { panic!("expected a start, got {:?}", events[0]) };
        assert_eq!((spec.id, spec.start_routine, spec.context, spec.suspended), (id, 0x40_0000, 0xABCD, false));

        // Someone waits for it to finish...
        let waiter = {
            let k = Arc::clone(&k);
            std::thread::spawn(move || k.call(1, ord("NtWaitForSingleObject"), &[handle, 0, 0]))
        };
        std::thread::sleep(Duration::from_millis(30));
        // ...and the new thread ends itself.
        assert_eq!(k.call(id, ord("PsTerminateSystemThread"), &[7]), Outcome::ThreadExit(7));
        assert_eq!(waiter.join().unwrap(), Outcome::Return(0));
        assert_eq!(k.with(|k, _| k.thread_state(id)).unwrap().exit_status, 7);
    }

    #[test]
    fn suspend_and_resume_count_and_queue_events() {
        let k = shared();
        let args = [BASE, 0, 0, 0, 0, 0x40_0000, 0, 1, 0, 0]; // created suspended
        k.call(1, ord("PsCreateSystemThreadEx"), &args);
        let handle = k.with(|_, m| m.read_u32(BASE).unwrap());
        k.take_thread_events();
        assert_eq!(k.call(1, ord("NtResumeThread"), &[handle, BASE + 8]), Outcome::Return(0));
        assert_eq!(k.with(|_, m| m.read_u32(BASE + 8)), Some(1), "it was suspended once");
        assert_eq!(k.take_thread_events().len(), 1, "and now it runs");
    }

    #[test]
    fn ke_events_signal_wake_and_auto_reset() {
        let k = shared();
        let ev = 0x2000;
        k.call(1, ord("KeInitializeEvent"), &[ev, 1, 0]); // synchronization, unsignaled
        let t = timeout_ms(&k, 0x2100, 20);
        assert_eq!(k.call(1, ord("KeWaitForSingleObject"), &[ev, 0, 0, 0, t]), Outcome::Return(crate::kernel::STATUS_TIMEOUT));
        assert_eq!(k.call(1, ord("KeSetEvent"), &[ev, 0, 0]), Outcome::Return(0), "it was not signaled before");
        assert_eq!(k.call(1, ord("KeWaitForSingleObject"), &[ev, 0, 0, 0, 0]), Outcome::Return(0));
        assert_eq!(k.call(1, ord("KeWaitForSingleObject"), &[ev, 0, 0, 0, t]), Outcome::Return(crate::kernel::STATUS_TIMEOUT), "auto-reset: used up");
    }

    #[test]
    fn a_timer_fires_signals_and_queues_its_dpc() {
        let k = shared();
        let (timer, dpc) = (0x2000, 0x2200);
        k.call(1, ord("KeInitializeTimerEx"), &[timer, 0]);
        k.call(1, ord("KeInitializeDpc"), &[dpc, 0x40_1000, 0x77]);
        let due: i64 = -(20 * 10_000); // 20 ms from now
        assert_eq!(k.call(1, ord("KeSetTimer"), &[timer, due as u32, (due >> 32) as u32, dpc]), Outcome::Return(0));
        let started = Instant::now();
        assert_eq!(k.call(1, ord("KeWaitForSingleObject"), &[timer, 0, 0, 0, 0]), Outcome::Return(0));
        assert!(started.elapsed() >= Duration::from_millis(15));
        let events = k.take_thread_events();
        assert_eq!(events, vec![ThreadEvent::Dpc { routine: 0x40_1000, dpc, context: 0x77 }]);
    }

    #[test]
    fn a_cancelled_timer_never_fires() {
        let k = shared();
        let timer = 0x2000;
        k.call(1, ord("KeInitializeTimerEx"), &[timer, 0]);
        let due: i64 = -(10 * 10_000);
        k.call(1, ord("KeSetTimer"), &[timer, due as u32, (due >> 32) as u32, 0]);
        assert_eq!(k.call(1, ord("KeCancelTimer"), &[timer]), Outcome::Return(1));
        std::thread::sleep(Duration::from_millis(20));
        let t = timeout_ms(&k, 0x2100, 10);
        assert_eq!(k.call(1, ord("KeWaitForSingleObject"), &[timer, 0, 0, 0, t]), Outcome::Return(crate::kernel::STATUS_TIMEOUT));
    }

    #[test]
    fn irql_raises_and_restores() {
        let k = shared();
        assert_eq!(k.call(1, ord("KfRaiseIrql"), &[2]), Outcome::Return(0));
        assert_eq!(k.call(1, ord("KfRaiseIrql"), &[28]), Outcome::Return(2));
        assert_eq!(k.call(1, ord("KfLowerIrql"), &[0]), Outcome::Return(0));
        assert_eq!(k.call(1, ord("KfRaiseIrql"), &[0]), Outcome::Return(0));
    }

    #[test]
    fn a_critical_section_keeps_threads_out_one_at_a_time() {
        let k = shared();
        let cs = 0x3000;
        k.call(1, ord("RtlInitializeCriticalSection"), &[cs]);
        assert_eq!(k.call(1, ord("RtlEnterCriticalSection"), &[cs]), Outcome::Return(0));
        // Re-entering as the owner is fine.
        assert_eq!(k.call(1, ord("RtlEnterCriticalSection"), &[cs]), Outcome::Return(0));
        // Thread 2 can't take it, and TryEnter says so.
        assert_eq!(k.call(2, ord("RtlTryEnterCriticalSection"), &[cs]), Outcome::Return(0));

        let blocked = {
            let k = Arc::clone(&k);
            std::thread::spawn(move || k.call(2, ord("RtlEnterCriticalSection"), &[cs]))
        };
        std::thread::sleep(Duration::from_millis(30));
        assert!(!blocked.is_finished(), "thread 2 is stuck behind thread 1");
        k.call(1, ord("RtlLeaveCriticalSection"), &[cs]);
        std::thread::sleep(Duration::from_millis(20));
        assert!(!blocked.is_finished(), "one Leave only undoes one Enter");
        k.call(1, ord("RtlLeaveCriticalSection"), &[cs]);
        assert_eq!(blocked.join().unwrap(), Outcome::Return(0));
        // Thread 2 owns it now; a stray Leave from thread 1 must not free it.
        k.call(1, ord("RtlLeaveCriticalSection"), &[cs]);
        assert_eq!(k.call(1, ord("RtlTryEnterCriticalSection"), &[cs]), Outcome::Return(0));
    }
}
