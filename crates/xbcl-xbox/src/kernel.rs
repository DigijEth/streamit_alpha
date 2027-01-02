//! The Xbox kernel layer: our own implementation of the functions a game
//! imports from `xboxkrnl.exe`.
//!
//! The runner calls [`Kernel::call`] with the import's ordinal and its
//! arguments (already pulled off the game's stack or registers according to
//! its [`Abi`](crate::exports::Abi)). The kernel does the work against the
//! game's memory ([`GuestMemory`]) and returns an [`Outcome`] for the runner
//! to put in EAX (or EDX:EAX).
//!
//! Functions are added a few at a time. [`IMPLEMENTED`] lists what exists;
//! anything else comes back as [`Outcome::Unimplemented`] with its name, so a
//! game's first missing call is named, not guessed at. The signatures come
//! from the public-domain `nxdk` kernel header.

use std::time::{Duration, Instant};

use xbcl_common::handles::{Handle, HandleTable};
use xbcl_common::vfs::Vfs;

use crate::exports::{self, Abi};
use crate::heap::GuestHeap;
use crate::memory::GuestMemory;
use crate::namespace::Namespace;

pub const STATUS_SUCCESS: u32 = 0x0000_0000;
pub const STATUS_TIMEOUT: u32 = 0x0000_0102;
pub const STATUS_INVALID_HANDLE: u32 = 0xC000_0008;
pub const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
pub const STATUS_INVALID_DEVICE_REQUEST: u32 = 0xC000_0010;
pub const STATUS_NO_MEMORY: u32 = 0xC000_0017;
// The file functions need a few more. Values are the standard NT ones;
// the three marked (*) are not in nxdk's short list but are universal.
pub const STATUS_BUFFER_OVERFLOW: u32 = 0x8000_0005;
pub const STATUS_CONFLICTING_ADDRESSES: u32 = 0xC000_0018; // (*)
pub const STATUS_INVALID_INFO_CLASS: u32 = 0xC000_0003; // (*)
pub const STATUS_INFO_LENGTH_MISMATCH: u32 = 0xC000_0004; // (*)
pub const STATUS_END_OF_FILE: u32 = 0xC000_0011;
pub const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
pub const STATUS_BUFFER_TOO_SMALL: u32 = 0xC000_0023;
pub const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
pub const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
pub const STATUS_OBJECT_PATH_NOT_FOUND: u32 = 0xC000_003A;
pub const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;
pub const STATUS_NOT_A_DIRECTORY: u32 = 0xC000_0103; // (*)

/// Ticks per second of the performance counter. **Assumed** to be the Xbox
/// CPU's 733.333 MHz time-stamp rate; unconfirmed against a real console.
pub const PERF_FREQUENCY: u64 = 733_333_333;

/// The kernel functions implemented so far, by name.
pub const IMPLEMENTED: &[&str] = &[
    "AvGetSavedDataAddress",
    "AvSendTVEncoderOption",
    "AvSetDisplayMode",
    "AvSetSavedDataAddress",
    "DbgPrint",
    "ExAcquireReadWriteLockExclusive",
    "ExAcquireReadWriteLockShared",
    "ExAllocatePool",
    "ExAllocatePoolWithTag",
    "ExFreePool",
    "ExInitializeReadWriteLock",
    "ExQueryNonVolatileSetting",
    "ExQueryPoolBlockSize",
    "ExReadWriteRefurbInfo",
    "ExReleaseReadWriteLock",
    "ExSaveNonVolatileSetting",
    "FscSetCacheSize",
    "HalEnableSecureTrayEject",
    "HalGetInterruptVector",
    "HalInitiateShutdown",
    "HalIsResetOrShutdownPending",
    "HalReadSMBusValue",
    "HalReadSMCTrayState",
    "HalReadWritePCISpace",
    "HalRegisterShutdownNotification",
    "HalReturnToFirmware",
    "HalWriteSMBusValue",
    "IoCreateDevice",
    "IoCreateSymbolicLink",
    "IoDeleteSymbolicLink",
    "IoDismountVolumeByName",
    "KeBugCheck",
    "KeCancelTimer",
    "KeConnectInterrupt",
    "KeDelayExecutionThread",
    "KeDisconnectInterrupt",
    "KeInitializeDpc",
    "KeInitializeEvent",
    "KeInitializeInterrupt",
    "KeInitializeTimerEx",
    "KeInsertQueueDpc",
    "KeQueryBasePriorityThread",
    "KeQueryInterruptTime",
    "KeQueryPerformanceCounter",
    "KeQueryPerformanceFrequency",
    "KeQuerySystemTime",
    "KeRaiseIrqlToDpcLevel",
    "KeRemoveQueueDpc",
    "KeRestoreFloatingPointState",
    "KeSaveFloatingPointState",
    "KeSetBasePriorityThread",
    "KeSetEvent",
    "KeSetTimer",
    "KeSetTimerEx",
    "KeStallExecutionProcessor",
    "KeSynchronizeExecution",
    "KeWaitForMultipleObjects",
    "KeWaitForSingleObject",
    "KfLowerIrql",
    "KfRaiseIrql",
    "MmAllocateContiguousMemory",
    "MmAllocateContiguousMemoryEx",
    "MmAllocateSystemMemory",
    "MmClaimGpuInstanceMemory",
    "MmCreateKernelStack",
    "MmDeleteKernelStack",
    "MmFreeContiguousMemory",
    "MmFreeSystemMemory",
    "MmGetPhysicalAddress",
    "MmLockUnlockBufferPages",
    "MmLockUnlockPhysicalPage",
    "MmMapIoSpace",
    "MmPersistContiguousMemory",
    "MmQueryAddressProtect",
    "MmQueryAllocationSize",
    "MmQueryStatistics",
    "MmSetAddressProtect",
    "MmUnmapIoSpace",
    "NtAllocateVirtualMemory",
    "NtClearEvent",
    "NtClose",
    "NtCreateEvent",
    "NtCreateFile",
    "NtCreateMutant",
    "NtCreateSemaphore",
    "NtDeleteFile",
    "NtDeviceIoControlFile",
    "NtFlushBuffersFile",
    "NtFreeVirtualMemory",
    "NtOpenFile",
    "NtOpenSymbolicLinkObject",
    "NtQueryDirectoryFile",
    "NtQueryFullAttributesFile",
    "NtQueryInformationFile",
    "NtQuerySymbolicLinkObject",
    "NtQueryVirtualMemory",
    "NtQueryVolumeInformationFile",
    "NtReadFile",
    "NtReleaseMutant",
    "NtReleaseSemaphore",
    "NtResumeThread",
    "NtSetEvent",
    "NtSetInformationFile",
    "NtSetSystemTime",
    "NtSuspendThread",
    "NtWaitForMultipleObjectsEx",
    "NtWaitForSingleObject",
    "NtWaitForSingleObjectEx",
    "NtWriteFile",
    "NtYieldExecution",
    "ObReferenceObjectByHandle",
    "ObfDereferenceObject",
    "PhyGetLinkState",
    "PhyInitialize",
    "PsCreateSystemThreadEx",
    "PsTerminateSystemThread",
    "RtlAnsiStringToUnicodeString",
    "RtlCompareMemoryUlong",
    "RtlEnterCriticalSection",
    "RtlEqualString",
    "RtlFreeAnsiString",
    "RtlFreeUnicodeString",
    "RtlInitAnsiString",
    "RtlInitializeCriticalSection",
    "RtlLeaveCriticalSection",
    "RtlNtStatusToDosError",
    "RtlTimeFieldsToTime",
    "RtlTimeToTimeFields",
    "RtlTryEnterCriticalSection",
    "RtlUnicodeStringToAnsiString",
    "RtlUpcaseUnicodeChar",
    "XcBlockCryptCBC",
    "XcDESKeyParity",
    "XcHMAC",
    "XcKeyTable",
    "XcModExp",
    "XcRC4Crypt",
    "XcRC4Key",
    "XcSHAFinal",
    "XcSHAInit",
    "XcSHAUpdate",
    "XcVerifyPKCS1Signature",
    "XeLoadSection",
    "XeUnloadSection",
];

