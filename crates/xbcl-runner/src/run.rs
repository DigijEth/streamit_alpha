//! Loading an XBE and running it.
//!
//! Read top to bottom this is the story of a launch: find the file, lay it
//! in memory, wire its kernel imports to stubs, mount its folder as the D:
//! drive, start the entry point on a thread, then wait to see how it ends.
//!
//! Every game thread is a real host thread. They all reach the kernel layer
//! through [`dispatch`], the one function the stubs call; it works out which
//! guest thread is calling, runs the call through `SharedKernel` (which does
//! any blocking), then deals with what the call asked for: start a thread,
//! stop, and so on.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use xbcl_common::xbe::Xbe;
use xbcl_xbox::exports::{self, Abi};
use xbcl_xbox::kernel::HaltReason;
use xbcl_xbox::shared::SharedKernel;
use xbcl_xbox::threads::{ThreadEvent, ThreadSpec};
use xbcl_xbox::{Kernel, Outcome};

use crate::host::{self, HostMemory};
use crate::mmio::{emulate, emulate_port, Device, Regs};
use crate::stubs;

const MB: usize = 1024 * 1024;
/// Guest threads get 1 MB of stack. (A real Xbox thread gets whatever the
/// game asked for, typically 64 KB, so this is generous.)
const GUEST_STACK: usize = MB;

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stop {
    /// The game asked the "console" to halt or restart.
    Halted(HaltReason),
    /// The game called a kernel function XBCL hasn't written yet.
    Unimplemented(&'static str),
    /// The game passed the kernel a bad pointer where there's no status to answer with.
    BadAddress(&'static str),
    /// The game touched something we can't handle (reserved for the GPU/MMIO work).
    Crashed(String),
}

/// A thread held back until `NtResumeThread`.
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn wait_open(&self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        while !*open {
            open = self.changed.wait(open).unwrap_or_else(|e| e.into_inner());
        }
    }
    fn open(&self) {
        *self.open.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }
}

struct Runtime {
    shared: SharedKernel<HostMemory>,
    gates: Mutex<HashMap<u32, Arc<Gate>>>,
    stop: Mutex<Option<Stop>>,
    stop_changed: Condvar,
    /// The last few kernel calls, for the report: a crash is much easier to
    /// understand with "and right before that it did X".
    recent: Mutex<VecDeque<String>>,
    calls: AtomicU64,
    /// Ids for DPC worker threads (kept far from the game's own thread ids).
    next_dpc_id: AtomicU32,
    /// The game's TLS template: (first byte, one past the last, zero-fill bytes after).
    tls_template: Option<(u32, u32, u32)>,
    /// The graphics chip's register file.
    gpu: Mutex<xbcl_xbox::nv2a::Nv2a>,
    ports: Mutex<xbcl_xbox::ports::Ports>,
    /// The address of the instruction that most recently touched the GPU (to find polling loops).
    last_gpu_eip: AtomicU32,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Set once the run is over and the report is being written: guest threads that
/// fault into the crash handler from then on just stop, so a game spinning on a
/// GPU register can't hog the locks the report needs.
static REPORTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Which guest thread this host thread is (1 = the game's main thread).
    static CURRENT: Cell<u32> = const { Cell::new(1) };
}

fn rt() -> &'static Runtime {
    RUNTIME.get().expect("the runtime is set up before any guest code runs")
}

impl Runtime {
    fn stop(&self, why: Stop) {
        let mut s = self.stop.lock().unwrap_or_else(|e| e.into_inner());
        s.get_or_insert(why); // the first reason is the real one
        self.stop_changed.notify_all();
    }

    /// Does what the kernel queued for the runner since the last call.
    fn pump_events(&self) {
        for event in self.shared.take_thread_events() {
            match event {
                ThreadEvent::Start(spec) => spawn_guest_thread(spec, false),
                ThreadEvent::Resume(id) => {
                    if let Some(g) = self.gates.lock().unwrap_or_else(|e| e.into_inner()).get(&id) {
                        g.open();
                    }
                }
                // Stopping a thread that's already running isn't supported
                // yet; the suspend count is tracked, the thread keeps going.
                ThreadEvent::Suspend(id) => self.note(format!("(thread {id} suspended: not enforced yet)")),
                ThreadEvent::Dpc { routine, dpc, context } => {
                    let id = self.next_dpc_id.fetch_add(1, Ordering::Relaxed);
                    let _ = std::thread::Builder::new().stack_size(GUEST_STACK).spawn(move || {
                        CURRENT.with(|c| c.set(id));
                        let Ok(view) = create_thread_block(0) else { return };
                        install_view(view);
                        // SAFETY: `routine` is the game's own DPC function (a stdcall taking
                        // the DPC, its context and two system arguments).
                        unsafe {
                            let f: extern "stdcall" fn(u32, u32, u32, u32) = std::mem::transmute(routine as usize);
                            to_xbox();
                            f(dpc, context, 0, 0);
                            to_windows();
                        }
                    });
                }
            }
        }
    }

    fn note(&self, line: String) {
        let mut r = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if r.len() == 60 {
            r.pop_front();
        }
        r.push_back(line);
    }
}

/// Starts a guest thread. `is_entry` is the game's main thread, whose entry
/// point takes no arguments.
fn spawn_guest_thread(spec: ThreadSpec, is_entry: bool) {
    let gate = Arc::new(Gate { open: Mutex::new(!spec.suspended), changed: Condvar::new() });
    rt().gates.lock().unwrap_or_else(|e| e.into_inner()).insert(spec.id, Arc::clone(&gate));
    let _ = std::thread::Builder::new().stack_size(GUEST_STACK).spawn(move || {
        CURRENT.with(|c| c.set(spec.id));
        let view = match create_thread_block(spec.tls_size) {
            Ok(view) => view,
            Err(e) => {
                rt().stop(Stop::Crashed(format!("couldn't set up a thread for the game: {e}")));
                return;
            }
        };
        install_view(view);
        gate.wait_open();
        // SAFETY: these are addresses inside the loaded game, called with the
        // conventions the Xbox's own kernel used.
        unsafe {
            to_xbox();
            if is_entry {
                let f: extern "C" fn() = std::mem::transmute(spec.start_routine as usize);
                f();
            } else if spec.system_routine != 0 {
                let f: extern "stdcall" fn(u32, u32) = std::mem::transmute(spec.system_routine as usize);
                f(spec.start_routine, spec.context);
            } else {
                let f: extern "stdcall" fn(u32) = std::mem::transmute(spec.start_routine as usize);
                f(spec.context);
            }
            to_windows();
        }
        if is_entry {
            // On a real console the kernel ends a thread whose function returns
            // (others can carry on, e.g. a title thread this one started).
            rt().note("[t1] the entry point returned: the main thread ends".to_string());
        }
        // The thread's function returned: that's a normal exit.
        let ordinal = exports::by_name("PsTerminateSystemThread").map_or(0, |e| u32::from(e.ordinal));
        rt().shared.call(spec.id, ordinal, &[0]);
        rt().pump_events();
    });
}

/// Where a stdcall'd game thread that ends itself leaves the process: never.
fn park_forever() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

extern "system" {
    fn ExitThread(code: u32) -> !;
}

/// Every kernel stub calls this: `dispatch(ordinal, pointer to arguments)`.
/// The result goes back in EDX:EAX.
extern "C" fn dispatch(ordinal: u32, args: *const u32) -> u64 {
    to_windows(); // Rust runs with Windows' thread block; the game's view comes back on return
    let result = dispatch_inner(ordinal, args);
    to_xbox();
    result
}

fn dispatch_inner(ordinal: u32, args: *const u32) -> u64 {
    let rt = rt();
    let export = exports::by_ordinal(ordinal);
    let count = export.map_or(0, |e| stubs::arg_count(e.abi));
    // SAFETY: the stub built `args` on the stack, with at least this many words.
    let argv: Vec<u32> = (0..count).map(|i| unsafe { args.add(i).read_unaligned() }).collect();
    let id = CURRENT.with(Cell::get);
    let out = rt.shared.call(id, ordinal, &argv);
    rt.pump_events();

    rt.calls.fetch_add(1, Ordering::Relaxed);
    let name = export.map_or("<unknown>", |e| e.name);
    let shown = argv.iter().take(10).map(|a| format!("{a:#x}")).collect::<Vec<_>>().join(", ");
    // For file opens, say which file: it is by far the most useful thing to see.
    let strs = if name == "RtlEqualString" { ansi_at(argv.first().copied().unwrap_or(0)).zip(ansi_at(argv.get(1).copied().unwrap_or(0))).map(|(a, b)| format!("  {a:?} vs {b:?}")) } else { None };
    let io = if name == "NtReadFile" || name == "NtWriteFile" { xbcl_xbox::GuestMemory::read_u64(&HostMemory, argv.get(7).copied().unwrap_or(0)).map(|o| format!("  at offset {o:#x}, {} bytes", argv.get(6).copied().unwrap_or(0))) } else { None };
    let link = if name == "IoCreateSymbolicLink" { ansi_at(argv.first().copied().unwrap_or(0)).zip(ansi_at(argv.get(1).copied().unwrap_or(0))).map(|(a, b)| format!("  {a:?} -> {b:?}")) } else { None };
    let path = if matches!(name, "NtOpenFile" | "NtCreateFile") { object_name(argv.get(2).copied().unwrap_or(0)) } else { None };
    let path = path.map(|p| format!("  path={p:?}")).unwrap_or_default();
    let path = format!("{path}{}{}{}", io.unwrap_or_default(), link.unwrap_or_default(), strs.unwrap_or_default());
    rt.note(format!("[t{id}] {name}({shown}) -> {out:?}{path}"));

    match out {
        Outcome::Return(v) => u64::from(v),
        Outcome::Return64(v) => v,
        Outcome::Wait(_) => unreachable!("SharedKernel finishes every wait"),
        Outcome::ThreadExit(code) => {
            let _ = code;
            // SAFETY: ends only the calling host thread, as the game asked.
            unsafe { ExitThread(code) }
        }
        Outcome::Halt(why) => {
            rt.stop(Stop::Halted(why));
            park_forever()
        }
        Outcome::Unimplemented(name) => {
            rt.stop(Stop::Unimplemented(name));
            park_forever()
        }
        Outcome::UnknownOrdinal(o) => {
            rt.stop(Stop::Crashed(format!("the game called kernel ordinal {o}, which doesn't exist")));
            park_forever()
        }
        Outcome::BadAddress => {
            rt.stop(Stop::BadAddress(name));
            park_forever()
        }
    }
}

/// The text of an `ANSI_STRING` at this address.
fn ansi_at(string: u32) -> Option<String> {
    use xbcl_xbox::GuestMemory;
    let mem = HostMemory;
    let len = mem.read_u16(string)? as usize;
    let buf = mem.read_u32(string.wrapping_add(4))?;
    let mut bytes = vec![0u8; len];
    mem.read(buf, &mut bytes).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// The name inside an `OBJECT_ATTRIBUTES` (root, name pointer, attributes).
fn object_name(attributes: u32) -> Option<String> {
    use xbcl_xbox::GuestMemory;
    let mem = HostMemory;
    let name_ptr = mem.read_u32(attributes.wrapping_add(4))?;
    let len = mem.read_u16(name_ptr)? as usize;
    let buf = mem.read_u32(name_ptr.wrapping_add(4))?;
    let mut bytes = vec![0u8; len];
    mem.read(buf, &mut bytes).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// `path` may be the `.xbe` itself or the folder holding `default.xbe`.
fn find_xbe(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    std::fs::read_dir(path)
        .map_err(|e| format!("can't read {}: {e}", path.display()))?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case("default.xbe"))
        .map(|e| e.path())
        .ok_or_else(|| format!("no default.xbe in {}", path.display()))
}

/// Runs the game for up to `seconds` and reports how it went.
pub fn run_xbe(path: &Path, seconds: u64) -> Result<String, String> {
    let xbe_path = find_xbe(path)?;
    let data = std::fs::read(&xbe_path).map_err(|e| format!("can't read {}: {e}", xbe_path.display()))?;
    let xbe = Xbe::parse(&data).map_err(|e| format!("not a readable XBE: {e}"))?;
    let imports = xbe.kernel_imports(&data).map_err(|e| format!("can't read the kernel imports: {e}"))?;
    let image = xbe.map(&data).map_err(|e| format!("can't lay the XBE out: {e}"))?;
    let game_dir = xbe_path.parent().map(Path::to_path_buf).unwrap_or_default();

    // 1. The image goes at the address it was built for.
    let base = host::alloc(xbe.base_addr, image.len()).ok_or("couldn't reserve the game's own address range in this process")?;
    if base != xbe.base_addr {
        return Err(format!("the game wants {:#x} but Windows gave {base:#x}", xbe.base_addr));
    }
    let mut mem = HostMemory;
    xbcl_xbox::GuestMemory::write(&mut mem, base, &image);

    // 2. Memory the kernel hands out: a pool, contiguous memory (frame
    //    buffers and the like) and general virtual memory.
    let region = |size: usize, what: &str| -> Result<(u32, u32), String> {
        let at = host::alloc(0, size).ok_or_else(|| format!("couldn't allocate memory for {what}"))?;
        Ok((at, at + size as u32))
    };
    let pool = region(8 * MB, "the kernel pool")?;
    // Contiguous memory is the console's physical RAM as the game sees it: 64 MB
    // mapped at 0x80000000 (physical address = virtual address - 0x80000000).
    // Games hand these addresses to the GPU, so they have to be real. The first
    // 64 KB is left alone (the real kernel keeps its own tables there).
    const RAM_BASE: u32 = 0x8000_0000;
    host::alloc(RAM_BASE, 64 * MB).ok_or("couldn't map the console's 64 MB of RAM at 0x80000000 (is this build large-address-aware?)")?;
    let contiguous = (RAM_BASE + 0x1_0000, RAM_BASE + 64 * MB as u32);
    let virtual_range = region(64 * MB, "virtual memory")?;

    // 3. The game's files: D: is its folder (read-only), E: a scratch drive.
    let mut kernel = Kernel::new(pool, contiguous);
    kernel.set_virtual_range(virtual_range.0, virtual_range.1);
    let overlay = std::env::temp_dir().join("xbcl").join(format!("{:08x}", xbe.title_id));
    // The overlay folders have to exist: an empty E: drive must still have a root to open.
    for sub in ["d", "e", "c", "x", "y", "z"] {
        let _ = std::fs::create_dir_all(overlay.join(sub));
    }
    kernel.vfs.mount('D', Some(game_dir), overlay.join("d"));
    kernel.vfs.mount('E', None, overlay.join("e"));
    for drive in ['C', 'X', 'Y', 'Z'] {
        kernel.vfs.mount(drive, None, overlay.join(drive.to_ascii_lowercase().to_string()));
    }

    // 4. Wire the imports: a stub per function, a zeroed block per data export.
    let stub_area = host::alloc(0, imports.len().max(1) * 64).ok_or("couldn't allocate the kernel stubs")?;
    let mut tick_count_at = None;
    for (i, &ordinal) in imports.iter().enumerate() {
        let target = match exports::by_ordinal(ordinal) {
            Some(e) if matches!(e.abi, Abi::Data) => {
                let block = host::alloc(0, 256).ok_or("couldn't allocate a kernel data block")?;
                if e.name == "KeTickCount" {
                    tick_count_at = Some(block);
                }
                // Starting values for the data a game reads straight out of the kernel.
                // A real hard drive has three cache partitions (X, Y, Z) and XAPI
                // divides by this number, so zero is not an option.
                if e.name == "HalDiskCachePartitionCount" {
                    xbcl_xbox::GuestMemory::write_u32(&mut mem, block, 3);
                }
                block
            }
            Some(e) => {
                let code = stubs::build(ordinal, e.abi, dispatch as *const () as usize as u32).ok_or("no stub for a function")?;
                let at = stub_area + (i * 64) as u32;
                xbcl_xbox::GuestMemory::write(&mut mem, at, &code);
                at
            }
            // An import with no such export: point it at a stub that reports the ordinal.
            None => {
                let code = stubs::build(ordinal, Abi::Cdecl, dispatch as *const () as usize as u32).ok_or("no stub")?;
                let at = stub_area + (i * 64) as u32;
                xbcl_xbox::GuestMemory::write(&mut mem, at, &code);
                at
            }
        };
        xbcl_xbox::GuestMemory::write_u32(&mut mem, xbe.kernel_thunk_va() + (i * 4) as u32, target);
    }

    // The tick counter: a real kernel bumps it every millisecond.
    if let Some(at) = tick_count_at {
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(1));
            // SAFETY: `at` is our own committed block; a racy 32-bit write is how the real one works.
            unsafe { (at as usize as *mut u32).write_volatile((at as usize as *const u32).read_volatile().wrapping_add(1)) };
        });
    }

    // The TLS template, if the game has one.
    let tls_template = (xbe.tls_addr != 0).then(|| {
        let r = |o: u32| xbcl_xbox::GuestMemory::read_u32(&mem, xbe.tls_addr + o).unwrap_or(0);
        (r(0), r(4), r(16))
    });
    // 5. Go.
    install_crash_handler();
    let runtime = Runtime {
        shared: SharedKernel::new(kernel, HostMemory),
        gates: Mutex::new(HashMap::new()),
        stop: Mutex::new(None),
        stop_changed: Condvar::new(),
        recent: Mutex::new(VecDeque::new()),
        calls: AtomicU64::new(0),
        next_dpc_id: AtomicU32::new(0x1000),
        tls_template,
        gpu: Mutex::new(xbcl_xbox::nv2a::Nv2a::new()),
        ports: Mutex::new(xbcl_xbox::ports::Ports::new()),
        last_gpu_eip: AtomicU32::new(0),
    };
    RUNTIME.set(runtime).map_err(|_| "the runner can only run one game per process")?;
    spawn_guest_thread(ThreadSpec { id: 1, start_routine: xbe.entry_point, context: 0, system_routine: 0, tls_size: 0, suspended: false }, true);

    // 6. Wait for it to end, or for the time to run out.
    let rt = rt();
    let guard = rt.stop.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, _) = rt.stop_changed.wait_timeout_while(guard, Duration::from_secs(seconds), |s| s.is_none()).unwrap_or_else(|e| e.into_inner());
    let stop = guard.clone();
    drop(guard);

    REPORTING.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(50)); // let any handler already running finish
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("wait over; building report"); }
    let mut out = String::new();
    let _ = writeln!(out, "Game: {:?} (title id {:08X}), entry {:#x}", xbe.title_name, xbe.title_id, xbe.entry_point);
    match &stop {
        None => {
            let _ = writeln!(out, "Result: still running after {seconds} s (nothing XBCL couldn't handle yet)");
        }
        Some(Stop::Unimplemented(name)) => {
            let _ = writeln!(out, "Result: stopped at a kernel function XBCL hasn't written yet: {name}");
        }
        Some(Stop::Halted(why)) => {
            let _ = writeln!(out, "Result: the game halted the console ({why:?})");
        }
        Some(Stop::BadAddress(name)) => {
            let _ = writeln!(out, "Result: {name} was handed a bad pointer");
        }
        Some(Stop::Crashed(why)) => {
            let _ = writeln!(out, "Result: {why}");
        }
    }
    let _ = writeln!(out, "Kernel calls made: {}", rt.calls.load(Ordering::Relaxed));
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("locking gpu"); }
    {
        // try, don't wait: if a guest thread is stuck holding it, say so instead of hanging
        let gpu = (0..200).find_map(|_| match rt.gpu.try_lock() { Ok(g) => Some(g), Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()), Err(_) => { std::thread::sleep(Duration::from_millis(5)); None } });
        let Some(gpu) = gpu else {
            let _ = writeln!(out, "GPU state: locked by a game thread that never let go");
            return Ok(out);
        };
        if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("got gpu"); }
        if gpu.accesses > 0 {
            let _ = writeln!(out, "GPU register accesses: {} (first {} shown)", gpu.accesses, gpu.trace.len().min(60));
            let _ = writeln!(out, "  last GPU access came from eip={:#x}", rt.last_gpu_eip.load(Ordering::Relaxed));
            let _ = writeln!(out, "  busiest registers: {}", gpu.busiest(6).iter().map(|(o, c)| format!("{o:#08x} x{c}")).collect::<Vec<_>>().join(", "));
            for a in gpu.trace.iter().take(60) {
                let _ = writeln!(out, "  {} {:#08x} ({} byte{}) {:#x}", if a.write { "write" } else { "read " }, a.offset, a.size, if a.size == 1 { "" } else { "s" }, a.value);
            }
        }
    }
    {
        let ports = rt.ports.lock().unwrap_or_else(|e| e.into_inner());
        if ports.accesses > 0 {
            let _ = writeln!(out, "I/O port accesses: {}", ports.accesses);
            for a in ports.trace.iter().take(30) {
                let _ = writeln!(out, "  {} port {:#06x} ({} byte{}) {:#x}", if a.write { "out" } else { "in " }, a.port, a.size, if a.size == 1 { "" } else { "s" }, a.value);
            }
        }
    }
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("reading kernel state"); }
    let (debug, display) = rt.shared.with(|k, _| (k.debug_output.clone(), k.display));
    if let Some(d) = display {
        let _ = writeln!(out, "Display mode set: {d:?}");
    }
    if !debug.is_empty() {
        let _ = writeln!(out, "Debug output:");
        for line in debug.iter().take(40) {
            let _ = writeln!(out, "  {line}");
        }
    }
    let _ = writeln!(out, "Last kernel calls:");
    for line in rt.recent.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let _ = writeln!(out, "  {line}");
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Crash reporting
// ---------------------------------------------------------------------------
//
// When game code does something illegal (a wild pointer, or poking the
// GPU's registers at 0xFD000000, which isn't mapped here) Windows raises an
// exception on that thread. We catch it, write down where and why, and end
// the run with that: "it crashed at X touching Y" is the next to-do item.
// (Later, the GPU range will be handled here instead of reported.)

