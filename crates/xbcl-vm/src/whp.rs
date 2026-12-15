//! Thin Rust bindings to the Windows Hypervisor Platform and its instruction emulator.
//!
//! The platform runs guest code on the real CPU in a virtual machine and hands
//! control back ("exits") whenever the guest touches something that isn't plain
//! memory: a hardware I/O port, a memory-mapped device register, an instruction
//! only a hypervisor may handle. The companion emulator library decodes the
//! faulting instruction for us and calls back with "the guest read/wrote N bytes
//! at port/address X", which is exactly what a device model wants to see.
//!
//! Struct layouts and numeric codes are from Microsoft's published
//! `WinHvPlatform.h` / `WinHvEmulation.h` documentation.

use std::ffi::c_void;

pub type Hresult = i32;

#[link(name = "WinHvPlatform")]
extern "system" {
    fn WHvCreatePartition(p: *mut isize) -> Hresult;
    fn WHvSetPartitionProperty(p: isize, code: u32, buf: *const c_void, size: u32) -> Hresult;
    fn WHvSetupPartition(p: isize) -> Hresult;
    fn WHvMapGpaRange(p: isize, src: *const c_void, gpa: u64, size: u64, flags: u32) -> Hresult;
    fn WHvCreateVirtualProcessor(p: isize, vp: u32, flags: u32) -> Hresult;
    fn WHvSetVirtualProcessorRegisters(p: isize, vp: u32, names: *const u32, count: u32, values: *const Value) -> Hresult;
    fn WHvGetVirtualProcessorRegisters(p: isize, vp: u32, names: *const u32, count: u32, values: *mut Value) -> Hresult;
    fn WHvRunVirtualProcessor(p: isize, vp: u32, ctx: *mut ExitContext, size: u32) -> Hresult;
    fn WHvDeletePartition(p: isize) -> Hresult;
}

#[link(name = "WinHvEmulation")]
extern "system" {
    fn WHvEmulatorCreateEmulator(callbacks: *const Callbacks, emu: *mut *mut c_void) -> Hresult;
    fn WHvEmulatorTryIoEmulation(emu: *mut c_void, context: *mut c_void, vp: *const VpContext, io: *const IoAccess, status: *mut u32) -> Hresult;
    fn WHvEmulatorTryMmioEmulation(emu: *mut c_void, context: *mut c_void, vp: *const VpContext, mem: *const MemAccess, status: *mut u32) -> Hresult;
}

#[link(name = "kernel32")]
extern "system" {
    fn VirtualAlloc(a: *mut c_void, s: usize, t: u32, p: u32) -> *mut c_void;
}

/// A register value (16 bytes: most registers use only the low 8).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Value(pub [u64; 2]);

/// Register names (the ones used here).
pub mod reg {
    pub const RAX: u32 = 0x0;
    pub const RCX: u32 = 0x1;
    pub const RDX: u32 = 0x2;
    pub const RBX: u32 = 0x3;
    pub const RSP: u32 = 0x4;
    pub const RBP: u32 = 0x5;
    pub const RSI: u32 = 0x6;
    pub const RDI: u32 = 0x7;
    pub const RIP: u32 = 0x10;
    pub const RFLAGS: u32 = 0x11;
    pub const ES: u32 = 0x12;
    pub const CS: u32 = 0x13;
    pub const SS: u32 = 0x14;
    pub const DS: u32 = 0x15;
    pub const FS: u32 = 0x16;
    pub const GS: u32 = 0x17;
    pub const CR0: u32 = 0x1C;
}