/// Whether the kernel layer implements the function with this ordinal.
pub fn is_implemented(ordinal: u32) -> bool {
    exports::by_ordinal(ordinal).is_some_and(|e| IMPLEMENTED.contains(&e.name))
}

/// Why the game left the kernel for good (`HalReturnToFirmware`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaltReason {
    Halt,
    Reboot,
    QuickReboot,
    KdReboot,
    FatalError,
    Unknown(u32),
}

/// An interrupt service routine a game registered with `KeInitializeInterrupt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interrupt {
    /// The game's `KINTERRUPT` object (its identity for connect/disconnect).
    pub object: u32,
    /// The function to call: `BOOLEAN routine(PKINTERRUPT, PVOID context)`.
    pub routine: u32,
    pub context: u32,
    pub vector: u32,
    pub connected: bool,
}

/// What a kernel call produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A 32-bit result for EAX (a status, a pointer, or nothing).
    Return(u32),
    /// A 64-bit result for EDX:EAX.
    Return64(u64),
    /// The calling thread can't continue yet; see [`crate::waits`]. The
    /// runner (or `SharedKernel`) blocks it, then finishes the call.
    Wait(crate::waits::WaitSpec),
    /// The calling thread ended itself (`PsTerminateSystemThread`).
    ThreadExit(u32),
    /// The kernel needs the game's own function run on the calling thread, and its
    /// return value handed back as the call's result (`KeSynchronizeExecution` runs a
    /// routine "with the interrupt held"). `args` are the routine's stdcall arguments.
    CallGuest { routine: u32, args: Vec<u32> },
    /// The game asked to stop or restart the machine.
    Halt(HaltReason),
    /// A function we have not written yet, named.
    Unimplemented(&'static str),
    /// No export has this ordinal.
    UnknownOrdinal(u32),
    /// The game passed a pointer outside its memory where there is no status
    /// to return it in.
    BadAddress,
}

/// What a handle refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object {
    Event { signaled: bool, synchronization: bool },
    /// An open file or directory; see [`crate::files`].
    File(crate::files::OpenFile),
    /// A symbolic link the game opened, remembered by what it points at.
    SymbolicLink { target: String },
    /// A thread, by the id the kernel gave it; see [`crate::threads`].
    Thread { id: u32 },
    /// A counting semaphore.
    Semaphore { count: i32, max: i32 },
    /// A mutex ("mutant"): which thread owns it (0 = free) and how many times it has taken it.
    Mutant { owner: u32, depth: u32 },
}

/// Time source; tests can pin it.
#[derive(Debug, Clone)]
struct Clock {
    start: Instant,
    fixed: Option<Duration>,
    /// Pins the wall-clock time too (100 ns units since 1601), for tests.
    fixed_wall: Option<u64>,
}

impl Clock {
    fn elapsed(&self) -> Duration {
        self.fixed.unwrap_or_else(|| self.start.elapsed())
    }
}

