//! Dispatcher objects that live in the game's own memory: `KEVENT`,
//! `KTIMER`, `KDPC`, plus the interrupt-level (IRQL) calls and a couple of
//! small CPU helpers.
//!
//! Unlike the `Nt*` objects (which the kernel keeps and hands out handles
//! for), a game declares a `KEVENT` as a plain struct and passes its
//! address around. All of them start with the same 16-byte header:
//!
//! ```text
//!  +0 u8  Type        0 = notification event, 1 = synchronization event,
//!                     8 = notification timer, 9 = synchronization timer
//!  +1 u8  Absolute
//!  +2 u8  Size        in dwords
//!  +3 u8  Inserted
//!  +4 i32 SignalState > 0 means signaled
//!  +8 ..  WaitListHead (two pointers; we never use them: waiting is done
//!         by polling, see waits.rs)
//! ```
//!
//! A `KDPC` (a deferred procedure call: "run this function soon") is
//! `{ Type, Number, Importance, ListEntry(8), Routine @12, Context @16,
//! Arg1 @20, Arg2 @24 }`. We don't run DPCs ourselves; when a timer with a
//! DPC expires we queue a [`ThreadEvent::Dpc`] for the runner, which calls
//! the routine on a game-side thread.
//!
//! Timers expire *lazily*: nothing ticks in the background, the kernel just
//! checks the clock at the start of each call and whenever a wait polls
//! (a waiter on a timer wakes up every few milliseconds to do that).
//!
//! The header layout is from the public nxdk headers; how a real kernel
//! fills in the *unused* fields is assumed.

use crate::kernel::{Kernel, Outcome, STATUS_INVALID_PARAMETER, STATUS_SUCCESS};
use crate::memory::GuestMemory;
use crate::threads::ThreadEvent;

const TYPE_NOTIFICATION_EVENT: u8 = 0;
const TYPE_SYNC_EVENT: u8 = 1;
const TYPE_NOTIFICATION_TIMER: u8 = 8;
const TYPE_SYNC_TIMER: u8 = 9;


/// A timer the game has armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ArmedTimer {
    /// Interrupt time (100 ns since boot) when it goes off.
    pub due: u64,
    /// Repeat interval in 100 ns, 0 for one-shot.
    pub period: u64,
    pub dpc: u32,
}

impl Kernel {
    // ---- events ----------------------------------------------------------

    /// `KeInitializeEvent(event, type, state)`.
    pub(crate) fn ke_initialize_event(&mut self, mem: &mut dyn GuestMemory, event: u32, kind: u32, state: u32) -> Outcome {
        let t = if kind == 1 { TYPE_SYNC_EVENT } else { TYPE_NOTIFICATION_EVENT };
        self.write_header(mem, event, t, 4, state & 0xFF != 0)
    }

    /// `KeSetEvent(event, increment, wait)`; returns the previous state.
    pub(crate) fn ke_set_event(&mut self, mem: &mut dyn GuestMemory, event: u32) -> Outcome {
        let Some(prev) = mem.read_u32(event.wrapping_add(4)) else { return Outcome::BadAddress };
        if !mem.write_u32(event + 4, 1) {
            return Outcome::BadAddress;
        }
        Outcome::Return(u32::from(prev as i32 > 0))
    }

