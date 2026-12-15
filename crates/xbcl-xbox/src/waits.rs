//! Waiting: `NtWaitForSingleObject` and friends, `KeDelayExecutionThread`
//! (sleep), and critical sections.
//!
//! The whole trick is to keep the kernel from ever *blocking*. A wait call
//! does one of three things:
//!
//! 1. **The wait is already satisfied**: it returns the status right away
//!    (`STATUS_WAIT_0 + index`).
//! 2. **The timeout is zero**: it returns `STATUS_TIMEOUT` right away.
//! 3. **Otherwise** it returns [`Outcome::Wait`] with a [`WaitSpec`]: "this
//!    thread is waiting for that." The caller (normally
//!    [`SharedKernel`](crate::shared::SharedKernel)) does the real blocking,
//!    re-asking [`Kernel::poll_wait`] whenever something might have changed.
//!
//! So the rules of what counts as "satisfied" live here and are testable on
//! their own; the sleeping and waking is a thin layer on top.
//!
//! **Critical sections** live in the game's memory, like on the real
//! kernel (a 16-byte header, then `LockCount`, `RecursionCount` and
//! `OwningThread`), and a contended `Enter` is just another wait. We keep
//! the NT conventions: `LockCount` is -1 when free and counts the owner plus
//! everyone waiting. The header's initial contents are **assumed**; nothing
//! has been seen reading them.

use std::time::Duration;

use crate::kernel::{Kernel, Object, Outcome, STATUS_INVALID_HANDLE, STATUS_INVALID_PARAMETER, STATUS_SUCCESS, STATUS_TIMEOUT};
use crate::memory::GuestMemory;

/// Offsets into an `RTL_CRITICAL_SECTION`.
const CS_LOCK_COUNT: u32 = 16;
const CS_RECURSION_COUNT: u32 = 20;
const CS_OWNING_THREAD: u32 = 24;

/// `NtWaitFor...`'s `WaitType`: `WaitAll` is 0, `WaitAny` is 1.
const WAIT_ALL: u32 = 0;

/// How long a wait may last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    /// Forever (a null timeout pointer).
    Infinite,
    /// Don't wait at all: a zero timeout, or an absolute time already past.
    Poll,
    After(Duration),
}

/// What a thread is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitTarget {
    /// Any or all of these objects.
    Handles { handles: Vec<u32>, wait_all: bool },
    /// Nothing: just sleep until the timeout runs out.
    Sleep,
    /// To own this critical section.
    CriticalSection(u32),
    /// A `KEVENT`/`KTIMER` in guest memory (the `Ke*` family).
    Dispatcher(u32),
    /// Several `Ke*` objects, any or all of them.
    DispatcherSet { addrs: Vec<u32>, wait_all: bool },
}

/// A wait the kernel couldn't finish on the spot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitSpec {
    pub target: WaitTarget,
    pub timeout: Timeout,
}

/// The answer to "can this wait finish now?"
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitPoll {
    /// Finished, with this status.
    Ready(u32),
    Pending,
}

impl Kernel {
    /// Reads a `PLARGE_INTEGER Timeout`: null is forever; zero is "don't
    /// wait"; negative is *relative* (the usual case) in 100 ns units;
    /// positive is an absolute system time.
    pub(crate) fn read_timeout(&self, mem: &dyn GuestMemory, ptr: u32) -> Result<Timeout, u32> {
        if ptr == 0 {
            return Ok(Timeout::Infinite);
        }
        let value = mem.read_u64(ptr).ok_or(STATUS_INVALID_PARAMETER)? as i64;
        Ok(match value {
            0 => Timeout::Poll,
            v if v < 0 => Timeout::After(Duration::from_nanos(v.unsigned_abs().saturating_mul(100))),
            v => {
                let now = self.system_time() as i64;
                if v <= now {
                    Timeout::Poll
                } else {
                    Timeout::After(Duration::from_nanos(((v - now) as u64).saturating_mul(100)))
                }
            }
        })
    }

    /// Is the object behind this handle signaled right now? `None` for a
    /// handle that isn't a waitable object.
    fn is_signaled(&self, handle: u32) -> Option<bool> {
        match self.handles.get(handle).ok()? {
            Object::Event { signaled, .. } => Some(*signaled),
            Object::Thread { id } => Some(self.threads.get(id).is_some_and(|t| t.exited)),
            Object::Semaphore { count, .. } => Some(*count > 0),
            Object::Mutant { owner, .. } => Some(*owner == 0 || *owner == self.current_thread),
            _ => None,
        }
    }

    /// A satisfied wait releases its object: an auto-reset (synchronization)
    /// event goes back to unsignaled, so exactly one waiter gets through.
    fn consume(&mut self, handle: u32) {
        let me = self.current_thread;
        match self.handles.get_mut(handle) {
            Ok(Object::Semaphore { count, .. }) => *count -= 1,
            Ok(Object::Mutant { owner, depth }) => {
                *owner = me;
                *depth += 1;
            }
            _ => {}
        }
        if let Ok(Object::Event { signaled, synchronization: true }) = self.handles.get_mut(handle) {
            *signaled = false;
        }
    }