/// The kernel's state.
#[derive(Debug)]
pub struct Kernel {
    /// Memory for `ExAllocatePool*`.
    pub pool: GuestHeap,
    /// Page-aligned memory for `MmAllocateContiguousMemory`.
    pub contiguous: GuestHeap,
    pub handles: HandleTable<Object>,
    /// The game's file system: drive letters to folders on this PC, with writes
    /// going to an overlay. Empty until the runner mounts the game.
    pub vfs: Vfs,
    /// Symbolic links and devices: how `\??\D:\x` becomes `D:\x`.
    pub namespace: Namespace,
    /// Pages for `NtAllocateVirtualMemory`; empty until the runner calls
    /// [`Kernel::set_virtual_range`].
    pub virtual_memory: GuestHeap,
    /// Text the game sent to `DbgPrint` (the format string only; variable
    /// arguments are not formatted).
    pub debug_output: Vec<String>,
    /// Which game thread is making the current call (set by the runner).
    pub current_thread: u32,
    pub(crate) next_thread_id: u32,
    pub(crate) irql: u32,
    /// The display mode the game set, once it has.
    pub display: Option<crate::hardware::DisplayMode>,
    /// Where the GPU's instance memory was put, once claimed.
    pub gpu_instance_memory: u32,
    /// Interrupt service routines the game has registered (and whether each is connected).
    pub interrupts: Vec<Interrupt>,
    /// Running SHA-1 computations, by the address of the caller's context buffer.
    pub(crate) sha: std::collections::HashMap<u32, crate::crypto::Sha1>,
    /// Our best guess at the graphics library's command buffer: the first 512 KB
    /// contiguous block it asked for. (A stand-in until the chip finds it the
    /// way hardware does, through a DMA object.)
    pub pushbuffer_guess: u32,
    pub(crate) timers: std::collections::HashMap<u32, crate::dispatch::ArmedTimer>,
    pub(crate) threads: std::collections::HashMap<u32, crate::threads::ThreadState>,
    pub(crate) thread_events: Vec<crate::threads::ThreadEvent>,
    clock: Clock,
}

impl Kernel {
    pub fn new(pool: (u32, u32), contiguous: (u32, u32)) -> Self {
        Self {
            pool: GuestHeap::new(pool.0, pool.1),
            contiguous: GuestHeap::new(contiguous.0, contiguous.1),
            handles: HandleTable::new(),
            vfs: Vfs::new(),
            namespace: Namespace::new(),
            virtual_memory: GuestHeap::new(0, 0),
            debug_output: Vec::new(),
            current_thread: 1,
            next_thread_id: 2, // 1 is the main thread
            irql: 0,
            display: None,
            gpu_instance_memory: 0,
            interrupts: Vec::new(),
            sha: std::collections::HashMap::new(),
            pushbuffer_guess: 0,
            timers: std::collections::HashMap::new(),
            threads: std::collections::HashMap::new(),
            thread_events: Vec::new(),
            clock: Clock { start: Instant::now(), fixed: None, fixed_wall: None },
        }
    }

    /// Pins the time the game sees (for tests); `None` goes back to real time.
    pub fn set_fixed_time(&mut self, elapsed: Option<Duration>) {
        self.clock.fixed = elapsed;
    }

    /// Pins the wall-clock time the game sees (100 ns units since 1601-01-01,
    /// the NT epoch) for tests; `None` goes back to the real clock.
    pub fn set_fixed_system_time(&mut self, ticks: Option<u64>) {
        self.clock.fixed_wall = ticks;
    }

    /// The NT system time: 100 ns ticks since 1601, which is 369 years before
    /// the Unix epoch everything else counts from. Gotcha worth the comment:
    /// 11644473600 seconds is that gap.
    /// 100 ns ticks since the box "booted".
    pub(crate) fn interrupt_time(&self) -> u64 {
        (self.clock.elapsed().as_nanos() / 100) as u64
    }

    pub(crate) fn system_time(&self) -> u64 {
        const UNIX_TO_NT_100NS: u64 = 11_644_473_600 * 10_000_000;
        self.clock.fixed_wall.unwrap_or_else(|| {
            let since_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            UNIX_TO_NT_100NS + (since_unix.as_nanos() / 100) as u64
        })
    }