#[repr(C)]
struct ExceptionRecord {
    code: u32,
    flags: u32,
    next: usize,
    address: usize,
    parameter_count: u32,
    parameters: [usize; 15],
}

#[repr(C)]
struct ExceptionPointers {
    record: *const ExceptionRecord,
    context: *const u32, // x86 CONTEXT, read by word offset below
}

extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*const ExceptionPointers) -> i32) -> *mut u8;
}

/// `CONTEXT` word offsets on x86: Edi, Esi, Ebx, Edx, Ecx, Eax, Ebp, Eip, ..., Esp.
const CTX_EDI: usize = 156 / 4;

unsafe extern "system" fn on_exception(info: *const ExceptionPointers) -> i32 {
    const CONTINUE_SEARCH: i32 = 0;
    let (rec, ctx) = (&*(*info).record, (*info).context);
    // Ignore the harmless ones (debugger breakpoints, C++ throws and the like).
    let fatal = matches!(rec.code, 0xC000_0005 | 0xC000_001D | 0xC000_0096 | 0xC000_0094 | 0xC000_00FD | 0xC000_0006);
    if !fatal || RUNTIME.get().is_none() {
        return CONTINUE_SEARCH;
    }
    to_windows(); // give Windows its thread block back before anything else
    if REPORTING.load(Ordering::Relaxed) {
        park_forever();
    }
    let reg = |i: usize| ctx.add(CTX_EDI + i).read();
    let (edi, esi, ebx, edx, ecx, eax, ebp, eip) = (reg(0), reg(1), reg(2), reg(3), reg(4), reg(5), reg(6), reg(7));
    let esp = reg(10);
    // A touch of the GPU's registers isn't a crash: carry the instruction out
    // against the register model and let the game carry on.
    let mut gpu_note = String::new();
    if rec.code == 0xC000_0096 {
        let mut regs = Regs { gp: [reg(5), reg(4), reg(3), reg(2), reg(10), reg(6), reg(1), reg(0)], eip, eflags: reg(9) };
        let mut code = [0u8; 15];
        let mem = HostMemory;
        if xbcl_xbox::GuestMemory::read(&mem, eip, &mut code) {
            let done = {
                let mut ports = rt().ports.lock().unwrap_or_else(|e| e.into_inner());
                emulate_port(&code, &mut regs, &mut *ports).is_ok()
            };
            if done {
                let out = ctx as *mut u32;
                for (slot, v) in [(5, regs.gp[0]), (4, regs.gp[1]), (3, regs.gp[2]), (2, regs.gp[3]), (0, regs.gp[7]), (1, regs.gp[6]), (7, regs.eip)] {
                    out.add(CTX_EDI + slot).write(v);
                }
                to_xbox();
                return -1;
            }
        }
    }
    if rec.code == 0xC000_0005 && matches!(rec.parameters[0], 0 | 1) && xbcl_xbox::nv2a::is_gpu_address(rec.parameters[1] as u32) {
        let mut regs = Regs { gp: [reg(5), reg(4), reg(3), reg(2), reg(10), reg(6), reg(1), reg(0)], eip, eflags: reg(9) };
        let mut code = [0u8; 15];
        let mem = HostMemory;
        let have = xbcl_xbox::GuestMemory::read(&mem, eip, &mut code);
        let result = if have {
            let mut gpu = rt().gpu.lock().unwrap_or_else(|e| e.into_inner());
            emulate(&code, &mut regs, rec.parameters[1] as u32, &mut *gpu)
        } else {
            Err("couldn't read the instruction".to_string())
        };
        match result {
            Ok(()) => {
                rt().last_gpu_eip.store(eip, Ordering::Relaxed);
                let out = ctx as *mut u32;
                for (slot, v) in [(5, regs.gp[0]), (4, regs.gp[1]), (3, regs.gp[2]), (2, regs.gp[3]), (10, regs.gp[4]), (6, regs.gp[5]), (1, regs.gp[6]), (0, regs.gp[7]), (7, regs.eip), (9, regs.eflags)] {
                    out.add(CTX_EDI + slot).write(v);
                }
                to_xbox();
                return -1; // EXCEPTION_CONTINUE_EXECUTION
            }
            Err(why) => gpu_note = format!("\n  (a GPU register access at {:#x} that XBCL can't carry out yet: {why})", rec.parameters[1]),
        }
    }
    let what = match rec.code {
        0xC000_0005 => {
            let kind = match rec.parameters[0] {
                0 => "read",
                1 => "write",
                8 => "execute",
                _ => "touch",
            };
            format!("access violation: tried to {kind} address {:#010x}", rec.parameters[1])
        }
        0xC000_001D => "illegal instruction".to_string(),
        0xC000_0096 => "privileged instruction (the game ran something only a kernel may)".to_string(),
        0xC000_0094 => "integer divide by zero".to_string(),
        c => format!("exception {c:#010x}"),
    };
    // The bytes at the faulting instruction, to read the opcode by eye.
    let mut code = [0u8; 8];
    let mut mem = HostMemory;
    let have = xbcl_xbox::GuestMemory::read(&mem, eip, &mut code);
    let _ = &mut mem;
    let stack: Vec<String> = (0..12).map(|i| xbcl_xbox::GuestMemory::read_u32(&mem, esp.wrapping_add(i * 4)).map_or("?".into(), |v| format!("{v:#x}"))).collect();
    let bytes = if have { code.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ") } else { "?".into() };
    rt().stop(Stop::Crashed(format!(
        "game code crashed: {what}{gpu_note}\n  at eip={eip:#010x}  bytes: {bytes}\n  eax={eax:#x} ebx={ebx:#x} ecx={ecx:#x} edx={edx:#x} esi={esi:#x} edi={edi:#x} ebp={ebp:#x} esp={esp:#x}\n  stack: {}"
    , stack.join(" "))));
    park_forever()
}

pub(crate) fn install_crash_handler() {
    // SAFETY: registers a handler for this process's lifetime.
    unsafe {
        AddVectoredExceptionHandler(1, on_exception);
    }
}

// ---------------------------------------------------------------------------
// The thread block (what the game finds through FS)
// ---------------------------------------------------------------------------
//
// Xbox code finds per-thread data through FS, like NT code: `fs:[0x28]` is
// the current thread, `fs:[4]` the TLS table, and so on. Windows points FS at
// *its* thread block (the TEB), and a 32-bit process on 64-bit Windows can't
// make a second segment of its own (Windows refuses; we tried), so the game
// shares the TEB. A handful of TEB slots are ones Windows doesn't need while
// game code is running, so for each guest thread we put the Xbox's values in
// them:
//
//   fs:[0x04]  TLS table   (Windows: stack base)
//   fs:[0x1C]  self pcr    (Windows: environment pointer)
//   fs:[0x20]  processor block pointer (Windows: process id)
//   fs:[0x24]  IRQL in the low byte (Windows: thread id)
//   fs:[0x28]  current thread (Windows: RPC handle)
//
// Any time Rust code runs (every kernel call, and when a thread starts or
// ends) the original Windows values go back, and the game's come back as the
// call returns: `to_windows` and `to_xbox`. If Windows needs a slot while the
// game runs, say to dispatch an exception, our crash handler puts the
// originals back first.
//
// The Xbox values live in an 8 KB block per thread:
//   +0x000 empty SEH chain marker; +0x028 the processor block (first field:
//   the current thread); +0x400 the thread object, whose +0x28 is the TLS
//   data pointer; +0x800 the TLS table (entry [tls index] -> TLS block).
// Exact offsets come from watching real code, so treat them as "works for
// what we have seen" and extend as more turns up.

const SLOTS: [usize; 5] = [0x04, 0x1C, 0x20, 0x24, 0x28];

type View = [u32; 5];

thread_local! {
    /// (the Xbox view, the Windows originals) for this thread, once installed.
    static VIEWS: Cell<Option<(View, View)>> = const { Cell::new(None) };
}

fn teb() -> usize {
    let teb: usize;
    // SAFETY: reads this thread's TEB pointer from FS.
    unsafe { std::arch::asm!("mov {}, fs:[0x18]", out(reg) teb) };
    teb
}

fn write_slots(values: &View) {
    let base = teb();
    for (slot, v) in SLOTS.iter().zip(values) {
        // SAFETY: these TEB slots are this thread's own and, per the table above, unused while swapped.
        unsafe { ((base + slot) as *mut u32).write(*v) };
    }
}

fn install_view(xbox: View) {
    let base = teb();
    // SAFETY: reading this thread's own TEB slots.
    let windows: View = std::array::from_fn(|i| unsafe { ((base + SLOTS[i]) as *const u32).read() });
    // The IRQL byte lives in the low byte of the thread-id slot, and Windows
    // uses that slot to tell critical-section owners apart, so each thread
    // gets a distinct value with a zero low byte.
    let mut xbox = xbox;
    xbox[1] = base as u32; // self pcr: the FS base
    xbox[3] = windows[3] << 8;
    VIEWS.with(|v| v.set(Some((xbox, windows))));
}

fn to_xbox() {
    if let Some((xbox, _)) = VIEWS.with(Cell::get) {
        write_slots(&xbox);
    }
}

fn to_windows() {
    if let Some((_, windows)) = VIEWS.with(Cell::get) {
        write_slots(&windows);
    }
}

fn create_thread_block(requested_tls: u32) -> Result<View, String> {
    const BLOCK: u32 = 0x2000;
    let block = host::alloc(0, BLOCK as usize).ok_or("out of memory for a thread block")?;
    let (start, end, zero_fill) = rt().tls_template.unwrap_or((0, 0, 0));
    let template_len = end.saturating_sub(start);
    let tls_len = (template_len + zero_fill).max(requested_tls).max(64);
    let tls = host::alloc(0, tls_len as usize).ok_or("out of memory for thread-local storage")?;

    let mut mem = HostMemory;
    use xbcl_xbox::GuestMemory;
    if template_len > 0 {
        let mut template = vec![0u8; template_len as usize];
        if mem.read(start, &mut template) {
            mem.write(tls, &template);
        }
    }
    let thread_object = block + 0x400;
    // The game's TLS index variable holds 0xFFFFFFFB (-5) as it comes off the
    // disc and nothing in the kernel rewrites it, so the entry it reads is the
    // one 20 bytes *before* the table pointer. Put the TLS pointer there, and
    // at index 0 as well for programs that use a plain zero index.
    let tls_table = block + 0x820;
    mem.write_u32(thread_object + 0x28, tls);
    mem.write_u32(tls_table, tls);
    mem.write_u32(tls_table - 20, tls);
    mem.write_u32(block + 0x28, thread_object);
    Ok([tls_table, 0, block + 0x28, 0, thread_object])
}

/// Lets the GPU model answer the instruction emulator's reads and writes.
impl Device for xbcl_xbox::nv2a::Nv2a {
    fn read(&mut self, addr: u32, size: u8) -> u32 {
        xbcl_xbox::nv2a::Nv2a::read(self, addr, size)
    }
    fn write(&mut self, addr: u32, size: u8, value: u32) {
        xbcl_xbox::nv2a::Nv2a::write(self, addr, size, value)
    }
}

impl Device for xbcl_xbox::ports::Ports {
    fn read(&mut self, port: u32, size: u8) -> u32 {
        xbcl_xbox::ports::Ports::read(self, port as u16, size)
    }
    fn write(&mut self, port: u32, size: u8, value: u32) {
        xbcl_xbox::ports::Ports::write(self, port as u16, size, value)
    }
}