    fn write_header(&mut self, mem: &mut dyn GuestMemory, at: u32, kind: u8, size: u8, signaled: bool) -> Outcome {
        let first = u32::from(kind) | (u32::from(size) << 16); // Absolute and Inserted stay 0
        let ok = mem.write_u32(at, first)
            && mem.write_u32(at.wrapping_add(4), u32::from(signaled))
            && mem.write_u32(at.wrapping_add(8), at.wrapping_add(8)) // empty wait list points at itself
            && mem.write_u32(at.wrapping_add(12), at.wrapping_add(8));
        if ok { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    // ---- timers and DPCs -------------------------------------------------

    /// `KeInitializeDpc(dpc, routine, context)`.
    pub(crate) fn ke_initialize_dpc(&mut self, mem: &mut dyn GuestMemory, dpc: u32, routine: u32, context: u32) -> Outcome {
        let ok = mem.write_u32(dpc, 19) // Type: DpcObject
            && mem.write_u32(dpc.wrapping_add(12), routine)
            && mem.write_u32(dpc.wrapping_add(16), context);
        if ok { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    /// `KeInitializeTimerEx(timer, type)`: 0 = notification, 1 = synchronization.
    pub(crate) fn ke_initialize_timer(&mut self, mem: &mut dyn GuestMemory, timer: u32, kind: u32) -> Outcome {
        let t = if kind == 1 { TYPE_SYNC_TIMER } else { TYPE_NOTIFICATION_TIMER };
        self.timers.remove(&timer);
        self.write_header(mem, timer, t, 10, false)
    }

    /// `KeSetTimer(timer, due_lo, due_hi, dpc)`: negative due time is
    /// relative, positive absolute. Returns whether it was already armed.
    pub(crate) fn ke_set_timer(&mut self, mem: &mut dyn GuestMemory, timer: u32, due: i64, dpc: u32) -> Outcome {
        self.ke_set_timer_ex(mem, timer, due, 0, dpc)
    }

    /// `KeSetTimerEx`: like `KeSetTimer`, repeating every `period_ms` milliseconds if non-zero.
    pub(crate) fn ke_set_timer_ex(&mut self, mem: &mut dyn GuestMemory, timer: u32, due: i64, period_ms: u32, dpc: u32) -> Outcome {
        if mem.read_u32(timer).is_none() {
            return Outcome::BadAddress;
        }
        let now = self.interrupt_time();
        let at = if due < 0 {
            now.saturating_add(due.unsigned_abs())
        } else {
            // Absolute system time: convert by how far away it is.
            let wall = self.system_time() as i64;
            now.saturating_add((due - wall).max(0) as u64)
        };
        let was_armed = self.timers.insert(timer, ArmedTimer { due: at, period: u64::from(period_ms) * 10_000, dpc }).is_some();
        mem.write_u32(timer.wrapping_add(4), 0); // setting a timer un-signals it
        Outcome::Return(u32::from(was_armed))
    }

    /// `KeCancelTimer(timer)`: returns whether it was still armed.
    pub(crate) fn ke_cancel_timer(&mut self, timer: u32) -> Outcome {
        Outcome::Return(u32::from(self.timers.remove(&timer).is_some()))
    }

    /// Fires every timer whose time has come: marks it signaled and queues
    /// its DPC. Called before each kernel call and each wait poll.
    pub fn expire_timers(&mut self, mem: &mut dyn GuestMemory) {
        if self.timers.is_empty() {
            return;
        }
        let now = self.interrupt_time();
        let due: Vec<u32> = self.timers.iter().filter(|(_, t)| t.due <= now).map(|(&a, _)| a).collect();
        for addr in due {
            let Some(t) = self.timers.remove(&addr) else { continue };
            if t.period > 0 {
                // A repeating timer is armed again for its next period.
                self.timers.insert(addr, ArmedTimer { due: t.due + t.period, ..t });
            }
            mem.write_u32(addr.wrapping_add(4), 1);
            if t.dpc != 0 {
                if let Some(routine) = mem.read_u32(t.dpc.wrapping_add(12)) {
                    let context = mem.read_u32(t.dpc.wrapping_add(16)).unwrap_or(0);
                    self.thread_events.push(ThreadEvent::Dpc { routine, dpc: t.dpc, context });
                }
            }
        }
    }

    // ---- waiting on them -------------------------------------------------

    /// Is the dispatcher object at `addr` signaled? Consumes it if it's an
    /// auto-reset kind. `None` if the type byte isn't one we know.
    pub(crate) fn dispatcher_try_acquire(&mut self, mem: &mut dyn GuestMemory, addr: u32) -> Option<bool> {
        let kind = (mem.read_u32(addr)? & 0xFF) as u8;
        let state = mem.read_u32(addr.wrapping_add(4))? as i32;
        match kind {
            TYPE_NOTIFICATION_EVENT | TYPE_NOTIFICATION_TIMER => Some(state > 0),
            TYPE_SYNC_EVENT | TYPE_SYNC_TIMER => {
                if state > 0 {
                    mem.write_u32(addr.wrapping_add(4), 0);
                }
                Some(state > 0)
            }
            _ => None,
        }
    }

    /// Like [`Kernel::dispatcher_try_acquire`] but only looks: nothing is consumed.
    pub(crate) fn dispatcher_peek(&self, mem: &dyn GuestMemory, addr: u32) -> Option<bool> {
        let kind = (mem.read_u32(addr)? & 0xFF) as u8;
        let state = mem.read_u32(addr.wrapping_add(4))? as i32;
        matches!(kind, TYPE_NOTIFICATION_EVENT | TYPE_SYNC_EVENT | TYPE_NOTIFICATION_TIMER | TYPE_SYNC_TIMER).then_some(state > 0)
    }

    /// Whether the object at `addr` is a timer (waiters then re-check on a
    /// short slice, since nothing else wakes them when it expires).
    pub(crate) fn is_timer_at(&self, addr: u32) -> bool {
        self.timers.contains_key(&addr)
    }

    /// `KeWaitForSingleObject(object, reason, mode, alertable, &timeout)`.
    pub(crate) fn ke_wait_single(&mut self, mem: &mut dyn GuestMemory, object: u32, timeout_ptr: u32) -> Outcome {
        let timeout = match self.read_timeout(mem, timeout_ptr) {
            Ok(t) => t,
            Err(s) => return Outcome::Return(s),
        };
        self.begin_wait(mem, crate::waits::WaitTarget::Dispatcher(object), timeout)
    }

    /// `KeWaitForMultipleObjects(count, objects[], type, reason, mode, alertable, &timeout, blocks)`:
    /// type 0 = all, 1 = any.
    pub(crate) fn ke_wait_multiple(&mut self, mem: &mut dyn GuestMemory, count: u32, objects: u32, wait_all: u32, timeout_ptr: u32) -> Outcome {
        if count == 0 || count > 64 {
            return Outcome::Return(STATUS_INVALID_PARAMETER);
        }
        let mut addrs = Vec::new();
        for i in 0..count {
            match mem.read_u32(objects.wrapping_add(4 * i)) {
                Some(a) => addrs.push(a),
                None => return Outcome::Return(STATUS_INVALID_PARAMETER),
            }
        }
        let timeout = match self.read_timeout(mem, timeout_ptr) {
            Ok(t) => t,
            Err(s) => return Outcome::Return(s),
        };
        self.begin_wait(mem, crate::waits::WaitTarget::DispatcherSet { addrs, wait_all: wait_all == 0 }, timeout)
    }

    // ---- IRQL and small CPU helpers --------------------------------------

    /// `KfRaiseIrql(new)`: returns the old level.
    pub(crate) fn kf_raise_irql(&mut self, new: u32) -> Outcome {
        Outcome::Return(std::mem::replace(&mut self.irql, new & 0xFF))
    }

    pub(crate) fn kf_lower_irql(&mut self, old: u32) -> Outcome {
        self.irql = old & 0xFF;
        Outcome::Return(0)
    }

    /// `KeSaveFloatingPointState`/`Restore`: games on a real Xbox bracket
    /// FPU use in interrupt code with these. Our game threads each have a
    /// real FPU, so there's nothing to save.
    pub(crate) fn ke_float_state(&mut self) -> Outcome {
        Outcome::Return(STATUS_SUCCESS)
    }

    /// `KeSetBasePriorityThread(thread, increment)`: priorities don't change
    /// how a PC schedules our host threads (yet); returns the old one (0).
    pub(crate) fn ke_set_base_priority(&mut self) -> Outcome {
        Outcome::Return(0)
    }

    /// `KeStallExecutionProcessor(microseconds)`: a busy-wait on a real
    /// kernel. Spin for tiny stalls (hardware poking code expects accuracy)
    /// and sleep for long ones so we don't burn a core.
    pub(crate) fn ke_stall(&mut self, micros: u32) -> Outcome {
        let d = std::time::Duration::from_micros(u64::from(micros.min(1_000_000)));
        if d >= std::time::Duration::from_millis(2) {
            // Long stalls sleep *outside* the kernel lock (as a wait), so other
            // threads keep running while this one is held up.
            return Outcome::Wait(crate::waits::WaitSpec { target: crate::waits::WaitTarget::Sleep, timeout: crate::waits::Timeout::After(d) });
        } else {
            let end = std::time::Instant::now() + d;
            while std::time::Instant::now() < end {
                std::hint::spin_loop();
            }
        }
        Outcome::Return(0)
    }

    /// `RtlNtStatusToDosError(status)`: the few we know, the rest become
    /// `ERROR_MR_MID_NOT_FOUND` (317) like Windows does for unmapped codes.
    pub(crate) fn rtl_nt_status_to_dos_error(&mut self, status: u32) -> Outcome {
        use crate::kernel::*;
        Outcome::Return(match status {
            STATUS_SUCCESS => 0,
            STATUS_INVALID_HANDLE => 6,
            STATUS_INVALID_PARAMETER => 87,
            STATUS_NO_MEMORY => 8,
            STATUS_ACCESS_DENIED => 5,
            STATUS_OBJECT_NAME_NOT_FOUND => 2,
            STATUS_OBJECT_PATH_NOT_FOUND => 3,
            STATUS_OBJECT_NAME_COLLISION => 183,
            STATUS_END_OF_FILE => 38,
            STATUS_BUFFER_OVERFLOW => 234,
            STATUS_TIMEOUT => 258,
            _ => 317,
        })
    }
}