    /// Can this wait finish now? If so, finishes it (consuming auto-reset
    /// events, taking the critical section) and says with what status.
    pub fn poll_wait(&mut self, mem: &mut dyn GuestMemory, target: &WaitTarget) -> WaitPoll {
        self.expire_timers(mem);
        match target {
            WaitTarget::Sleep => WaitPoll::Pending,
            WaitTarget::Handles { handles, wait_all } => {
                let mut flags = Vec::with_capacity(handles.len());
                for &h in handles {
                    match self.is_signaled(h) {
                        Some(s) => flags.push(s),
                        None => return WaitPoll::Ready(STATUS_INVALID_HANDLE),
                    }
                }
                if *wait_all {
                    if flags.iter().all(|&s| s) {
                        handles.iter().for_each(|&h| self.consume(h));
                        return WaitPoll::Ready(0);
                    }
                } else if let Some(i) = flags.iter().position(|&s| s) {
                    self.consume(handles[i]);
                    return WaitPoll::Ready(i as u32); // STATUS_WAIT_0 + i
                }
                WaitPoll::Pending
            }
            WaitTarget::DispatcherSet { addrs, wait_all } => {
                let state: Vec<Option<bool>> = addrs.iter().map(|&a| self.dispatcher_peek(mem, a)).collect();
                if state.iter().any(Option::is_none) {
                    return WaitPoll::Ready(STATUS_INVALID_PARAMETER);
                }
                if *wait_all {
                    if state.iter().all(|s| *s == Some(true)) {
                        for &a in addrs {
                            self.dispatcher_try_acquire(mem, a);
                        }
                        return WaitPoll::Ready(STATUS_SUCCESS);
                    }
                } else if let Some(i) = state.iter().position(|s| *s == Some(true)) {
                    self.dispatcher_try_acquire(mem, addrs[i]);
                    return WaitPoll::Ready(i as u32);
                }
                WaitPoll::Pending
            }
            WaitTarget::Dispatcher(addr) => match self.dispatcher_try_acquire(mem, *addr) {
                Some(true) => WaitPoll::Ready(STATUS_SUCCESS),
                Some(false) => WaitPoll::Pending,
                None => WaitPoll::Ready(STATUS_INVALID_PARAMETER),
            },
            WaitTarget::CriticalSection(addr) => {
                let me = self.current_thread;
                match mem.read_u32(addr.wrapping_add(CS_OWNING_THREAD)) {
                    Some(0) => {
                        mem.write_u32(addr + CS_OWNING_THREAD, me);
                        mem.write_u32(addr + CS_RECURSION_COUNT, 1);
                        WaitPoll::Ready(STATUS_SUCCESS)
                    }
                    Some(_) => WaitPoll::Pending,
                    None => WaitPoll::Ready(STATUS_INVALID_PARAMETER),
                }
            }
        }
    }

    /// Turns a first poll into the right [`Outcome`].
    pub(crate) fn begin_wait(&mut self, mem: &mut dyn GuestMemory, target: WaitTarget, timeout: Timeout) -> Outcome {
        let sleeping = target == WaitTarget::Sleep;
        match self.poll_wait(mem, &target) {
            WaitPoll::Ready(status) => Outcome::Return(status),
            // A zero-length sleep is just "let someone else run": it succeeds.
            WaitPoll::Pending if timeout == Timeout::Poll => Outcome::Return(if sleeping { STATUS_SUCCESS } else { STATUS_TIMEOUT }),
            WaitPoll::Pending => Outcome::Wait(WaitSpec { target, timeout }),
        }
    }

    pub(crate) fn nt_wait_single(&mut self, mem: &mut dyn GuestMemory, handle: u32, timeout_ptr: u32) -> Outcome {
        let timeout = match self.read_timeout(mem, timeout_ptr) {
            Ok(t) => t,
            Err(status) => return Outcome::Return(status),
        };
        self.begin_wait(mem, WaitTarget::Handles { handles: vec![handle], wait_all: false }, timeout)
    }

    pub(crate) fn nt_wait_multiple(&mut self, mem: &mut dyn GuestMemory, count: u32, handles_ptr: u32, wait_type: u32, timeout_ptr: u32) -> Outcome {
        // NT's own limit is 64 objects; it also stops a nonsense count from allocating.
        if count == 0 || count > 64 {
            return Outcome::Return(STATUS_INVALID_PARAMETER);
        }
        let mut handles = Vec::with_capacity(count as usize);
        for i in 0..count {
            match handles_ptr.checked_add(i * 4).and_then(|at| mem.read_u32(at)) {
                Some(h) => handles.push(h),
                None => return Outcome::Return(STATUS_INVALID_PARAMETER),
            }
        }
        let timeout = match self.read_timeout(mem, timeout_ptr) {
            Ok(t) => t,
            Err(status) => return Outcome::Return(status),
        };
        self.begin_wait(mem, WaitTarget::Handles { handles, wait_all: wait_type == WAIT_ALL }, timeout)
    }