/// A segment register: base, limit, selector, attributes.
pub fn segment(base: u64, limit: u32, selector: u16, attributes: u16) -> Value {
    Value([base, u64::from(limit) | (u64::from(selector) << 32) | (u64::from(attributes) << 48)])
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Segment {
    pub base: u64,
    pub limit: u32,
    pub selector: u16,
    pub attributes: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VpContext {
    pub execution_state: u16,
    pub instruction_length_cr8: u8,
    pub reserved: u8,
    pub reserved2: u32,
    pub cs: Segment,
    pub rip: u64,
    pub rflags: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemAccess {
    pub instruction_byte_count: u8,
    pub reserved: [u8; 3],
    pub instruction_bytes: [u8; 16],
    pub access_info: u32,
    pub gpa: u64,
    pub gva: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IoAccess {
    pub instruction_byte_count: u8,
    pub reserved: [u8; 3],
    pub instruction_bytes: [u8; 16],
    pub access_info: u32,
    pub port: u16,
    pub reserved2: [u16; 3],
    pub rax: u64,
    pub rcx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub ds: Segment,
    pub es: Segment,
}

/// What the processor stopped for.
#[repr(C)]
pub struct ExitContext {
    pub reason: u32,
    pub reserved: u32,
    pub vp: VpContext,
    pub payload: [u8; 208],
}

pub const EXIT_MEMORY: u32 = 1;
pub const EXIT_IO: u32 = 2;
pub const EXIT_UNRECOVERABLE: u32 = 4;
pub const EXIT_HALT: u32 = 8;
pub const EXIT_CPUID: u32 = 0x1001;
pub const EXIT_MSR: u32 = 0x1000;

// ---- the instruction emulator's callback structures --------------------------

#[repr(C)]
pub struct IoCallbackAccess {
    pub direction: u8, // 0 read, 1 write
    pub port: u16,
    pub size: u16,
    pub data: u32,
}

#[repr(C)]
pub struct MemCallbackAccess {
    pub gpa: u64,
    pub direction: u8, // 0 read, 1 write
    pub size: u8,
    pub data: [u8; 8],
}

type IoCb = unsafe extern "system" fn(*mut c_void, *mut IoCallbackAccess) -> Hresult;
type MemCb = unsafe extern "system" fn(*mut c_void, *mut MemCallbackAccess) -> Hresult;
type GetRegsCb = unsafe extern "system" fn(*mut c_void, *const u32, u32, *mut Value) -> Hresult;
type SetRegsCb = unsafe extern "system" fn(*mut c_void, *const u32, u32, *const Value) -> Hresult;
type XlateCb = unsafe extern "system" fn(*mut c_void, u64, u32, *mut u32, *mut u64) -> Hresult;

#[repr(C)]
pub struct Callbacks {
    size: u32,
    reserved: u32,
    io: IoCb,
    mem: MemCb,
    get_regs: GetRegsCb,
    set_regs: SetRegsCb,
    translate: XlateCb,
}

/// What a machine provides to the emulator's callbacks.
pub trait Bus {
    fn io(&mut self, port: u16, size: u16, write: bool, data: u32) -> u32;
    fn mmio(&mut self, gpa: u64, size: u8, write: bool, data: u64) -> u64;
}

struct EmuContext<'a> {
    partition: isize,
    bus: &'a mut dyn Bus,
}

unsafe extern "system" fn cb_io(ctx: *mut c_void, a: *mut IoCallbackAccess) -> Hresult {
    let ctx = &mut *(ctx as *mut EmuContext);
    let a = &mut *a;
    let v = ctx.bus.io(a.port, a.size, a.direction != 0, a.data);
    if a.direction == 0 {
        a.data = v;
    }
    0
}

unsafe extern "system" fn cb_mem(ctx: *mut c_void, a: *mut MemCallbackAccess) -> Hresult {
    let ctx = &mut *(ctx as *mut EmuContext);
    let a = &mut *a;
    let write = a.direction != 0;
    let data = u64::from_le_bytes(a.data);
    let v = ctx.bus.mmio(a.gpa, a.size, write, data);
    if !write {
        a.data = v.to_le_bytes();
    }
    0
}

unsafe extern "system" fn cb_get_regs(ctx: *mut c_void, names: *const u32, count: u32, values: *mut Value) -> Hresult {
    let ctx = &*(ctx as *mut EmuContext);
    WHvGetVirtualProcessorRegisters(ctx.partition, 0, names, count, values)
}

unsafe extern "system" fn cb_set_regs(ctx: *mut c_void, names: *const u32, count: u32, values: *const Value) -> Hresult {
    let ctx = &*(ctx as *mut EmuContext);
    WHvSetVirtualProcessorRegisters(ctx.partition, 0, names, count, values)
}

unsafe extern "system" fn cb_translate(_ctx: *mut c_void, gva: u64, _flags: u32, result: *mut u32, gpa: *mut u64) -> Hresult {
    // Paging is not translated here: guest-virtual accesses that reach an MMIO exit already
    // carry their physical address; code that needs more is reported as unsupported.
    *result = 0; // translation succeeded
    *gpa = gva;
    0
}

pub struct Vm {
    partition: isize,
    emulator: *mut c_void,
    /// Host memory backing guest RAM (kept alive for the life of the VM).
    pub ram: *mut u8,
}

pub fn check(hr: Hresult, what: &str) -> Result<(), String> {
    if hr < 0 {
        Err(format!("{what} failed ({hr:#x})"))
    } else {
        Ok(())
    }
}

impl Vm {
    pub fn new(ram_bytes: usize) -> Result<Self, String> {
        // SAFETY: plain FFI calls; every result is checked.
        unsafe {
            let mut partition = 0isize;
            check(WHvCreatePartition(&mut partition), "creating the partition")?;
            let count: u32 = 1;
            check(WHvSetPartitionProperty(partition, 0x1FFF, &count as *const u32 as *const c_void, 4), "setting the processor count")?;
            check(WHvSetupPartition(partition), "setting up the partition")?;
            let ram = VirtualAlloc(std::ptr::null_mut(), ram_bytes, 0x3000, 4) as *mut u8;
            if ram.is_null() {
                return Err("couldn't allocate guest memory".into());
            }
            check(WHvMapGpaRange(partition, ram as *const c_void, 0, ram_bytes as u64, 7), "mapping RAM")?;
            check(WHvCreateVirtualProcessor(partition, 0, 0), "creating the processor")?;
            let callbacks = Callbacks { size: std::mem::size_of::<Callbacks>() as u32, reserved: 0, io: cb_io, mem: cb_mem, get_regs: cb_get_regs, set_regs: cb_set_regs, translate: cb_translate };
            let mut emulator = std::ptr::null_mut();
            check(WHvEmulatorCreateEmulator(&callbacks, &mut emulator), "creating the instruction emulator")?;
            Ok(Self { partition, emulator, ram })
        }
    }

    /// Maps a read-only block (a ROM) at guest-physical `gpa`.
    pub fn map_rom(&mut self, data: &[u8], gpa: u64) -> Result<(), String> {
        let size = data.len().next_multiple_of(4096);
        // SAFETY: allocates, copies into and maps host memory that lives as long as the process.
        unsafe {
            let host = VirtualAlloc(std::ptr::null_mut(), size, 0x3000, 4) as *mut u8;
            std::ptr::copy_nonoverlapping(data.as_ptr(), host, data.len());
            check(WHvMapGpaRange(self.partition, host as *const c_void, gpa, size as u64, 5), "mapping a ROM")
        }
    }

    pub fn set_regs(&mut self, names: &[u32], values: &[Value]) -> Result<(), String> {
        // SAFETY: slices of equal length.
        check(unsafe { WHvSetVirtualProcessorRegisters(self.partition, 0, names.as_ptr(), names.len() as u32, values.as_ptr()) }, "setting registers")
    }

    pub fn get_regs(&mut self, names: &[u32]) -> Result<Vec<Value>, String> {
        let mut out = vec![Value::default(); names.len()];
        // SAFETY: `out` has room for every register asked for.
        check(unsafe { WHvGetVirtualProcessorRegisters(self.partition, 0, names.as_ptr(), names.len() as u32, out.as_mut_ptr()) }, "reading registers")?;
        Ok(out)
    }

    /// Runs until the guest does something the bus has to answer, answers it, and returns the
    /// exit reason that ended the run if it can't be handled (so the caller can stop or report).
    pub fn run(&mut self, bus: &mut dyn Bus) -> Result<ExitContext, String> {
        let mut ctx = ExitContext { reason: 0, reserved: 0, vp: VpContext::default(), payload: [0; 208] };
        // SAFETY: the exit context has the size the platform expects.
        check(unsafe { WHvRunVirtualProcessor(self.partition, 0, &mut ctx, std::mem::size_of::<ExitContext>() as u32) }, "running the processor")?;
        let mut emu = EmuContext { partition: self.partition, bus };
        let ptr = &mut emu as *mut EmuContext as *mut c_void;
        let mut status = 0u32;
        match ctx.reason {
            EXIT_IO => {
                let io: IoAccess = unsafe { std::ptr::read_unaligned(ctx.payload.as_ptr() as *const IoAccess) };
                // SAFETY: the emulator calls back into `emu` while this call runs.
                let hr = unsafe { WHvEmulatorTryIoEmulation(self.emulator, ptr, &ctx.vp, &io, &mut status) };
                check(hr, "emulating an I/O instruction")?;
            }
            EXIT_MEMORY => {
                let mem: MemAccess = unsafe { std::ptr::read_unaligned(ctx.payload.as_ptr() as *const MemAccess) };
                // SAFETY: as above.
                let hr = unsafe { WHvEmulatorTryMmioEmulation(self.emulator, ptr, &ctx.vp, &mem, &mut status) };
                check(hr, "emulating a memory-mapped access")?;
            }
            _ => {}
        }
        Ok(ctx)
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        // SAFETY: the partition is ours and not used after this.
        unsafe {
            WHvDeletePartition(self.partition);
        }
    }
}