    /// Runs the kernel function with this ordinal.
    pub fn call(&mut self, mem: &mut dyn GuestMemory, ordinal: u32, args: &[u32]) -> Outcome {
        let Some(export) = exports::by_ordinal(ordinal) else { return Outcome::UnknownOrdinal(ordinal) };
        if matches!(export.abi, Abi::Data) || !IMPLEMENTED.contains(&export.name) {
            return Outcome::Unimplemented(export.name);
        }
        self.expire_timers(mem);
        let a = |i: usize| args.get(i).copied().unwrap_or(0);
        match export.name {
            "ExAllocatePool" => Outcome::Return(self.pool.alloc(a(0), 16).unwrap_or(0)),
            "ExAllocatePoolWithTag" => Outcome::Return(self.pool.alloc(a(0), 16).unwrap_or(0)),
            "ExFreePool" => {
                self.pool.free(a(0));
                Outcome::Return(0)
            }
            "ExQueryPoolBlockSize" => Outcome::Return(self.pool.size_of(a(0)).unwrap_or(0)),
            "MmAllocateContiguousMemory" => Outcome::Return(self.contiguous.alloc(a(0), 4096).unwrap_or(0)),
            "MmFreeContiguousMemory" => {
                self.contiguous.free(a(0));
                Outcome::Return(0)
            }
            "RtlInitAnsiString" => self.rtl_init_ansi_string(mem, a(0), a(1)),
            "KeQueryPerformanceFrequency" => Outcome::Return64(PERF_FREQUENCY),
            "KeQueryPerformanceCounter" => {
                let ticks = self.clock.elapsed().as_nanos() * u128::from(PERF_FREQUENCY) / 1_000_000_000;
                Outcome::Return64(ticks as u64)
            }
            "NtCreateEvent" => self.nt_create_event(mem, a(0), a(2), a(3)),
            "NtSetEvent" => self.nt_set_event(mem, a(0), a(1), true),
            "NtClearEvent" => self.nt_set_event(mem, a(0), 0, false),
            // Files. NtCreateFile's arguments are: handle out, access, object
            // attributes, status block, allocation size, file attributes, share
            // mode, disposition, options; hence a(7) and a(8) below.
            // Time. The interrupt time is how long the box has been "on", in the
            // same 100 ns units as the system time.
            "KeQueryInterruptTime" => Outcome::Return64((self.clock.elapsed().as_nanos() / 100) as u64),
            "KeQuerySystemTime" => {
                let now = self.system_time();
                if mem.write_u64(a(0), now) {
                    Outcome::Return(0)
                } else {
                    Outcome::BadAddress
                }
            }
            // Virtual memory, strings and memory helpers live in their own files.
            "NtAllocateVirtualMemory" => Outcome::Return(self.nt_allocate_virtual_memory(mem, a(0), a(2), a(3))),
            "NtFreeVirtualMemory" => Outcome::Return(self.nt_free_virtual_memory(mem, a(0), a(1), a(2))),
            "NtQueryVirtualMemory" => Outcome::Return(self.nt_query_virtual_memory(mem, a(0), a(1))),
            "RtlEqualString" => Outcome::Return(self.rtl_equal_string(mem, a(0), a(1), a(2))),
            "RtlCompareMemoryUlong" => Outcome::Return(self.rtl_compare_memory_ulong(mem, a(0), a(1), a(2))),
            "RtlAnsiStringToUnicodeString" => Outcome::Return(self.rtl_ansi_to_unicode(mem, a(0), a(1), a(2))),
            "RtlUnicodeStringToAnsiString" => Outcome::Return(self.rtl_unicode_to_ansi(mem, a(0), a(1), a(2))),
            "RtlFreeAnsiString" | "RtlFreeUnicodeString" => {
                self.rtl_free_string(mem, a(0));
                Outcome::Return(0)
            }
            "NtCreateFile" => Outcome::Return(self.nt_create_file(mem, a(0), a(1), a(2), a(3), a(7), a(8))),
            // NtOpenFile is NtCreateFile that only ever opens (disposition 1).
            "NtOpenFile" => Outcome::Return(self.nt_create_file(mem, a(0), a(1), a(2), a(3), 1, a(5))),
            "NtReadFile" => Outcome::Return(self.nt_read_file(mem, a(0), a(4), a(5), a(6), a(7))),
            "NtWriteFile" => Outcome::Return(self.nt_write_file(mem, a(0), a(4), a(5), a(6), a(7))),
            "NtDeviceIoControlFile" => Outcome::Return(self.nt_device_io_control_file(mem, a(0), a(4), a(5), a(8), a(9))),
            "NtFlushBuffersFile" => Outcome::Return(self.nt_flush_buffers_file(mem, a(0), a(1))),
            "NtQueryVolumeInformationFile" => Outcome::Return(self.nt_query_volume_information_file(mem, a(0), a(1), a(2), a(3), a(4))),
            "NtQueryInformationFile" => Outcome::Return(self.nt_query_information_file(mem, a(0), a(1), a(2), a(3), a(4))),
            "NtSetInformationFile" => Outcome::Return(self.nt_set_information_file(mem, a(0), a(1), a(2), a(3), a(4))),
            "NtQueryFullAttributesFile" => Outcome::Return(self.nt_query_full_attributes_file(mem, a(0), a(1))),
            "IoCreateSymbolicLink" => Outcome::Return(self.io_create_symbolic_link(mem, a(0), a(1))),
            "NtOpenSymbolicLinkObject" => Outcome::Return(self.nt_open_symbolic_link_object(mem, a(0), a(1))),
            "NtQuerySymbolicLinkObject" => Outcome::Return(self.nt_query_symbolic_link_object(mem, a(0), a(1), a(2))),
            "NtClose" => Outcome::Return(match self.handles.close(a(0)) {
                Ok(_) => STATUS_SUCCESS,
                Err(_) => STATUS_INVALID_HANDLE,
            }),
            // Threads, waits and critical sections: see threads.rs and waits.rs.
            "NtWaitForSingleObject" => self.nt_wait_single(mem, a(0), a(2)),
            "NtWaitForSingleObjectEx" => self.nt_wait_single(mem, a(0), a(3)),
            "NtWaitForMultipleObjectsEx" => self.nt_wait_multiple(mem, a(0), a(1), a(2), a(5)),
            "KeDelayExecutionThread" => self.ke_delay_execution(mem, a(2)),
            "NtYieldExecution" => Outcome::Return(0),
            "PsCreateSystemThreadEx" => Outcome::Return(self.ps_create_system_thread(mem, a(0), a(4), a(5), a(6), a(3), a(7), a(9))),
            "PsTerminateSystemThread" => self.ps_terminate_system_thread(a(0)),
            "NtSuspendThread" => Outcome::Return(self.nt_suspend_resume(mem, a(0), a(1), false)),
            "NtResumeThread" => Outcome::Return(self.nt_suspend_resume(mem, a(0), a(1), true)),
            "RtlInitializeCriticalSection" => self.rtl_initialize_critical_section(mem, a(0)),
            "RtlEnterCriticalSection" => self.rtl_enter_critical_section(mem, a(0)),
            "RtlTryEnterCriticalSection" => self.rtl_try_enter_critical_section(mem, a(0)),
            "RtlLeaveCriticalSection" => self.rtl_leave_critical_section(mem, a(0)),
            "AvSetDisplayMode" => self.av_set_display_mode(a(2), a(3), a(4), a(5)),
            "AvGetSavedDataAddress" => Outcome::Return(0),
            "AvSetSavedDataAddress" | "AvSendTVEncoderOption" | "HalInitiateShutdown" | "HalRegisterShutdownNotification" => Outcome::Return(0),
            "HalReadWritePCISpace" => self.hal_read_write_pci_space(mem, a(3), a(4), a(5)),
            "ExReadWriteRefurbInfo" => self.ex_refurb_info(mem, a(0), a(1), a(2)),
            "ExInitializeReadWriteLock" | "ExAcquireReadWriteLockExclusive" | "ExAcquireReadWriteLockShared" | "ExReleaseReadWriteLock" => Outcome::Return(0), // single-threaded callers so far: locks always succeed
            "HalReadSMCTrayState" => self.hal_read_smc_tray_state(mem, a(0), a(1)),
            "HalReadSMBusValue" => self.hal_read_smbus_value(mem, a(0), a(1), a(3)),
            "HalWriteSMBusValue" | "HalEnableSecureTrayEject" | "ExSaveNonVolatileSetting" | "FscSetCacheSize" | "NtSetSystemTime" | "IoDismountVolumeByName" | "MmFreeSystemMemory" | "MmDeleteKernelStack" => Outcome::Return(0),
            "IoDeleteSymbolicLink" => self.io_delete_symbolic_link(mem, a(0)),
            "NtCreateSemaphore" => Outcome::Return(self.nt_create_semaphore(mem, a(0), a(2), a(3))),
            "NtReleaseSemaphore" => Outcome::Return(self.nt_release_semaphore(mem, a(0), a(1), a(2))),
            "NtCreateMutant" => Outcome::Return(self.nt_create_mutant(mem, a(0), a(2))),
            "NtReleaseMutant" => Outcome::Return(self.nt_release_mutant(mem, a(0), a(1))),
            "NtQueryDirectoryFile" => Outcome::Return(self.nt_query_directory_file(mem, a(0), a(4), a(5), a(6), a(8), a(9))),
            "IoCreateDevice" => self.io_create_device(mem, a(0), a(1), a(5)),
            "MmQueryStatistics" => self.mm_query_statistics(mem, a(0)),
            "MmSetAddressProtect" | "HalIsResetOrShutdownPending" | "NtDeleteFile" => Outcome::Return(0),
            "MmQueryAddressProtect" => Outcome::Return(4), // PAGE_READWRITE
            "RtlUpcaseUnicodeChar" => Outcome::Return(char::from_u32(a(0) & 0xFFFF).and_then(|c| c.to_uppercase().next()).map_or(a(0), |c| c as u32 & 0xFFFF)),
            "KeSetTimerEx" => self.ke_set_timer_ex(mem, a(0), (u64::from(a(2)) << 32 | u64::from(a(1))) as i64, a(3), a(4)),
            "KeWaitForMultipleObjects" => self.ke_wait_multiple(mem, a(0), a(1), a(2), a(6)),
            // The network PHY: initialises fine, but no cable is plugged in (link state 0).
            "PhyInitialize" | "PhyGetLinkState" => Outcome::Return(0),
            "XcKeyTable" => self.xc_key_table(mem, a(0), a(1), a(2)),
            "XcBlockCryptCBC" => self.xc_block_crypt_cbc(mem, &a),
            "XcDESKeyParity" => self.xc_des_key_parity(mem, a(0), a(1)),
            "XcModExp" => self.xc_mod_exp(mem, &a),
            // Signatures are not enforced here: running the user's own files is the point, so a check
            // that would fail on re-signed or modified content says "valid".
            "XcVerifyPKCS1Signature" => Outcome::Return(1),
            // Sections are all loaded up front, so "loading" one has nothing to do.
            "XeLoadSection" | "XeUnloadSection" => Outcome::Return(0),
            "KeQueryBasePriorityThread" => Outcome::Return(0),
            "MmAllocateSystemMemory" => self.mm_allocate_system_memory(a(0)),
            "MmCreateKernelStack" => self.mm_create_kernel_stack(a(0)),
            "MmMapIoSpace" => Outcome::Return(a(0)), // device addresses are used as they are (accesses are trapped)
            "MmUnmapIoSpace" => Outcome::Return(0),
            "RtlTimeToTimeFields" => self.rtl_time_to_time_fields(mem, a(0), a(1)),
            "RtlTimeFieldsToTime" => self.rtl_time_fields_to_time(mem, a(0), a(1)),
            "XcSHAInit" => self.xc_sha_init(a(0)),
            "XcSHAUpdate" => self.xc_sha_update(mem, a(0), a(1), a(2)),
            "XcSHAFinal" => self.xc_sha_final(mem, a(0), a(1)),
            "XcHMAC" => self.xc_hmac(mem, &a),
            "XcRC4Key" => self.xc_rc4_key(mem, a(0), a(1), a(2)),
            "XcRC4Crypt" => self.xc_rc4_crypt(mem, a(0), a(1), a(2)),
            "HalGetInterruptVector" => self.hal_get_interrupt_vector(mem, a(0), a(1)),
            "KeInitializeInterrupt" => {
                // (interrupt object, service routine, context, vector, irql, mode, share)
                self.interrupts.push(Interrupt { object: a(0), routine: a(1), context: a(2), vector: a(3), connected: false });
                Outcome::Return(0)
            }
            "KeConnectInterrupt" => {
                let found = self.interrupts.iter_mut().find(|i| i.object == a(0));
                Outcome::Return(match found {
                    Some(i) => {
                        i.connected = true;
                        1
                    }
                    None => 0,
                })
            }
            "KeDisconnectInterrupt" => {
                let found = self.interrupts.iter_mut().find(|i| i.object == a(0));
                Outcome::Return(match found {
                    Some(i) => u32::from(std::mem::replace(&mut i.connected, false)),
                    None => 0,
                })
            }
            // KeSynchronizeExecution(interrupt, routine, context): runs the routine as if
            // the interrupt were masked. Nothing else of ours runs concurrently with the
            // game's handler in a way the routine could race with, so just run it.
            "KeSynchronizeExecution" => Outcome::CallGuest { routine: a(1), args: vec![a(2)] },
            "KeInsertQueueDpc" => self.ke_insert_queue_dpc(mem, a(0)),
            "KeRemoveQueueDpc" => Outcome::Return(0),
            "KeBugCheck" => self.ke_bug_check(),
            "ExQueryNonVolatileSetting" => self.ex_query_nonvolatile_setting(),
            "MmAllocateContiguousMemoryEx" => self.mm_allocate_contiguous_ex(a(0), a(3)),
            "MmClaimGpuInstanceMemory" => self.mm_claim_gpu_instance_memory(mem, a(0), a(1)),
            "MmGetPhysicalAddress" => Outcome::Return(if a(0) >= 0x8000_0000 { a(0) & 0x03FF_FFFF } else { a(0) }), // the 64 MB RAM window sits at 0x80000000; elsewhere assumed identity
            "MmLockUnlockBufferPages" | "MmLockUnlockPhysicalPage" | "MmPersistContiguousMemory" => Outcome::Return(0),
            "MmQueryAllocationSize" => Outcome::Return(self.contiguous.size_of(a(0)).unwrap_or(0)),
            "ObReferenceObjectByHandle" => self.ob_reference_by_handle(mem, a(0), a(2)),
            "ObfDereferenceObject" => Outcome::Return(0),
            "KeInitializeEvent" => self.ke_initialize_event(mem, a(0), a(1), a(2)),
            "KeSetEvent" => self.ke_set_event(mem, a(0)),
            "KeWaitForSingleObject" => self.ke_wait_single(mem, a(0), a(4)),
            "KeInitializeDpc" => self.ke_initialize_dpc(mem, a(0), a(1), a(2)),
            "KeInitializeTimerEx" => self.ke_initialize_timer(mem, a(0), a(1)),
            "KeSetTimer" => self.ke_set_timer(mem, a(0), (u64::from(a(2)) << 32 | u64::from(a(1))) as i64, a(3)),
            "KeCancelTimer" => self.ke_cancel_timer(a(0)),
            "KeRaiseIrqlToDpcLevel" => self.kf_raise_irql(2),
            "KfRaiseIrql" => self.kf_raise_irql(a(0)),
            "KfLowerIrql" => self.kf_lower_irql(a(0)),
            "KeSaveFloatingPointState" | "KeRestoreFloatingPointState" => self.ke_float_state(),
            "KeSetBasePriorityThread" => self.ke_set_base_priority(),
            "KeStallExecutionProcessor" => self.ke_stall(a(0)),
            "RtlNtStatusToDosError" => self.rtl_nt_status_to_dos_error(a(0)),
            "HalReturnToFirmware" => Outcome::Halt(match a(0) {
                0 => HaltReason::Halt,
                1 => HaltReason::Reboot,
                2 => HaltReason::QuickReboot,
                3 => HaltReason::KdReboot,
                4 => HaltReason::FatalError,
                other => HaltReason::Unknown(other),
            }),
            "DbgPrint" => {
                let text = mem
                    .read_cstr(a(0), 1024)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_else(|| "<unreadable format string>".to_string());
                // Easter egg: an old adventure-game habit. Print "xyzzy" and the
                // kernel answers the way the cave always did. Harmless, and it only
                // ever adds a line to the debug log.
                let magic = text == "xyzzy";
                self.debug_output.push(text);
                if magic {
                    self.debug_output.push("Nothing happens.".to_string());
                }
                Outcome::Return(0)
            }
            _ => Outcome::Unimplemented(export.name),
        }
    }

