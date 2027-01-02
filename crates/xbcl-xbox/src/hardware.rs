//! The hardware-facing corner of the kernel: `Hal*`, `Av*` (the video
//! encoder), `Mm*` physical-memory helpers, `Ob*`, interrupts and a couple
//! of one-liners.
//!
//! There is no real hardware under XBCL, so most of these exist to say "yes,
//! fine" in the way the game expects, while remembering what it asked for.
//! The one that matters for playing is `AvSetDisplayMode`: it tells us the
//! resolution and where the game's frame buffer lives, which is what the
//! graphics side will later show on screen.
//!
//! Two things here are *assumptions*, flagged where they happen: physical
//! addresses are the same as our guest addresses, and the interrupt vector
//! numbers are made up (nothing fires interrupts yet).

use crate::kernel::{HaltReason, Kernel, Outcome, STATUS_INVALID_HANDLE, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_SUCCESS};
use crate::memory::GuestMemory;
use crate::threads::ThreadEvent;

/// What the game last told `AvSetDisplayMode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayMode {
    pub mode: u32,
    pub format: u32,
    pub pitch: u32,
    pub frame_buffer: u32,
}

impl Kernel {
    /// `AvSetDisplayMode(register_base, step, mode, format, pitch, frame_buffer)`.
    pub(crate) fn av_set_display_mode(&mut self, mode: u32, format: u32, pitch: u32, frame_buffer: u32) -> Outcome {
        self.display = Some(DisplayMode { mode, format, pitch, frame_buffer });
        Outcome::Return(STATUS_SUCCESS)
    }

    /// `HalGetInterruptVector(bus_level, &irql)`: the real mapping is
    /// vector = 0x30 + level, with the IRQL counting down from 28. Assumed.
    pub(crate) fn hal_get_interrupt_vector(&mut self, mem: &mut dyn GuestMemory, level: u32, irql_out: u32) -> Outcome {
        if irql_out != 0 && !mem.write_u32(irql_out, 28u32.saturating_sub(level) & 0xFF) {
            return Outcome::BadAddress;
        }
        Outcome::Return(0x30 + level)
    }

    /// `ObReferenceObjectByHandle(handle, type, &object)`: there's no real
    /// object body to point at, so the handle itself stands in as the
    /// "pointer"; it's only ever handed back to `ObfDereferenceObject`.
    pub(crate) fn ob_reference_by_handle(&mut self, mem: &mut dyn GuestMemory, handle: u32, out: u32) -> Outcome {
        // -2 means "the calling thread" and -1 "the calling process" (NtCurrentThread / NtCurrentProcess):
        // never in the handle table, and the XDK's thread code asks for its own thread this way.
        let pseudo = handle == 0xFFFF_FFFE || handle == 0xFFFF_FFFF;
        if !pseudo && self.handles.get(handle).is_err() {
            return Outcome::Return(STATUS_INVALID_HANDLE);
        }
        if out != 0 && !mem.write_u32(out, handle) {
            return Outcome::BadAddress;
        }
        Outcome::Return(STATUS_SUCCESS)
    }

    /// `KeInsertQueueDpc(dpc, arg1, arg2)`: hands the DPC to the runner.
    /// Returns 1 if it queued, 0 if it was already waiting.
    pub(crate) fn ke_insert_queue_dpc(&mut self, mem: &mut dyn GuestMemory, dpc: u32) -> Outcome {
        let (Some(routine), Some(context)) = (mem.read_u32(dpc.wrapping_add(12)), mem.read_u32(dpc.wrapping_add(16))) else {
            return Outcome::BadAddress;
        };
        let event = ThreadEvent::Dpc { routine, dpc, context };
        if self.thread_events.contains(&event) {
            return Outcome::Return(0);
        }
        self.thread_events.push(event);
        Outcome::Return(1)
    }

    /// `MmAllocateContiguousMemoryEx(size, low, high, alignment, protect)`.
    /// The address-range limits are ignored (our whole pool is "low").
    pub(crate) fn mm_allocate_contiguous_ex(&mut self, size: u32, alignment: u32) -> Outcome {
        let align = alignment.max(4096).next_power_of_two();
        let at = self.contiguous.alloc(size, align).unwrap_or(0);
        if size == 0x8_0000 && self.pushbuffer_guess == 0 {
            self.pushbuffer_guess = at;
        }
        Outcome::Return(at)
    }

    /// `HalReadWritePCISpace(bus, slot, register, buffer, length, write)`: the
    /// kernel's way to peek at PCI configuration. A read fills the buffer with
    /// zeros (nothing is modelled behind it yet); a write is accepted and dropped.
    /// Zeros matter: the buffer is usually an uninitialised local on the game's
    /// stack, and leaving it alone hands the game garbage.
    pub(crate) fn hal_read_write_pci_space(&mut self, mem: &mut dyn GuestMemory, buffer: u32, length: u32, write: u32) -> Outcome {
        if write & 0xFF == 0 && length <= 256 && !mem.write(buffer, &vec![0u8; length as usize]) {
            return Outcome::BadAddress;
        }
        Outcome::Return(0)
    }

    /// `MmClaimGpuInstanceMemory(&padding_bytes)`: the graphics library asks for
    /// the GPU's "instance memory", a small area (it keeps object descriptors
    /// there) that on a real console sits at the very top of RAM. We hand out
    /// the requested amount of contiguous memory instead, with no padding.
    pub(crate) fn mm_claim_gpu_instance_memory(&mut self, mem: &mut dyn GuestMemory, bytes: u32, padding_out: u32) -> Outcome {
        if padding_out != 0 && !mem.write_u32(padding_out, 0) {
            return Outcome::BadAddress;
        }
        if self.gpu_instance_memory == 0 {
            self.gpu_instance_memory = self.contiguous.alloc(if bytes == 0 { 0x2_0000 } else { bytes }, 4096).unwrap_or(0);
        }
        Outcome::Return(self.gpu_instance_memory)
    }

    /// The Xbox stops dead on a bug check; so do we.
    pub(crate) fn ke_bug_check(&mut self) -> Outcome {
        Outcome::Halt(HaltReason::FatalError)
    }

    /// `ExQueryNonVolatileSetting`: the saved console settings (language,
    /// video, region). We have none stored, so every lookup says "not
    /// found" and the game falls back to its defaults.
    pub(crate) fn ex_query_nonvolatile_setting(&mut self) -> Outcome {
        Outcome::Return(STATUS_OBJECT_NAME_NOT_FOUND)
    }
}
