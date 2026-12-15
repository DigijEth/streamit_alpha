//! Threads, as the kernel sees them.
//!
//! A game thread is a real thread on the PC, started and run by the runner.
//! The kernel's part is bookkeeping: hand out thread ids, remember who has
//! finished (so `NtWaitForSingleObject` on a thread handle works), count
//! suspensions, and tell the runner what to *do* about it.
//!
//! That "tell the runner" bit is the [`ThreadEvent`] queue. Creating a
//! thread doesn't start it here; it queues `ThreadEvent::Start` and the
//! runner starts a host thread when it next calls
//! [`Kernel::take_thread_events`]. Keeping the kernel from owning real
//! threads is what lets us test all of this without any.
//!
//! Which thread is making the current call is `current_thread`; the runner
//! sets it (via [`Kernel::set_current_thread`], or the `SharedKernel`
//! wrapper does) before each call. The first thread is id 1.

use crate::kernel::{Kernel, Object, Outcome, STATUS_INVALID_HANDLE, STATUS_INVALID_PARAMETER, STATUS_NO_MEMORY, STATUS_SUCCESS};
use crate::memory::GuestMemory;

pub type ThreadId = u32;

/// Everything the runner needs to start a game thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadSpec {
    pub id: ThreadId,
    /// Where the thread's code starts, and the one argument it gets.
    pub start_routine: u32,
    pub context: u32,
    /// If non-zero, the kernel starts the thread by calling this with
    /// `(start_routine, context)` instead (the XAPI does this to wrap the
    /// game's function with its own setup and cleanup).
    pub system_routine: u32,
    /// Bytes of thread-local storage the game asked for.
    pub tls_size: u32,
    /// Created suspended: don't run it until a `Resume`.
    pub suspended: bool,
}

/// Something for the runner to do to a host thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadEvent {
    Start(ThreadSpec),
    Suspend(ThreadId),
    Resume(ThreadId),
    /// A deferred procedure call is due: run `routine(dpc, context, 0, 0)`
    /// on a game-side thread at DISPATCH level.
    Dpc { routine: u32, dpc: u32, context: u32 },
}

/// What we remember about each thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThreadState {
    pub exited: bool,
    pub exit_status: u32,
    pub suspend_count: u32,
}

impl Kernel {
    pub fn set_current_thread(&mut self, id: ThreadId) {
        self.current_thread = id;
    }

    /// The thread events queued since the last call, oldest first. The
    /// runner drains this after every kernel call.
    pub fn take_thread_events(&mut self) -> Vec<ThreadEvent> {
        std::mem::take(&mut self.thread_events)
    }

    pub fn thread_state(&self, id: ThreadId) -> Option<ThreadState> {
        self.threads.get(&id).copied()
    }

    /// `PsCreateSystemThreadEx(&handle, ext_size, stack, tls, &id, start,
    /// context, suspended, debugger, system_routine)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ps_create_system_thread(
        &mut self,
        mem: &mut dyn GuestMemory,
        handle_out: u32,
        id_out: u32,
        start_routine: u32,
        context: u32,
        tls_size: u32,
        suspended: u32,
        system_routine: u32,
    ) -> u32 {
        if handle_out == 0 || start_routine == 0 {
            return STATUS_INVALID_PARAMETER;
        }
        let id = self.next_thread_id;
        let Ok(handle) = self.handles.insert(Object::Thread { id }) else { return STATUS_NO_MEMORY };
        if !mem.write_u32(handle_out, handle) || (id_out != 0 && !mem.write_u32(id_out, id)) {
            let _ = self.handles.close(handle);
            return STATUS_INVALID_PARAMETER;
        }
        self.next_thread_id += 1;
        let suspended = suspended & 0xFF != 0;
        self.threads.insert(id, ThreadState { suspend_count: u32::from(suspended), ..ThreadState::default() });
        self.thread_events.push(ThreadEvent::Start(ThreadSpec { id, start_routine, context, system_routine, tls_size, suspended }));
        STATUS_SUCCESS
    }

    /// `PsTerminateSystemThread(status)`: the calling thread ends here. The
    /// runner must stop running that host thread when it sees
    /// [`Outcome::ThreadExit`]; the exit also wakes anyone waiting on it.
    pub(crate) fn ps_terminate_system_thread(&mut self, status: u32) -> Outcome {
        if let Some(t) = self.threads.get_mut(&self.current_thread) {
            t.exited = true;
            t.exit_status = status;
        } else {
            // The main thread never went through PsCreateSystemThreadEx; give it a record.
            self.threads.insert(self.current_thread, ThreadState { exited: true, exit_status: status, suspend_count: 0 });
        }
        Outcome::ThreadExit(status)
    }

    /// `NtSuspendThread` and `NtResumeThread`. Both report the *previous*
    /// suspend count. The runner does the actual stopping and starting.
    pub(crate) fn nt_suspend_resume(&mut self, mem: &mut dyn GuestMemory, handle: u32, previous_out: u32, resume: bool) -> u32 {
        let id = match self.handles.get(handle) {
            Ok(Object::Thread { id }) => *id,
            _ => return STATUS_INVALID_HANDLE,
        };
        let Some(state) = self.threads.get_mut(&id) else { return STATUS_INVALID_HANDLE };
        let previous = state.suspend_count;
        if resume {
            state.suspend_count = previous.saturating_sub(1);
            if previous == 1 {
                self.thread_events.push(ThreadEvent::Resume(id));
            }
        } else {
            state.suspend_count = previous + 1;
            if previous == 0 {
                self.thread_events.push(ThreadEvent::Suspend(id));
            }
        }
        if previous_out != 0 && !mem.write_u32(previous_out, previous) {
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }
}