    /// `RtlInitAnsiString(dest, src)`: points `dest` (an `ANSI_STRING`:
    /// `u16` length, `u16` maximum length, `u32` buffer) at `src` without
    /// copying. A null `src` gives an empty string. NT's rule, which the
    /// Xbox kernel follows.
    fn rtl_init_ansi_string(&mut self, mem: &mut dyn GuestMemory, dest: u32, src: u32) -> Outcome {
        let (length, maximum) = if src == 0 {
            (0u16, 0u16)
        } else {
            let Some(text) = mem.read_cstr(src, 0xFFFE) else { return Outcome::BadAddress };
            (text.len() as u16, (text.len() + 1) as u16)
        };
        let ok = mem.write_u16(dest, length) && mem.write_u16(dest + 2, maximum) && mem.write_u32(dest + 4, src);
        if ok {
            Outcome::Return(0)
        } else {
            Outcome::BadAddress
        }
    }

    /// `NtCreateEvent(&handle, attributes, type, initial_state)`. The type
    /// is `NotificationEvent` (0) or `SynchronizationEvent` (1).
    fn nt_create_event(&mut self, mem: &mut dyn GuestMemory, handle_out: u32, event_type: u32, initial: u32) -> Outcome {
        if handle_out == 0 || event_type > 1 {
            return Outcome::Return(STATUS_INVALID_PARAMETER);
        }
        let object = Object::Event { signaled: initial & 0xFF != 0, synchronization: event_type == 1 };
        let Ok(handle) = self.handles.insert(object) else { return Outcome::Return(STATUS_NO_MEMORY) };
        if !mem.write_u32(handle_out, handle) {
            let _ = self.handles.close(handle);
            return Outcome::Return(STATUS_INVALID_PARAMETER);
        }
        Outcome::Return(STATUS_SUCCESS)
    }