    /// `KeDelayExecutionThread(mode, alertable, &interval)`: sleep.
    pub(crate) fn ke_delay_execution(&mut self, mem: &mut dyn GuestMemory, interval_ptr: u32) -> Outcome {
        let timeout = match self.read_timeout(mem, interval_ptr) {
            Ok(t) => t,
            Err(status) => return Outcome::Return(status),
        };
        self.begin_wait(mem, WaitTarget::Sleep, timeout)
    }

    // -----------------------------------------------------------------------
    // Critical sections
    // -----------------------------------------------------------------------

    /// `RtlInitializeCriticalSection(cs)`: free, nobody inside.
    pub(crate) fn rtl_initialize_critical_section(&mut self, mem: &mut dyn GuestMemory, cs: u32) -> Outcome {
        // The 16-byte header is a "synchronization event" dispatcher header:
        // type 1, size 4 (dwords), not signaled, an empty wait list that
        // points at itself. Assumed to be what the real one looks like.
        let header: [u32; 4] = [0x0004_0001, 0, cs.wrapping_add(8), cs.wrapping_add(8)];
        let ok = header.iter().enumerate().all(|(i, w)| mem.write_u32(cs.wrapping_add(i as u32 * 4), *w))
            && mem.write_u32(cs.wrapping_add(CS_LOCK_COUNT), u32::MAX) // -1: free
            && mem.write_u32(cs.wrapping_add(CS_RECURSION_COUNT), 0)
            && mem.write_u32(cs.wrapping_add(CS_OWNING_THREAD), 0);
        if ok {
            Outcome::Return(0)
        } else {
            Outcome::BadAddress
        }
    }

    /// `RtlEnterCriticalSection(cs)`: take it, or wait for it. Entering one
    /// you already own is fine; it just counts deeper.
    pub(crate) fn rtl_enter_critical_section(&mut self, mem: &mut dyn GuestMemory, cs: u32) -> Outcome {
        let (Some(lock_count), Some(owner)) = (mem.read_u32(cs.wrapping_add(CS_LOCK_COUNT)), mem.read_u32(cs.wrapping_add(CS_OWNING_THREAD))) else {
            return Outcome::BadAddress;
        };
        let me = self.current_thread;
        // LockCount counts the owner plus every waiter, so this thread joins
        // it whether it gets in now or has to wait.
        mem.write_u32(cs + CS_LOCK_COUNT, lock_count.wrapping_add(1));
        if owner == me {
            let depth = mem.read_u32(cs + CS_RECURSION_COUNT).unwrap_or(0);
            mem.write_u32(cs + CS_RECURSION_COUNT, depth + 1);
            return Outcome::Return(0);
        }
        self.begin_wait(mem, WaitTarget::CriticalSection(cs), Timeout::Infinite)
    }

    /// `RtlTryEnterCriticalSection(cs)`: 1 if we got it, 0 if someone else has it.
    pub(crate) fn rtl_try_enter_critical_section(&mut self, mem: &mut dyn GuestMemory, cs: u32) -> Outcome {
        let (Some(lock_count), Some(owner)) = (mem.read_u32(cs.wrapping_add(CS_LOCK_COUNT)), mem.read_u32(cs.wrapping_add(CS_OWNING_THREAD))) else {
            return Outcome::BadAddress;
        };
        let me = self.current_thread;
        if owner == 0 {
            mem.write_u32(cs + CS_LOCK_COUNT, lock_count.wrapping_add(1));
            mem.write_u32(cs + CS_OWNING_THREAD, me);
            mem.write_u32(cs + CS_RECURSION_COUNT, 1);
            Outcome::Return(1)
        } else if owner == me {
            mem.write_u32(cs + CS_LOCK_COUNT, lock_count.wrapping_add(1));
            let depth = mem.read_u32(cs + CS_RECURSION_COUNT).unwrap_or(0);
            mem.write_u32(cs + CS_RECURSION_COUNT, depth + 1);
            Outcome::Return(1)
        } else {
            Outcome::Return(0)
        }
    }

    /// `RtlLeaveCriticalSection(cs)`. Leaving one you don't own does nothing
    /// (real Windows raises an exception; a stray extra Leave shouldn't be
    /// able to corrupt a lock somebody else holds).
    pub(crate) fn rtl_leave_critical_section(&mut self, mem: &mut dyn GuestMemory, cs: u32) -> Outcome {
        let (Some(lock_count), Some(owner), Some(depth)) = (
            mem.read_u32(cs.wrapping_add(CS_LOCK_COUNT)),
            mem.read_u32(cs.wrapping_add(CS_OWNING_THREAD)),
            mem.read_u32(cs.wrapping_add(CS_RECURSION_COUNT)),
        ) else {
            return Outcome::BadAddress;
        };
        if owner != self.current_thread || depth == 0 {
            return Outcome::Return(0);
        }
        mem.write_u32(cs + CS_LOCK_COUNT, lock_count.wrapping_sub(1));
        mem.write_u32(cs + CS_RECURSION_COUNT, depth - 1);
        if depth == 1 {
            mem.write_u32(cs + CS_OWNING_THREAD, 0); // free; a waiter takes it on its next poll
        }
        Outcome::Return(0)
    }
}