    /// `NtSetEvent` (`signal` true) and `NtClearEvent` (false). `previous` is
    /// where `NtSetEvent` reports the earlier state (0 = don't).
    fn nt_set_event(&mut self, mem: &mut dyn GuestMemory, handle: Handle, previous: u32, signal: bool) -> Outcome {
        let Ok(Object::Event { signaled, .. }) = self.handles.get_mut(handle) else {
            return Outcome::Return(STATUS_INVALID_HANDLE);
        };
        let was = std::mem::replace(signaled, signal);
        if previous != 0 && !mem.write_u32(previous, u32::from(was)) {
            return Outcome::Return(STATUS_INVALID_PARAMETER);
        }
        Outcome::Return(STATUS_SUCCESS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FlatMemory;

    fn ord(name: &str) -> u32 {
        u32::from(exports::by_name(name).unwrap().ordinal)
    }

    /// 1 MiB of memory at 0x10000 with a pool and contiguous region inside.
    fn setup() -> (Kernel, FlatMemory) {
        (Kernel::new((0x20000, 0x40000), (0x40000, 0x80000)), FlatMemory::new(0x10000, 0x100000))
    }

    #[test]
    fn every_implemented_name_is_a_real_function_the_dispatcher_handles() {
        let (mut kernel, mut mem) = setup();
        for name in IMPLEMENTED {
            let export = exports::by_name(name).unwrap_or_else(|| panic!("{name} is not an export"));
            assert!(!matches!(export.abi, Abi::Data), "{name} is data");
            assert!(is_implemented(u32::from(export.ordinal)));
            let outcome = kernel.call(&mut mem, u32::from(export.ordinal), &[]);
            assert!(!matches!(outcome, Outcome::Unimplemented(_)), "{name} is listed but not handled");
        }
        let mut sorted = IMPLEMENTED.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, IMPLEMENTED, "kept in order, so the list is easy to scan");
    }

    #[test]
    fn unknown_data_and_unwritten_functions_are_reported_by_name() {
        let (mut kernel, mut mem) = setup();
        assert_eq!(kernel.call(&mut mem, 9999, &[]), Outcome::UnknownOrdinal(9999));
        assert_eq!(kernel.call(&mut mem, ord("ExEventObjectType"), &[]), Outcome::Unimplemented("ExEventObjectType"));
        assert_eq!(kernel.call(&mut mem, ord("NtFsControlFile"), &[]), Outcome::Unimplemented("NtFsControlFile"));
        assert!(!is_implemented(ord("NtFsControlFile")));
    }

    #[test]
    fn pool_memory_is_allocated_queried_and_freed() {
        let (mut kernel, mut mem) = setup();
        let Outcome::Return(a) = kernel.call(&mut mem, ord("ExAllocatePool"), &[100]) else { panic!() };
        let Outcome::Return(b) = kernel.call(&mut mem, ord("ExAllocatePoolWithTag"), &[40, 0x6574_6554]) else { panic!() };
        assert!(a >= 0x20000 && b > a && b < 0x40000);
        assert_eq!(kernel.call(&mut mem, ord("ExQueryPoolBlockSize"), &[a]), Outcome::Return(112));
        kernel.call(&mut mem, ord("ExFreePool"), &[a]);
        assert_eq!(kernel.call(&mut mem, ord("ExQueryPoolBlockSize"), &[a]), Outcome::Return(0), "freed");
        assert_eq!(kernel.call(&mut mem, ord("ExAllocatePool"), &[0x1000_0000]), Outcome::Return(0), "too big gives null");
    }

    #[test]
    fn contiguous_memory_is_page_aligned_and_freeable() {
        let (mut kernel, mut mem) = setup();
        let Outcome::Return(p) = kernel.call(&mut mem, ord("MmAllocateContiguousMemory"), &[5000]) else { panic!() };
        assert_eq!(p % 4096, 0);
        assert!(p >= 0x40000);
        assert_eq!(kernel.contiguous.size_of(p), Some(8192));
        kernel.call(&mut mem, ord("MmFreeContiguousMemory"), &[p]);
        assert_eq!(kernel.contiguous.allocated_blocks(), 0);
    }

    #[test]
    fn rtl_init_ansi_string_points_at_the_source_without_copying() {
        let (mut kernel, mut mem) = setup();
        mem.write(0x30000, b"D:\\default.xbe\0").then_some(()).unwrap();
        assert_eq!(kernel.call(&mut mem, ord("RtlInitAnsiString"), &[0x31000, 0x30000]), Outcome::Return(0));
        assert_eq!(mem.read_u16(0x31000), Some(14));
        assert_eq!(mem.read_u16(0x31002), Some(15));
        assert_eq!(mem.read_u32(0x31004), Some(0x30000));
        // A null source gives an empty string.
        kernel.call(&mut mem, ord("RtlInitAnsiString"), &[0x31010, 0]);
        assert_eq!((mem.read_u16(0x31010), mem.read_u16(0x31012), mem.read_u32(0x31014)), (Some(0), Some(0), Some(0)));
        // Bad pointers are reported, not panicked on.
        assert_eq!(kernel.call(&mut mem, ord("RtlInitAnsiString"), &[0x31000, 0xFFFF_0000]), Outcome::BadAddress);
        assert_eq!(kernel.call(&mut mem, ord("RtlInitAnsiString"), &[0xFFFF_0000, 0x30000]), Outcome::BadAddress);
    }

    #[test]
    fn the_performance_counter_follows_the_clock() {
        let (mut kernel, mut mem) = setup();
        assert_eq!(kernel.call(&mut mem, ord("KeQueryPerformanceFrequency"), &[]), Outcome::Return64(PERF_FREQUENCY));
        kernel.set_fixed_time(Some(Duration::from_secs(2)));
        assert_eq!(kernel.call(&mut mem, ord("KeQueryPerformanceCounter"), &[]), Outcome::Return64(2 * PERF_FREQUENCY));
        kernel.set_fixed_time(Some(Duration::from_millis(500)));
        assert_eq!(kernel.call(&mut mem, ord("KeQueryPerformanceCounter"), &[]), Outcome::Return64(PERF_FREQUENCY / 2));
        kernel.set_fixed_time(None);
        let Outcome::Return64(a) = kernel.call(&mut mem, ord("KeQueryPerformanceCounter"), &[]) else { panic!() };
        let Outcome::Return64(b) = kernel.call(&mut mem, ord("KeQueryPerformanceCounter"), &[]) else { panic!() };
        assert!(b >= a, "real time never goes backwards");
    }

    #[test]
    fn events_are_created_set_cleared_and_closed() {
        let (mut kernel, mut mem) = setup();
        let create = |kernel: &mut Kernel, mem: &mut FlatMemory, ty, initial| kernel.call(mem, ord("NtCreateEvent"), &[0x30100, 0, ty, initial]);
        assert_eq!(create(&mut kernel, &mut mem, 0, 0), Outcome::Return(STATUS_SUCCESS));
        let handle = mem.read_u32(0x30100).unwrap();
        assert!(handle != 0 && handle % 4 == 0);

        assert_eq!(kernel.call(&mut mem, ord("NtSetEvent"), &[handle, 0x30200]), Outcome::Return(STATUS_SUCCESS));
        assert_eq!(mem.read_u32(0x30200), Some(0), "it was clear before");
        assert_eq!(kernel.call(&mut mem, ord("NtSetEvent"), &[handle, 0x30200]), Outcome::Return(STATUS_SUCCESS));
        assert_eq!(mem.read_u32(0x30200), Some(1), "and set the second time");
        assert_eq!(kernel.call(&mut mem, ord("NtClearEvent"), &[handle]), Outcome::Return(STATUS_SUCCESS));
        assert!(matches!(kernel.handles.get(handle), Ok(Object::Event { signaled: false, synchronization: false })));

        assert_eq!(kernel.call(&mut mem, ord("NtClose"), &[handle]), Outcome::Return(STATUS_SUCCESS));
        assert_eq!(kernel.call(&mut mem, ord("NtClose"), &[handle]), Outcome::Return(STATUS_INVALID_HANDLE), "closed twice");
        assert_eq!(kernel.call(&mut mem, ord("NtSetEvent"), &[handle, 0]), Outcome::Return(STATUS_INVALID_HANDLE));
    }

    #[test]
    fn bad_event_arguments_are_statuses_and_leak_no_handle() {
        let (mut kernel, mut mem) = setup();
        assert_eq!(kernel.call(&mut mem, ord("NtCreateEvent"), &[0x30100, 0, 2, 0]), Outcome::Return(STATUS_INVALID_PARAMETER), "bad type");
        assert_eq!(kernel.call(&mut mem, ord("NtCreateEvent"), &[0, 0, 0, 0]), Outcome::Return(STATUS_INVALID_PARAMETER), "null out pointer");
        assert_eq!(kernel.call(&mut mem, ord("NtCreateEvent"), &[0xFFFF_0000, 0, 0, 0]), Outcome::Return(STATUS_INVALID_PARAMETER), "bad pointer");
        assert!(kernel.handles.is_empty(), "no handle was left behind");
        kernel.call(&mut mem, ord("NtCreateEvent"), &[0x30100, 0, 1, 1]);
        let handle = mem.read_u32(0x30100).unwrap();
        assert!(matches!(kernel.handles.get(handle), Ok(Object::Event { signaled: true, synchronization: true })));
    }

    #[test]
    fn the_clock_reports_nt_system_time_and_time_since_boot() {
        let (mut kernel, mut mem) = setup();
        // 2001-11-15 00:00:00 UTC, the Xbox launch day, in 100 ns ticks since 1601.
        let launch = (11_644_473_600u64 + 1_005_782_400) * 10_000_000;
        kernel.set_fixed_system_time(Some(launch));
        assert_eq!(kernel.call(&mut mem, ord("KeQuerySystemTime"), &[0x30000]), Outcome::Return(0));
        assert_eq!(mem.read_u64(0x30000), Some(launch));
        assert_eq!(kernel.call(&mut mem, ord("KeQuerySystemTime"), &[0xFFFF_0000]), Outcome::BadAddress);

        kernel.set_fixed_time(Some(Duration::from_millis(2500)));
        assert_eq!(kernel.call(&mut mem, ord("KeQueryInterruptTime"), &[]), Outcome::Return64(25_000_000), "2.5 s in 100 ns ticks");

        // Real time: after 2020 and before 2100, which catches a wrong epoch.
        kernel.set_fixed_system_time(None);
        kernel.call(&mut mem, ord("KeQuerySystemTime"), &[0x30000]);
        let now = mem.read_u64(0x30000).unwrap();
        let year = |y: u64| (11_644_473_600 + (y - 1970) * 31_556_952) * 10_000_000;
        assert!(now > year(2020) && now < year(2100), "{now}");
    }

    #[test]
    fn the_kernel_has_read_its_adventure_games() {
        let (mut kernel, mut mem) = setup();
        mem.write(0x30000, b"xyzzy\0").then_some(()).unwrap();
        kernel.call(&mut mem, ord("DbgPrint"), &[0x30000]);
        assert_eq!(kernel.debug_output, vec!["xyzzy".to_string(), "Nothing happens.".to_string()]);
    }

    #[test]
    fn returning_to_firmware_halts_and_debug_text_is_kept() {
        let (mut kernel, mut mem) = setup();
        assert_eq!(kernel.call(&mut mem, ord("HalReturnToFirmware"), &[1]), Outcome::Halt(HaltReason::Reboot));
        assert_eq!(kernel.call(&mut mem, ord("HalReturnToFirmware"), &[0]), Outcome::Halt(HaltReason::Halt));
        assert_eq!(kernel.call(&mut mem, ord("HalReturnToFirmware"), &[9]), Outcome::Halt(HaltReason::Unknown(9)));
        mem.write(0x30000, b"loading %d\0").then_some(()).unwrap();
        assert_eq!(kernel.call(&mut mem, ord("DbgPrint"), &[0x30000, 7]), Outcome::Return(0));
        kernel.call(&mut mem, ord("DbgPrint"), &[0xFFFF_0000]);
        assert_eq!(kernel.debug_output, vec!["loading %d".to_string(), "<unreadable format string>".to_string()]);
    }
}
