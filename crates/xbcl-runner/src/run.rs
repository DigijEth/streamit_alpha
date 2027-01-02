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
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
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
const GUEST_STACK: usize = 16 * MB;

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stop {
    /// The game asked the "console" to halt or restart.
    Halted(HaltReason),
    /// The game called a kernel function XBCL hasn't written yet.
    Unimplemented(&'static str),
    /// The game passed the kernel a bad pointer where there's no status to answer with.
    BadAddress(&'static str),
    /// The person closed the window.
    Closed,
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
    /// Kernel calls that failed (an error status, or an allocator giving back null): the
    /// likeliest reason a game later goes wrong.
    failures: Mutex<Vec<String>>,
    /// Every symbolic link the program created, in order.
    links: Mutex<Vec<String>>,
    /// What each guest thread was last seen doing: "in X" while a kernel call is running
    /// (so a thread stuck in a wait shows up), "after X" once it returned.
    thread_doing: Mutex<HashMap<u32, String>>,
    /// Guest thread id -> Windows thread id, so the report can sample where a thread is.
    native_ids: Mutex<HashMap<u32, u32>>,
    calls: AtomicU64,
    failed_total: AtomicU64,
    opened_total: AtomicU64,
    /// Ids for DPC worker threads (kept far from the game's own thread ids).
    next_dpc_id: AtomicU32,
    /// The game's TLS template: (first byte, one past the last, zero-fill bytes after).
    tls_template: Option<(u32, u32, u32)>,
    /// The graphics chip's register file.
    gpu: Mutex<xbcl_xbox::nv2a::Nv2a>,
    /// Address of the program's TLS index variable (from its TLS directory), if it has one.
    tls_index_addr: u32,
    ports: Mutex<xbcl_xbox::ports::Ports>,
    peripherals: Mutex<xbcl_xbox::peripherals::Peripherals>,
    /// The address of the instruction that most recently touched the GPU (to find polling loops).
    last_gpu_eip: AtomicU32,
    last_periph_eip: AtomicU32,
    /// A sample of the stack at a GPU access (every few thousandth one): who is making them.
    gpu_sample: Mutex<Vec<u32>>,
    gpu_sample_counter: AtomicU32,
    /// Named address ranges, to say where an address in a report lives.
    regions: Vec<(&'static str, u32, u32)>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Where deferred procedure calls are sent to be run by their worker thread.
static DPC_QUEUE: OnceLock<Mutex<std::sync::mpsc::Sender<(u32, u32, u32)>>> = OnceLock::new();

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
    /// "game image+0x1234" style description of an address.
    fn where_is(&self, addr: u32) -> String {
        match self.regions.iter().find(|(_, s, e)| addr >= *s && addr < *e) {
            Some((name, s, _)) => format!("{addr:#x} ({name}+{:#x})", addr - s),
            None => format!("{addr:#x} ({})", module_at(addr)),
        }
    }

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
                    // Deferred calls run one at a time (on a real machine they run in order at
                    // DISPATCH level), so one worker thread takes them from a queue; a thread
                    // per call would pile up thousands of them.
                    let queue = DPC_QUEUE.get_or_init(|| {
                        let (tx, rx) = std::sync::mpsc::channel::<(u32, u32, u32)>();
                        let id = self.next_dpc_id.fetch_add(1, Ordering::Relaxed);
                        let _ = std::thread::Builder::new().stack_size(GUEST_STACK).spawn(move || {
                            CURRENT.with(|c| c.set(id));
                            precommit_stack();
                            let Ok(view) = create_thread_block(0) else { return };
                            install_view(view);
                            while let Ok((routine, dpc, context)) = rx.recv() {
                                // SAFETY: the game's own DPC function (a stdcall taking the DPC, its
                                // context and two system arguments).
                                unsafe {
                                    let f: extern "stdcall" fn(u32, u32, u32, u32) = std::mem::transmute(routine as usize);
                                    to_xbox();
                                    f(dpc, context, 0, 0);
                                    to_windows();
                                }
                                rt().pump_events();
                            }
                        });
                        Mutex::new(tx)
                    });
                    let _ = queue.lock().unwrap_or_else(|e| e.into_inner()).send((routine, dpc, context));
                }
            }
        }
    }

    fn note(&self, line: String) {
        // `XBCL_CALL_LOG=<file>` keeps every call that creates, signals or waits on something (events,
        // semaphores, threads, DPCs, interrupts, timers), to trace who is supposed to wake a stuck thread.
        static LOG: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        static LOGGED: AtomicUsize = AtomicUsize::new(0);
        if let Some(path) = LOG.get_or_init(|| std::env::var_os("XBCL_CALL_LOG").map(Into::into)) {
            const KEYS: [&str; 8] = ["Event", "Semaphore", "Thread", "Dpc", "Interrupt", "Wait", "Mutant", "Timer"];
            let all = std::env::var_os("XBCL_CALL_LOG_ALL").is_some();
            if (all || KEYS.iter().any(|k| line.contains(k))) && LOGGED.fetch_add(1, Ordering::Relaxed) < if all { 400_000 } else { 60_000 } {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }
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
        precommit_stack();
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
    let call_name = export.map_or("<unknown>", |e| e.name);
    rt.thread_doing.lock().unwrap_or_else(|e| e.into_inner()).insert(id, format!("in {call_name}({:x?})", &argv[..argv.len().min(6)]));
    let out = rt.shared.call(id, ordinal, &argv);
    rt.thread_doing.lock().unwrap_or_else(|e| e.into_inner()).insert(id, format!("after {call_name}"));
    rt.pump_events();

    rt.calls.fetch_add(1, Ordering::Relaxed);
    let name = export.map_or("<unknown>", |e| e.name);
    let shown = argv.iter().take(10).map(|a| format!("{a:#x}")).collect::<Vec<_>>().join(", ");
    // For file opens, say which file: it is by far the most useful thing to see.
    let strs = if name == "RtlEqualString" { ansi_at(argv.first().copied().unwrap_or(0)).zip(ansi_at(argv.get(1).copied().unwrap_or(0))).map(|(a, b)| format!("  {a:?} vs {b:?}")) } else { None };
    let io = if name == "NtReadFile" || name == "NtWriteFile" { xbcl_xbox::GuestMemory::read_u64(&HostMemory, argv.get(7).copied().unwrap_or(0)).map(|o| format!("  at offset {o:#x}, {} bytes", argv.get(6).copied().unwrap_or(0))) } else { None };
    let link = if name == "IoCreateSymbolicLink" { ansi_at(argv.first().copied().unwrap_or(0)).zip(ansi_at(argv.get(1).copied().unwrap_or(0))).map(|(a, b)| format!("  {a:?} -> {b:?}")) } else { None };
    let path = match name { "NtOpenFile" | "NtCreateFile" => object_name(argv.get(2).copied().unwrap_or(0)), "NtQueryFullAttributesFile" => object_name(argv.first().copied().unwrap_or(0)), _ => None };
    let path = path.map(|p| format!("  path={p:?}")).unwrap_or_default();
    let path = format!("{path}{}{}{}", io.unwrap_or_default(), link.clone().unwrap_or_default(), strs.unwrap_or_default());
    rt.note(format!("[t{id}] {name}({shown}) -> {out:?}{path}"));
    if let (true, Some(l)) = (name == "IoCreateSymbolicLink", &link) {
        rt.links.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{} => {:?}", l.trim(), out));
    }
    let failed_before = ();
    let _ = failed_before;
    let failed = match &out {
        Outcome::Return(v) if (name.starts_with("Ex") || name.starts_with("Mm")) && name.contains("Allocate") => *v == 0,
        Outcome::Return(v) if name.starts_with("Nt") || name.starts_with("Io") => *v >= 0xC000_0000,
        _ => false,
    };
    if !failed && matches!(name, "NtCreateFile" | "NtOpenFile") && matches!(out, Outcome::Return(0)) {
        if let Some(p) = object_name(argv.get(2).copied().unwrap_or(0)) {
            if rt.opened_total.fetch_add(1, Ordering::Relaxed) < 400 {
                crate::control::log(&format!("opened: {p}"));
            }
        }
    }
    if failed {
        rt.failed_total.fetch_add(1, Ordering::Relaxed);
        if rt.failed_total.load(Ordering::Relaxed) <= 300 {
            crate::control::log(&format!("kernel call failed: [t{id}] {name}({shown}) -> {out:?}{path}"));
        }
        let mut f = rt.failures.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() < 40 {
            f.push(format!("[t{id}] {name}({shown}) -> {out:?}{path}"));
        }
    }

    match out {
        Outcome::Return(v) => u64::from(v),
        Outcome::Return64(v) => v,
        Outcome::Wait(_) => unreachable!("SharedKernel finishes every wait"),
        Outcome::CallGuest { routine, args } => {
            // SAFETY: a function in the loaded game (a stdcall), run on this thread with the
            // game's view of the thread block restored for the duration.
            let result = unsafe {
                to_xbox();
                let r = match args.as_slice() {
                    [a] => std::mem::transmute::<usize, extern "stdcall" fn(u32) -> u32>(routine as usize)(*a),
                    [a, b] => std::mem::transmute::<usize, extern "stdcall" fn(u32, u32) -> u32>(routine as usize)(*a, *b),
                    _ => std::mem::transmute::<usize, extern "stdcall" fn() -> u32>(routine as usize)(),
                };
                to_windows();
                r
            };
            u64::from(result & 0xFF) // BOOLEAN
        }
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
    let root = mem.read_u32(attributes)?;
    let name_ptr = mem.read_u32(attributes.wrapping_add(4))?;
    let len = mem.read_u16(name_ptr)? as usize;
    let buf = mem.read_u32(name_ptr.wrapping_add(4))?;
    let mut bytes = vec![0u8; len];
    mem.read(buf, &mut bytes).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

extern "system" {
    fn GetModuleHandleExA(flags: u32, address: *const u8, module: *mut isize) -> i32;
    fn GetModuleFileNameA(module: isize, name: *mut u8, size: u32) -> u32;
}

/// Which Windows module (DLL or the program itself) holds this address, by file name.
fn module_at(addr: u32) -> String {
    let mut module = 0isize;
    // 0x6 = look the module up by address, without bumping its reference count.
    // SAFETY: plain Win32 lookups with valid out-pointers.
    unsafe {
        if GetModuleHandleExA(0x6, addr as usize as *const u8, &mut module) == 0 {
            return "not in any module".into();
        }
        let mut name = [0u8; 260];
        let n = GetModuleFileNameA(module, name.as_mut_ptr(), 260) as usize;
        let full = String::from_utf8_lossy(&name[..n.min(260)]).into_owned();
        format!("inside {} base {:#x}", full.rsplit('\\').next().unwrap_or(&full), module)
    }
}

extern "system" {
    fn OpenThread(access: u32, inherit: i32, id: u32) -> isize;
    fn SuspendThread(h: isize) -> u32;
    fn ResumeThread(h: isize) -> u32;
    fn GetThreadContext(h: isize, ctx: *mut u32) -> i32;
    fn CloseHandle(h: isize) -> i32;
}

/// Briefly pauses a thread and reads where it is executing.
/// Where the chip-access histogram lives, so the report can read it.
static HOT_GPU_EIPS: std::sync::OnceLock<&'static std::sync::Mutex<Option<HashMap<u32, u64>>>> = std::sync::OnceLock::new();

static HOT_CALLERS: std::sync::LazyLock<Mutex<HashMap<u32, Vec<u32>>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn sample_eip(native_id: u32) -> Option<u32> {
    sample_regs(native_id).map(|r| r[46])
}

/// Briefly pauses a thread and returns its CONTEXT words (indices: edi 39, esi 40, ebx 41, edx 42, ecx 43, eax 44, eip 46).
fn sample_regs(native_id: u32) -> Option<[u32; 179]> {
    // 0x0002 suspend/resume, 0x0008 get context.
    // SAFETY: ordinary Win32 calls on a thread handle we open and close here; the
    // context buffer is 716 bytes (an x86 CONTEXT) with the flags word first.
    unsafe {
        let h = OpenThread(0x000A, 0, native_id);
        if h == 0 {
            return None;
        }
        let mut ctx = [0u32; 179];
        ctx[0] = 0x0001_0003; // CONTEXT_CONTROL | CONTEXT_INTEGER
        let ok = SuspendThread(h) != u32::MAX && GetThreadContext(h, ctx.as_mut_ptr()) != 0;
        ResumeThread(h);
        CloseHandle(h);
        ok.then_some(ctx)
    }
}

/// The interrupt vectors the console wires its devices to: the kernel hands them out as 0x30 + the
/// bus level the game asks about (the graphics chip is level 3, the first USB controller level 1).
const GPU_VECTOR: u32 = 0x33;
const USB0_VECTOR: u32 = 0x31;
const USB1_VECTOR: u32 = 0x39;
/// The AC'97 audio interface (bus level 6).
const AUDIO_VECTOR: u32 = 0x36;
/// The audio chip's own interrupt (IRQ 5); the AC'97 codec above is IRQ 6.
const APU_VECTOR: u32 = 0x35;

/// Calls every connected interrupt handler registered for `vector`, on the calling thread (which
/// must be a guest thread with its thread block installed).
fn call_isrs(vector: u32) {
    let handlers: Vec<_> = rt().shared.with(|k, _| k.interrupts.iter().filter(|i| i.connected && i.vector == vector).copied().collect());
    for isr in handlers {
        // SAFETY: the game's own interrupt handler, a stdcall taking the interrupt object and its context.
        unsafe {
            let f: extern "stdcall" fn(u32, u32) -> u32 = std::mem::transmute(isr.routine as usize);
            to_xbox();
            f(isr.object, isr.context);
            to_windows();
        }
        rt().pump_events();
    }
}

/// Locks a mutex, waiting up to a second; `None` if something still holds it.
fn try_lock_for<T>(m: &Mutex<T>) -> Option<std::sync::MutexGuard<'_, T>> {
    for _ in 0..3000 {
        match m.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    None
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
pub fn run_xbe(path: &Path, seconds: u64, dump_frame: Option<&Path>) -> Result<String, String> {
    // A disc image (an XISO) is played in place: its `default.xbe` is read from the image and the
    // image itself becomes D:, so nothing is extracted. Anything else is an XBE or a game folder.
    let disc: Option<xbcl_common::vfs::SharedDisc> = if path.is_file() && xbcl_common::xiso::Xiso::open_file(path).is_ok() {
        Some(std::sync::Arc::new(std::sync::Mutex::new(xbcl_common::xiso::Xiso::open_file(path).map_err(|e| e.to_string())?)))
    } else {
        None
    };
    let (data, game_dir) = match &disc {
        Some(disc) => {
            let data = disc.lock().map_err(|_| "disc lock poisoned".to_string())?.read_file("default.xbe").map_err(|e| format!("no default.xbe on the disc: {e}"))?;
            (data, PathBuf::new())
        }
        None => {
            let xbe_path = find_xbe(path)?;
            let data = std::fs::read(&xbe_path).map_err(|e| format!("can't read {}: {e}", xbe_path.display()))?;
            (data, xbe_path.parent().map(Path::to_path_buf).unwrap_or_default())
        }
    };
    let xbe = Xbe::parse(&data).map_err(|e| format!("not a readable XBE: {e}"))?;
    let imports = xbe.kernel_imports(&data).map_err(|e| format!("can't read the kernel imports: {e}"))?;
    let mut image = xbe.map(&data).map_err(|e| format!("can't lay the XBE out: {e}"))?;
    // The game's DirectSound talks to an audio chip we don't have; make its "wait for the chip"
    // loops fall straight through (see `library.rs`). `XBCL_NO_HLE=1` leaves the game untouched.
    if std::env::var_os("XBCL_NO_HLE").is_none() {
        for section in xbe.sections.iter().filter(|s| s.name == "DSOUND") {
            crate::library::neutralise_device_waits(&mut image, xbe.base_addr, section.virtual_addr, section.virtual_size);
        }
    }

    // 1. The image goes at the address it was built for.
    let base = host::alloc(xbe.base_addr, image.len()).ok_or_else(|| format!("{} ({}; at 0x110000: {})", crate::ADDRESS_CLASH, host::describe(xbe.base_addr), host::describe(0x110000)))?;
    if base != xbe.base_addr {
        return Err(format!("the game wants {:#x} but Windows gave {base:#x}", xbe.base_addr));
    }
    let mut mem = HostMemory;
    xbcl_xbox::GuestMemory::write(&mut mem, base, &image);
    // Debugging aid: `XBCL_PATCH=0x195ec4=9090;0x1234=eb` overwrites bytes of the loaded game, to
    // find out what a game does once a particular wait is out of the way. Never used by default.
    for patch in std::env::var("XBCL_PATCH").unwrap_or_default().split(';').filter(|p| !p.is_empty()) {
        if let Some((at, hex)) = patch.split_once('=') {
            let at = u32::from_str_radix(at.trim_start_matches("0x"), 16);
            let bytes: Option<Vec<u8>> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect();
            if let (Ok(at), Some(bytes)) = (at, bytes) {
                xbcl_xbox::GuestMemory::write(&mut mem, at, &bytes);
            }
        }
    }

    // 2. Memory the kernel hands out. Ordinary memory (the pool, general virtual memory) is plain
    //    process memory. Contiguous memory is the console's physical RAM as devices see it: 64 MB
    //    mapped at 0x80000000 (physical address = address - 0x80000000), and again at 0xF0000000,
    //    a write-combined alias games use for textures and command buffers; code mixes the two,
    //    so they are two views of the same memory (a file mapping). The first 64 KB is left alone
    //    (the real kernel keeps its own tables there).
    // These regions are kept above 64 MB on purpose. The console's own RAM is the first 64 MB,
    // and whatever we put there is carved out of what "contiguous memory" can use; a big game
    // (Halo wants ~49 MB of it) can't spare that. Windows would otherwise place them anywhere,
    // which made the same game fit on one launch and run out on the next.
    let region = |size: usize, what: &str| -> Result<(u32, u32), String> {
        let high = (0x0400_0000u32..0x6000_0000).step_by(0x0100_0000).find_map(|hint| host::alloc(hint, size));
        let at = high.or_else(|| host::alloc(0, size)).ok_or_else(|| format!("couldn't allocate memory for {what}"))?;
        Ok((at, at + size as u32))
    };
    let pool = region(8 * MB, "the kernel pool")?;
    const RAM_BASE: u32 = 0x8000_0000;
    const RAM_ALIAS: u32 = 0xF000_0000;
    if !host::map_ram(64 * MB, &[(RAM_BASE, 0, 64 * MB), (RAM_ALIAS, 0, 64 * MB)]) {
        return Err("couldn't map the console's 64 MB of RAM at 0x80000000 and 0xF0000000 (is this build large-address-aware?)".into());
    }
    let virtual_range = region(64 * MB, "virtual memory")?;
    // Devices address memory physically, and on the console the low virtual addresses *are* the
    // physical ones. Here the image, the pool and virtual memory sit at their own numbers in the
    // process, so a device handed one of those addresses reads it as it is; anything else is RAM.
    let identity = vec![(xbe.base_addr, xbe.base_addr + image.len() as u32), pool, virtual_range];
    // So the same number must never mean two things: contiguous memory takes the largest stretch of
    // the 64 MB that no identity range covers.
    let contiguous = {
        let mut taken: Vec<(u32, u32)> = identity.iter().copied().filter(|&(s, _)| s < 64 * MB as u32).collect();
        taken.sort();
        let (mut best, mut cursor) = ((0u32, 0u32), 0x1_0000u32);
        for (s, e) in taken.iter().copied().chain(std::iter::once((64 * MB as u32, 64 * MB as u32))) {
            if s > cursor && s - cursor > best.1 - best.0 {
                best = (cursor, s);
            }
            cursor = cursor.max(e);
        }
        if best.1 - best.0 < 8 * MB as u32 {
            return Err(format!("{} (no 8 MB stretch of physical memory is free of the game's own memory)", crate::ADDRESS_CLASH));
        }
        (RAM_BASE + best.0, RAM_BASE + best.1)
    };

    // 3. The game's files: D: is its folder (read-only), E: a scratch drive.
    let mut kernel = Kernel::new(pool, contiguous);
    kernel.set_virtual_range(virtual_range.0, virtual_range.1);
    let overlay = std::env::temp_dir().join("xbcl").join(format!("{:08x}", xbe.title_id));
    // Extra drives named on the command line (`--mount C=folder`): a game folder as another
    // drive, read-only with writes going to the overlay. Used to run the dashboard from the
    // folder that holds its files as C:.
    let extra_mounts: Vec<(char, PathBuf)> = std::env::var("XBCL_MOUNTS").unwrap_or_default().split(';').filter_map(|m| m.split_once('=')).filter_map(|(l, p)| Some((l.chars().next()?.to_ascii_uppercase(), PathBuf::from(p)))).collect();
    // The overlay folders have to exist: an empty E: drive must still have a root to open.
    for sub in ["d", "e", "c", "x", "y", "z"] {
        let _ = std::fs::create_dir_all(overlay.join(sub));
    }
    match disc {
        Some(disc) => kernel.vfs.mount_disc('D', disc, overlay.join("d")),
        None => kernel.vfs.mount('D', Some(game_dir), overlay.join("d")),
    }
    kernel.vfs.mount('E', None, overlay.join("e"));
    for drive in ['C', 'X', 'Y', 'Z'] {
        kernel.vfs.mount(drive, None, overlay.join(drive.to_ascii_lowercase().to_string()));
    }
    for (letter, folder) in &extra_mounts {
        kernel.vfs.mount(*letter, Some(folder.clone()), overlay.join(letter.to_ascii_lowercase().to_string()));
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
                // The rest of the data the kernel exports. Values are those of an ordinary retail
                // console with the dashboard installed; a few are made up (marked).
                let ansi = |mem: &mut HostMemory, text: &str| {
                    xbcl_xbox::GuestMemory::write(mem, block + 16, text.as_bytes());
                    xbcl_xbox::GuestMemory::write_u16(mem, block, text.len() as u16);
                    xbcl_xbox::GuestMemory::write_u16(mem, block + 2, text.len() as u16 + 1);
                    xbcl_xbox::GuestMemory::write_u32(mem, block + 4, block + 16);
                };
                match e.name {
                    "XboxKrnlVersion" => {
                        for (i, v) in [1u16, 0, 5960, 1].iter().enumerate() {
                            xbcl_xbox::GuestMemory::write_u16(&mut mem, block + 2 * i as u32, *v);
                        }
                    }
                    // flags, GPU revision (A2), MCP revision (D4)
                    "XboxHardwareInfo" => {
                        xbcl_xbox::GuestMemory::write_u32(&mut mem, block, 0x20);
                        xbcl_xbox::GuestMemory::write(&mut mem, block + 4, &[0xA2, 0xD4, 0, 0]);
                    }
                    "XeImageFileName" => ansi(&mut mem, "\\Device\\Harddisk0\\Partition2\\xboxdash.xbe"),
                    "HalDiskModelNumber" => ansi(&mut mem, "XBCL VIRTUAL DISK"),
                    "HalDiskSerialNumber" => ansi(&mut mem, "XBCL0000000000000001"),
                    _ => {}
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
        // Windows sleeps in steps of about 15 ms, so counting wakeups would run the clock more than ten
        // times slow; the value is taken from the real elapsed time instead (one tick per millisecond).
        let started = std::time::Instant::now();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(1));
            // SAFETY: `at` is our own committed block; a racy 32-bit write is how the real one works.
            unsafe { (at as usize as *mut u32).write_volatile(started.elapsed().as_millis() as u32) };
        });
    }

    // The TLS template, if the game has one.
    let tls_template = (xbe.tls_addr != 0).then(|| {
        let r = |o: u32| xbcl_xbox::GuestMemory::read_u32(&mem, xbe.tls_addr + o).unwrap_or(0);
        (r(0), r(4), r(16))
    });
    // The instruction decoder builds big lookup tables the first time it is used,
    // and in a debug build that takes far more than a game thread's 1 MB of
    // stack (the first GPU access would then overflow it). Do that once now, on a
    // thread with plenty of room; the tables are shared by every later decode.
    std::thread::Builder::new()
        .stack_size(64 * MB)
        .spawn(|| {
            let mut regs = crate::mmio::Regs::default();
            let mut sink = NullDevice;
            let _ = crate::mmio::emulate(&[0x90], &mut regs, 0, &mut sink);
        })
        .map_err(|e| format!("couldn't start the warm-up thread: {e}"))?
        .join()
        .map_err(|_| "the instruction decoder failed to start".to_string())?;
    // Timers and DPCs are only checked when the kernel is called, and a game spinning in
    // its own code (waiting for a timer's DPC to set a flag, say) never calls it. So a
    // background beat does the checking every millisecond.
        // Scripted button presses for testing without a controller: `--press start@3,a@6` presses
    // Start at 3 s and A at 6 s, each held for a third of a second.
    if let Some(script) = std::env::var_os("XBCL_PRESS") {
        let script = script.to_string_lossy().into_owned();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let mut presses: Vec<(f32, String)> = script.split(',').filter_map(|p| p.split_once('@')).filter_map(|(b, t)| Some((t.parse().ok()?, b.to_string()))).collect();
            presses.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (at, button) in presses {
                let wait = Duration::from_secs_f32(at).saturating_sub(started.elapsed());
                std::thread::sleep(wait);
                let mut pad = xbcl_xbox::usb::Pad::default();
                match button.as_str() {
                    "up" => pad.buttons |= 0x01,
                    "down" => pad.buttons |= 0x02,
                    "left" => pad.buttons |= 0x04,
                    "right" => pad.buttons |= 0x08,
                    "start" => pad.buttons |= 0x10,
                    "back" => pad.buttons |= 0x20,
                    "a" => pad.analog[0] = 255,
                    "b" => pad.analog[1] = 255,
                    "x" => pad.analog[2] = 255,
                    "y" => pad.analog[3] = 255,
                    _ => {}
                }
                rt().peripherals.lock().unwrap_or_else(|e| e.into_inner()).set_pad(pad);
                std::thread::sleep(Duration::from_millis(350));
                rt().peripherals.lock().unwrap_or_else(|e| e.into_inner()).set_pad(xbcl_xbox::usb::Pad::default());
            }
        });
    }
    // 5. Go.
    install_crash_handler();
    let runtime = Runtime {
        shared: SharedKernel::new(kernel, HostMemory),
        gates: Mutex::new(HashMap::new()),
        stop: Mutex::new(None),
        stop_changed: Condvar::new(),
        recent: Mutex::new(VecDeque::new()),
        failures: Mutex::new(Vec::new()),
        links: Mutex::new(Vec::new()),
        thread_doing: Mutex::new(HashMap::new()),
        native_ids: Mutex::new(HashMap::new()),
        calls: AtomicU64::new(0),
        failed_total: AtomicU64::new(0),
        opened_total: AtomicU64::new(0),
        next_dpc_id: AtomicU32::new(0x1000),
        tls_template,
        gpu: Mutex::new(xbcl_xbox::nv2a::Nv2a::new()),
        tls_index_addr: if xbe.tls_addr != 0 { xbcl_xbox::GuestMemory::read_u32(&mem, xbe.tls_addr + 8).unwrap_or(0) } else { 0 },
        ports: Mutex::new(xbcl_xbox::ports::Ports::new()),
        peripherals: Mutex::new({
            let mut hw = xbcl_xbox::peripherals::Peripherals::new();
            hw.set_identity_ranges(identity.clone());
            hw
        }),
        last_gpu_eip: AtomicU32::new(0),
        last_periph_eip: AtomicU32::new(0),
        gpu_sample: Mutex::new(Vec::new()),
        gpu_sample_counter: AtomicU32::new(0),
        regions: vec![("game image", xbe.base_addr, xbe.base_addr + image.len() as u32), ("kernel pool", pool.0, pool.1), ("virtual memory", virtual_range.0, virtual_range.1), ("console RAM", contiguous.0, contiguous.1)],
    };
    RUNTIME.set(runtime).map_err(|_| "the runner can only run one game per process")?;
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(1));
        if REPORTING.load(Ordering::Relaxed) {
            return;
        }
        rt().shared.with(|k, mem| k.expire_timers(mem));
        rt().pump_events();
    });
    // The display's vertical blank, 60 times a second. A real chip signals it with an
    // interrupt; if the game has registered a handler for the chip's interrupt line
    // and enabled this one, call the handler (on its own thread, as hardware would
    // interrupt the running code). Games wait on this to pace their frames.
    std::thread::Builder::new()
        .stack_size(GUEST_STACK)
        .spawn(|| {
            CURRENT.with(|c| c.set(0x3000));
            precommit_stack();
            let Ok(view) = create_thread_block(0) else { return };
            install_view(view);
            loop {
                std::thread::sleep(Duration::from_millis(16));
                if REPORTING.load(Ordering::Relaxed) {
                    return;
                }
                if std::env::var_os("XBCL_NO_VBLANK").is_some() {
                    continue;
                }
                let asserted = rt().gpu.lock().unwrap_or_else(|e| e.into_inner()).vblank();
                if !asserted {
                    continue;
                }
                call_isrs(GPU_VECTOR);
            }
        })
        .map_err(|e| format!("couldn't start the interrupt thread: {e}"))?;
    // The USB controllers: every millisecond they walk the transfer lists the game built and raise
    // their interrupt when something finished.
    std::thread::Builder::new()
        .stack_size(GUEST_STACK)
        .spawn(|| {
            CURRENT.with(|c| c.set(0x3001));
            precommit_stack();
            let Ok(view) = create_thread_block(0) else { return };
            install_view(view);
            loop {
                std::thread::sleep(Duration::from_millis(1));
                if REPORTING.load(Ordering::Relaxed) {
                    return;
                }
                let (asserted, audio, apu) = {
                    let mut hw = rt().peripherals.lock().unwrap_or_else(|e| e.into_inner());
                    let usb = hw.process_usb(&mut HostMemory);
                    (usb, hw.process_audio(&mut HostMemory), hw.process_apu())
                };
                if audio {
                    call_isrs(AUDIO_VECTOR);
                }
                if apu {
                    call_isrs(APU_VECTOR);
                }
                if asserted[0] {
                    call_isrs(USB0_VECTOR);
                }
                if asserted[1] {
                    call_isrs(USB1_VECTOR);
                }
            }
        })
        .map_err(|e| format!("couldn't start the USB thread: {e}"))?;
    spawn_guest_thread(ThreadSpec { id: 1, start_routine: xbe.entry_point, context: 0, system_routine: 0, tls_size: 0, suspended: false }, true);

    // 6. Wait for it to end, or for the time to run out.
    let rt = rt();
    // With `--window` the picture is shown live and the keyboard drives the pad; the run lasts until
    // the window is closed (or the game stops, or the time limit passes).
    if std::env::var_os("XBCL_WINDOW").is_some() {
        let started = std::time::Instant::now();
        crate::window::run(
            "XBCL",
            |raw| {
                let display = rt.shared.with(|k, _| k.display).map(|d| (d.frame_buffer, d.pitch));
                rt.gpu.try_lock().ok().and_then(|g| if raw { g.kelvin.presented.clone().or_else(|| g.frame(&HostMemory, display)) } else { g.frame(&HostMemory, display) })
            },
            |pad| rt.peripherals.lock().unwrap_or_else(|e| e.into_inner()).set_pad(pad),
            || rt.stop.lock().unwrap_or_else(|e| e.into_inner()).is_some() || started.elapsed() >= Duration::from_secs(seconds),
            || stats_lines(rt),
        );
        rt.stop(Stop::Closed);
    }
    let rt = RUNTIME.get().expect("runtime");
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
        Some(Stop::Closed) => {
            let _ = writeln!(out, "Result: the window was closed");
        }
        Some(Stop::Crashed(why)) => {
            let _ = writeln!(out, "Result: {why}");
        }
    }
    let neutralised = crate::library::NEUTRALISED.load(Ordering::Relaxed);
    if neutralised > 0 {
        let _ = writeln!(out, "Library HLE: {neutralised} DirectSound wait-for-the-audio-chip loops skipped (audio is silent)");
    }
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("report: sampling threads"); }
    // Where is each thread right now? Pause it briefly and read its instruction pointer.
    {
        let ids: Vec<(u32, u32)> = rt.native_ids.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(&a, &b)| (a, b)).collect();
        // Pausing a thread that happens to be inside the allocator or a lock can wedge the report,
        // so this is opt-in: set XBCL_SAMPLE=1.
        let sampling = std::env::var_os("XBCL_SAMPLE").is_some();
        for (guest, native) in ids.into_iter().filter(|_| sampling) {
            let count: usize = std::env::var("XBCL_SAMPLE").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 1).unwrap_or(5);
            let samples: Vec<u32> = (0..count).filter_map(|_| { let s = sample_eip(native); std::thread::sleep(Duration::from_millis(7)); s }).collect();
            if !samples.is_empty() {
                if let Some(r) = sample_regs(native) {
                    let mem = HostMemory;
                    let peek = |a: u32| xbcl_xbox::GuestMemory::read_u32(&mem, a).map_or("?".to_string(), |v| format!("{v:#x}"));
                    // The top of the stack, with anything that points into the game image or a module named:
                    // the return addresses show who called whatever the thread is sitting in.
                    let esp = r[49];
                    let words: Vec<String> = (0..48).filter_map(|i| xbcl_xbox::GuestMemory::read_u32(&mem, esp.wrapping_add(i * 4))).filter(|w| rt.regions.iter().any(|(n, s, e)| n.contains("game image") && w >= s && w < e)).map(|w| rt.where_is(w)).collect();
                    let _ = writeln!(out, "  t{guest} stack (game-image addresses): {}", words.join(", "));
                    let _ = writeln!(out, "  t{guest} regs: eax={:#x} ecx={:#x} edx={:#x} esi={:#x} edi={:#x}; [edx]={} [esi]={} [esi+0x30]={} [esi+0x34]={}", r[44], r[43], r[42], r[40], r[39], peek(r[42]), peek(r[40]), peek(r[40].wrapping_add(0x30)), peek(r[40].wrapping_add(0x34)));
                }
                let _ = writeln!(out, "Thread t{guest} instruction pointer samples: {}", samples.iter().map(|e| rt.where_is(*e)).collect::<Vec<_>>().join(", "));
            }
        }
    }
    // `XBCL_DUMP=0xADDR:COUNT` prints COUNT 32-bit words of guest memory at the end of the run.
    if let Ok(spec) = std::env::var("XBCL_DUMP") {
        if let Some((a, n)) = spec.split_once(':') {
            let at = u32::from_str_radix(a.trim_start_matches("0x"), 16).unwrap_or(0);
            let n: u32 = n.parse().unwrap_or(16);
            let mem = HostMemory;
            let words: Vec<String> = (0..n).map(|i| xbcl_xbox::GuestMemory::read_u32(&mem, at.wrapping_add(i * 4)).map_or("?".into(), |w| format!("{w:08x}"))).collect();
            let _ = writeln!(out, "Memory at {at:#x}: {}", words.join(" "));
        }
    }
    // `XBCL_REGS=0xLO-0xHI` lists the graphics chip's registers in that range (offsets from its base).
    if let Ok(spec) = std::env::var("XBCL_REGS") {
        if let Some((lo, hi)) = spec.split_once('-') {
            let p = |t: &str| u32::from_str_radix(t.trim_start_matches("0x"), 16).unwrap_or(0);
            let regs = rt.gpu.lock().unwrap_or_else(|e| e.into_inner()).registers_between(p(lo), p(hi));
            let _ = writeln!(out, "Chip registers {spec}: {}", regs.iter().map(|(o, v)| format!("{o:#x}={v:#x}")).collect::<Vec<_>>().join(" "));
        }
    }
    if let Some(hot) = HOT_GPU_EIPS.get() {
        let map = hot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = map.as_ref() {
            let mut v: Vec<(u32, u64)> = map.iter().map(|(&a, &n)| (a, n)).collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            for (a, _) in v.iter().take(3) {
                if let Some(c) = HOT_CALLERS.lock().unwrap_or_else(|e| e.into_inner()).get(a) {
                    let _ = writeln!(out, "  chip access at {a:#x}: stack code addresses {}", c.iter().map(|x| format!("{x:#x}")).collect::<Vec<_>>().join(" "));
                }
            }
            let _ = writeln!(out, "Game instructions touching the chip most: {}", v.iter().take(8).map(|(a, n)| format!("{} x{n}", rt.where_is(*a))).collect::<Vec<_>>().join(", "));
        }
    }
    if let Some(file) = dump_frame {
        // Also the whole last render target, at full size and unfiltered, next to it.
        {
            let g = rt.gpu.lock().unwrap_or_else(|e| e.into_inner());
            let (off, tp, w, h) = g.kelvin.last_target;
            if let Some(big) = g.kelvin.read_frame_as(&HostMemory, xbcl_xbox::kelvin::ColorFormat::A8R8G8B8, off, tp, w, h) {
                let mut p = file.to_path_buf();
                p.set_extension("full.png");
                let _ = std::fs::write(p, crate::png::encode_rgba(big.width, big.height, &big.rgba));
            }
        }
        let display = rt.shared.with(|k, _| k.display).map(|d| (d.frame_buffer, d.pitch));
        let frame = rt.gpu.lock().unwrap_or_else(|e| e.into_inner()).frame(&HostMemory, display);
        match frame {
            Some(f) => match std::fs::write(file, crate::png::encode_rgba(f.width, f.height, &f.rgba)) {
                Ok(()) => { let _ = writeln!(out, "Frame {}x{} written to {}", f.width, f.height, file.display()); }
                Err(e) => { let _ = writeln!(out, "Couldn't write the frame: {e}"); }
            },
            None => { let _ = writeln!(out, "No frame to write: the display isn't showing anything readable yet"); }
        }
    }
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("report: samples done"); }
    for line in stats_lines(rt) {
        let _ = writeln!(out, "Diagnostics: {line}");
    }
    let _ = writeln!(out, "Kernel calls made: {}", rt.calls.load(Ordering::Relaxed));
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("locking gpu"); }
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("report: gpu section"); }
    'gpu: {
        // Try, don't wait: if a guest thread is stuck holding it, say so instead of hanging.
        let Some(gpu) = try_lock_for(&rt.gpu) else {
            let _ = writeln!(out, "GPU state: locked by a game thread that never let go");
            break 'gpu;
        };
        if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("got gpu"); }
        if gpu.accesses > 0 {
            let _ = writeln!(out, "GPU register accesses: {} (first {} shown)", gpu.accesses, gpu.trace.len().min(60));
            {
                let pb = rt.shared.with(|k, _| k.pushbuffer_guess);
                let mem = HostMemory;
                let words: Vec<String> = (0..24).map(|i| xbcl_xbox::GuestMemory::read_u32(&mem, pb + i * 4).map_or("?".into(), |v| format!("{v:x}"))).collect();
                let _ = writeln!(out, "  command buffer guess at {pb:#x}: {}", words.join(" "));
            }
            let _ = writeln!(out, "  3D engine: {} clears, {} draw calls ({} vertices); ignored methods (top): {}", gpu.kelvin.clears, gpu.kelvin.draw_calls, gpu.kelvin.vertices_seen, { let mut v: Vec<_> = gpu.kelvin.ignored.iter().collect(); v.sort_by_key(|(m, c)| (std::cmp::Reverse(**c), **m)); v.iter().take(80).map(|(m, c)| format!("{m:#x} x{c}")).collect::<Vec<_>>().join(", ") });
            let _ = writeln!(out, "  most recent GPU accesses: {}", gpu.recent.iter().map(|a| format!("{}{:#x}={:#x}", if a.write { "w" } else { "r" }, a.offset, a.value)).collect::<Vec<_>>().join(" "));
            let _ = writeln!(out, "  semaphore releases (offset,value): {:x?}", gpu.kelvin.semaphore_log);
            {
                let inst = rt.shared.with(|k, _| k.gpu_instance_memory);
                let ramht = gpu.ramht_register();
                let mem = HostMemory;
                let _ = (inst, &mem);
                let words = gpu.pramin_words(((ramht >> 12) & 0x1F) << 12, 24);
                let _ = writeln!(out, "  instance memory {inst:#x}, RAMHT register {ramht:#x}, table words: {}", words.join(" "));
            }
            let _ = writeln!(out, "  bounding-box pixels per colour surface: {:x?}", gpu.kelvin.pixels_by_surface);
            {
                let mem = HostMemory;
                let (w, h) = gpu.kelvin.size();
                if let Some(f) = gpu.kelvin.read_frame(&mem, gpu.kelvin.color_offset, gpu.kelvin.pitch, w, h) {
                    let lit = f.rgba.chunks_exact(4).filter(|p| p[..3] != [0, 0, 0]).count();
                    let _ = writeln!(out, "  render target {w}x{h}: {lit} non-black pixels of {}", w * h);
                } else {
                    let _ = writeln!(out, "  render target unreadable: {w}x{h} offset {:#x} pitch {}", gpu.kelvin.color_offset, gpu.kelvin.pitch);
                }
            }
            let _ = writeln!(out, "  texture formats sampled (format, supported): {:x?}", gpu.kelvin.formats_sampled.borrow());
            let _ = writeln!(out, "  last primitive runs (minx,miny,maxx,maxy,verts,prim): {:.0?}", gpu.kelvin.recent_runs);
            {
                let mut v: Vec<_> = gpu.kelvin.combiner_use.iter().collect();
                v.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
                for (k, n) in v.iter().take(4) {
                    let _ = writeln!(out, "  combiner (stages, color_icw, color_ocw, alpha_icw, alpha_ocw, final0, final1) x{n} pixels: {k}");
                }
            }
            let _ = writeln!(out, "  image blits: {}", gpu.blits);
            let _ = writeln!(out, "  copy-engine copies: {}", gpu.copies);
            let _ = writeln!(out, "  display start addresses written: {:x?}", gpu.display_starts);
            let mut by_class: Vec<_> = gpu.class_methods.iter().filter(|((c, _), _)| *c != 0x97).collect();
            by_class.sort();
            let _ = writeln!(out, "  non-3D engine methods (class, method): {}", by_class.iter().map(|((c, m), n)| format!("{c:#x}:{m:#x} x{n}")).collect::<Vec<_>>().join(", "));
            let _ = writeln!(out, "  triangles drawn {}, skipped {} (behind camera {}, degenerate {}, off-screen {})", gpu.kelvin.triangles_drawn, gpu.kelvin.triangles_skipped, gpu.kelvin.skipped_behind, gpu.kelvin.skipped_degenerate, gpu.kelvin.skipped_offscreen);
            if !gpu.kelvin.methods_before_first_draw.is_empty() {
                let _ = writeln!(out, "  methods before the first draw: {}", gpu.kelvin.methods_before_first_draw.iter().map(|(m, d)| format!("{m:x}={d:x}")).collect::<Vec<_>>().join(" "));
            }
            if let Some(b) = &gpu.kelvin.first_behind {
                let _ = writeln!(out, "  first triangle skipped as behind the camera: {b}");
            }
            if let Some(d) = &gpu.kelvin.first_draw {
                let _ = writeln!(out, "  first draw: {d}");
            }
            let _ = writeln!(out, "  command-buffer kicks: {} (last PUT per channel with any: {:?})", gpu.kick_count, gpu.last_put.iter().enumerate().filter(|(_, p)| **p != 0).collect::<Vec<_>>());
            let _ = writeln!(out, "  last GPU access came from eip={:#x}", rt.last_gpu_eip.load(Ordering::Relaxed));
            let _ = writeln!(out, "  stack at a recent GPU access: {:x?}", rt.gpu_sample.lock().unwrap_or_else(|e| e.into_inner()));
            let _ = writeln!(out, "  busiest registers: {}", gpu.busiest(6).iter().map(|(o, c)| format!("{o:#08x} x{c}")).collect::<Vec<_>>().join(", "));
            let mut methods: Vec<_> = gpu.method_counts.iter().collect();
            methods.sort_by_key(|(m, c)| (std::cmp::Reverse(**c), **m));
            let _ = writeln!(out, "  command-buffer methods run: {}", methods.iter().take(10).map(|(m, c)| format!("{m:#x} x{c}")).collect::<Vec<_>>().join(", "));
            for (ch, m, d) in gpu.commands.iter().take(40) {
                let _ = writeln!(out, "  cmd ch{ch} sub{} method {:#x} data {d:#x}", m >> 16, m & 0xFFFF);
            }
            for a in gpu.trace.iter().take(60) {
                let _ = writeln!(out, "  {} {:#08x} ({} byte{}) {:#x}", if a.write { "write" } else { "read " }, a.offset, a.size, if a.size == 1 { "" } else { "s" }, a.value);
            }
        }
    }
    {
        if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("report: other hardware"); }
        if let Some(hw) = try_lock_for(&rt.peripherals) {
            if hw.accesses > 0 {
                for (i, hc) in hw.usb.iter().enumerate() {
                if !hc.requests.is_empty() {
                    let _ = writeln!(out, "USB controller {i}: {} transfers, {} done batches, interrupt status {:#x} enable {:#x} control {:#x}, control requests:", hc.transfers, hc.done_batches, hc.interrupt_status, hc.interrupt_enable, hc.control);
                    for r in hc.requests.iter().take(40) {
                        let _ = writeln!(out, "    {r}");
                    }
                }
            }
            let _ = writeln!(out, "Audio engine: {} ms run; PCM out (list, index, last, status, control) = {:x?}", hw.audio_ticks, hw.audio_state());
            let _ = writeln!(out, "Other hardware register accesses: {}", hw.accesses);
                let _ = writeln!(out, "  last access came from eip={:#x}", rt.last_periph_eip.load(Ordering::Relaxed));
                let _ = writeln!(out, "  most recent: {}", hw.recent.iter().map(|a| format!("{}{:#x}={:#x}", if a.write { "w" } else { "r" }, a.addr, a.value)).collect::<Vec<_>>().join(" "));
                let _ = writeln!(out, "  busiest: {}", hw.busiest(5).iter().map(|(a, c)| format!("{a:#x} x{c}")).collect::<Vec<_>>().join(", "));
                for a in hw.trace.iter().take(30) {
                    let _ = writeln!(out, "  {} {:#010x} ({} byte{}) {:#x}", if a.write { "write" } else { "read " }, a.addr, a.size, if a.size == 1 { "" } else { "s" }, a.value);
                }
                if std::env::var_os("XBCL_APU_TRACE").is_some() {
                    for a in &hw.apu_trace {
                        let _ = writeln!(out, "APU {} {:#010x} {:#x}", if a.write { "w" } else { "r" }, a.addr, a.value);
                    }
                }
            }
        }
    }
    {
        let Some(ports) = try_lock_for(&rt.ports) else { return Ok(out) };
        if ports.accesses > 0 {
            let _ = writeln!(out, "I/O port accesses: {}", ports.accesses);
            for a in ports.trace.iter().take(30) {
                let _ = writeln!(out, "  {} port {:#06x} ({} byte{}) {:#x}", if a.write { "out" } else { "in " }, a.port, a.size, if a.size == 1 { "" } else { "s" }, a.value);
            }
        }
    }
    if std::env::var_os("XBCL_DEBUG").is_some() { eprintln!("reading kernel state"); }
    let ints = rt.shared.with(|k, _| k.interrupts.clone());
    let _ = writeln!(out, "Interrupts registered (vector, routine, connected): {}", ints.iter().map(|i| format!("{:#x}/{:#x}/{}", i.vector, i.routine, i.connected)).collect::<Vec<_>>().join(", "));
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
    {
        let f = rt.failures.lock().unwrap_or_else(|e| e.into_inner());
        if !f.is_empty() {
            let _ = writeln!(out, "Kernel calls that failed:");
            for line in f.iter() {
                let _ = writeln!(out, "  {line}");
            }
        }
    }
    {
        let t = rt.thread_doing.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids: Vec<_> = t.keys().copied().collect();
        ids.sort();
        let _ = writeln!(out, "Threads:");
        for id in ids {
            let _ = writeln!(out, "  t{id}: {}", t[&id]);
        }
    }
    {
        let l = rt.links.lock().unwrap_or_else(|e| e.into_inner());
        if !l.is_empty() {
            let _ = writeln!(out, "Symbolic links created:");
            for line in l.iter() {
                let _ = writeln!(out, "  {line}");
            }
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
    // A fault inside the handler itself would re-enter it, and so on until the
    // stack runs out. Count the nesting and stop it early with a clear message.
    thread_local! { static DEPTH: Cell<u32> = const { Cell::new(0) }; }
    let depth = DEPTH.with(|d| { d.set(d.get() + 1); d.get() });
    if depth > 3 && RUNTIME.get().is_some() {
        let rec = &*(*info).record;
        rt().stop(Stop::Crashed(format!("the crash handler faulted inside itself: exception {:#x} at {:#x} (params {:#x?})", rec.code, rec.address, &rec.parameters[..rec.parameter_count.min(4) as usize])));
        park_forever();
    }
    let result = on_exception_inner(info);
    DEPTH.with(|d| d.set(d.get() - 1));
    result
}

unsafe fn on_exception_inner(info: *const ExceptionPointers) -> i32 {
    const CONTINUE_SEARCH: i32 = 0;
    let (rec, ctx) = (&*(*info).record, (*info).context);
    // Ignore the harmless ones (debugger breakpoints, C++ throws and the like).
    let fatal = matches!(rec.code, 0xC000_0005 | 0xC000_001D | 0xC000_0096 | 0xC000_0094 | 0xC000_00FD | 0xC000_0006);
    if !fatal && RUNTIME.get().is_some() {
        // Not one we act on, but worth a line in the report: it is the first sign of trouble.
        rt().note(format!("(exception {:#x} at {:#x} passed to Windows)", rec.code, rec.address));
    }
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
    if rec.code == 0xC000_0005 && matches!(rec.parameters[0], 0 | 1) && xbcl_xbox::peripherals::is_peripheral_address(rec.parameters[1] as u32) {
        let mut regs = Regs { gp: [reg(5), reg(4), reg(3), reg(2), reg(10), reg(6), reg(1), reg(0)], eip, eflags: reg(9) };
        let mut code = [0u8; 15];
        let mem = HostMemory;
        if xbcl_xbox::GuestMemory::read(&mem, eip, &mut code) {
            let done = {
                let mut hw = rt().peripherals.lock().unwrap_or_else(|e| e.into_inner());
                emulate(&code, &mut regs, rec.parameters[1] as u32, &mut *hw).is_ok()
            };
            if done {
                rt().last_periph_eip.store(eip, Ordering::Relaxed);
                let out = ctx as *mut u32;
                for (slot, v) in [(5, regs.gp[0]), (4, regs.gp[1]), (3, regs.gp[2]), (2, regs.gp[3]), (0, regs.gp[7]), (1, regs.gp[6]), (7, regs.eip), (9, regs.eflags)] {
                    out.add(CTX_EDI + slot).write(v);
                }
                to_xbox();
                return -1;
            }
        }
    }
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
                {
                    // Which game instructions touch the chip most (a histogram for the report).
                    static HOT: std::sync::Mutex<Option<HashMap<u32, u64>>> = std::sync::Mutex::new(None);
                    let hits = {
                        let mut g = HOT.lock().unwrap_or_else(|e| e.into_inner());
                        let n = g.get_or_insert_with(HashMap::new).entry(eip).or_insert(0);
                        *n += 1;
                        *n
                    };
                    if hits % 20_000 == 1 {
                        // Who called: stack words that point into the game's code.
                        let mem = HostMemory;
                        let callers: Vec<u32> = (0..64).filter_map(|i| xbcl_xbox::GuestMemory::read_u32(&mem, esp.wrapping_add(i * 4))).filter(|w| (0x11000..0x200000).contains(w)).take(10).collect();
                        HOT_CALLERS.lock().unwrap_or_else(|e| e.into_inner()).insert(eip, callers);
                    }
                    HOT_GPU_EIPS.get_or_init(|| &HOT);
                }
                if rt().gpu_sample_counter.fetch_add(1, Ordering::Relaxed) % 4096 == 0 {
                    let mem = HostMemory;
                    let words: Vec<u32> = (0..24).filter_map(|i| xbcl_xbox::GuestMemory::read_u32(&mem, esp.wrapping_add(i * 4))).collect();
                    *rt().gpu_sample.lock().unwrap_or_else(|e| e.into_inner()) = words;
                }
                if rec.parameters[0] == 1 {
                    // A write may have been the game kicking its command buffer.
                    // The chip's command-buffer positions turned out to be physical addresses
                    // (the buffer's DMA object covers all of RAM), so they are offsets from the
                    // start of the RAM window.
                    let instance = rt().shared.with(|k, _| k.gpu_instance_memory);
                    let mut gpu = rt().gpu.lock().unwrap_or_else(|e| e.into_inner());
                    gpu.instance_memory = instance;
                    let guess = rt().shared.with(|k, _| k.pushbuffer_guess);
                    if guess >= 0x8000_0000 {
                        gpu.initial_get = guess - 0x8000_0000;
                    }
                    gpu.execute(&mut HostMemory, 0x8000_0000);
                }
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
    let tebp = teb();
    let (stack_base, stack_limit, stack_dealloc) = (((tebp + 4) as *const u32).read(), ((tebp + 8) as *const u32).read(), ((tebp + 0xE0C) as *const u32).read());
    // Look through the next few KB of stack for return addresses into this program, as RVAs
    // (a poor man's backtrace: which of our functions is calling which).
    let mut module = 0isize;
    GetModuleHandleExA(0x6, eip as usize as *const u8, &mut module);
    let mut chain = Vec::new();
    if module != 0 {
        let mut at = esp;
        while chain.len() < 24 && at < esp.saturating_add(0x4000) {
            if let Some(v) = xbcl_xbox::GuestMemory::read_u32(&mem, at) {
                if (v as isize) > module && (v as isize) < module + 0x200000 && chain.last() != Some(&(v - module as u32)) {
                    chain.push(v - module as u32);
                }
            }
            at += 4;
        }
    }
    let tls_index = xbcl_xbox::GuestMemory::read_u32(&mem, rt().tls_index_addr);
    let stack_extra = format!("  tls index variable at {:#x} = {:x?}\n  return addresses (RVA) found on the stack: {chain:#x?}\n  thread stack: base {stack_base:#x}, committed down to {stack_limit:#x}, reserved down to {stack_dealloc:#x}", rt().tls_index_addr, tls_index);
    let stack: Vec<String> = (0..12).map(|i| xbcl_xbox::GuestMemory::read_u32(&mem, esp.wrapping_add(i * 4)).map_or("?".into(), |v| format!("{v:#x}"))).collect();
    let bytes = if have { code.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ") } else { "?".into() };
    rt().stop(Stop::Crashed(format!(
        "game code crashed: {what}{gpu_note}\n  eip is in {}\n  esp is in {}\n  at eip={eip:#010x}  bytes: {bytes}\n  eax={eax:#x} ebx={ebx:#x} ecx={ecx:#x} edx={edx:#x} esi={esi:#x} edi={edi:#x} ebp={ebp:#x} esp={esp:#x}\n  stack: {}\n{}"
    , rt().where_is(eip), rt().where_is(esp), stack.join(" "), stack_extra)));
    park_forever()
}

pub(crate) fn install_crash_handler() {
    // SAFETY: registers a handler for this process's lifetime.
    unsafe {
        AddVectoredExceptionHandler(1, on_exception);
    }
}

/// Touches every page of this thread's stack so Windows has committed them all.
///
/// Windows grows a stack on demand: touching the guard page makes the kernel
/// commit one more. It decides what counts as "inside the stack" from the
/// thread block's stack-base field, which game code borrows (see below), so a
/// game that runs deep would get a bogus stack overflow. Doing the growing up
/// front, while the thread block is still intact, avoids that.
fn precommit_stack() {
    let teb = teb();
    // SAFETY: reads this thread's own TEB (+0xE0C is DeallocationStack, the
    // lowest address of the reservation) and touches stack pages below the
    // current stack pointer, which nothing is using.
    unsafe {
        let lowest = ((teb + 0xE0C) as *const usize).read();
        let here = &lowest as *const usize as usize;
        let mut page = (here & !0xFFF).saturating_sub(0x1000);
        // Stop short of the very bottom: the last few pages are the guard
        // zone Windows keeps for handling a real overflow.
        while page > lowest + 0x20000 {
            (page as *mut u8).write_volatile(0);
            page -= 0x1000;
        }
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
//   fs:[0x58]  "a deferred call is running" flag inside the processor block (Windows: a
//              Win32 reserved slot). DirectSound checks it before allocating memory
//              and refuses if it is non-zero, so it has to read 0.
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

const SLOTS: [usize; 6] = [0x04, 0x1C, 0x20, 0x24, 0x28, 0x58];

type View = [u32; 6];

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
    if let Some(rt) = RUNTIME.get() {
        rt.native_ids.lock().unwrap_or_else(|e| e.into_inner()).insert(CURRENT.with(Cell::get), windows[3]);
    }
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
    let tls_table = block + 0xC00;
    mem.write_u32(thread_object + 0x28, tls);
    // Programs differ in the TLS index they carry (0xFFFFFFFB in one, other values in others), so
    // every slot around the table pointer holds the pointer: whichever index is read finds it.
    for slot in 0..256u32 {
        mem.write_u32(tls_table - 0x400 + 4 * slot, tls);
    }
    mem.write_u32(block + 0x28, thread_object);
    Ok([tls_table, 0, block + 0x28, 0, thread_object, 0])
}

/// Lets the GPU model answer the instruction emulator's reads and writes.
impl Device for xbcl_xbox::nv2a::Nv2a {
    fn read(&mut self, addr: u32, size: u8) -> u32 {
        xbcl_xbox::nv2a::Nv2a::read(self, addr, size)
    }
    fn write(&mut self, addr: u32, size: u8, value: u32) {
        xbcl_xbox::nv2a::Nv2a::write(self, addr, size, value)
    }
    fn ram_read(&mut self, addr: u32, size: u8) -> Option<u32> {
        host_ram_read(addr, size)
    }
    fn ram_write(&mut self, addr: u32, size: u8, value: u32) -> bool {
        host_ram_write(addr, size, value)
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

/// A device that ignores everything, for the decoder warm-up.
struct NullDevice;
impl Device for NullDevice {
    fn read(&mut self, _: u32, _: u8) -> u32 {
        0
    }
    fn write(&mut self, _: u32, _: u8, _: u32) {}
}

impl Device for xbcl_xbox::peripherals::Peripherals {
    fn read(&mut self, addr: u32, size: u8) -> u32 {
        xbcl_xbox::peripherals::Peripherals::read(self, addr, size)
    }
    fn write(&mut self, addr: u32, size: u8, value: u32) {
        xbcl_xbox::peripherals::Peripherals::write(self, addr, size, value)
    }
    fn ram_read(&mut self, addr: u32, size: u8) -> Option<u32> {
        host_ram_read(addr, size)
    }
    fn ram_write(&mut self, addr: u32, size: u8, value: u32) -> bool {
        host_ram_write(addr, size, value)
    }
}

/// The game's own memory, for the plain side of a block copy into a device.
fn host_ram_read(addr: u32, size: u8) -> Option<u32> {
    let mut b = [0u8; 4];
    xbcl_xbox::GuestMemory::read(&HostMemory, addr, &mut b[..usize::from(size)]).then(|| u32::from_le_bytes(b))
}

fn host_ram_write(addr: u32, size: u8, value: u32) -> bool {
    xbcl_xbox::GuestMemory::write(&mut HostMemory, addr, &value.to_le_bytes()[..usize::from(size)])
}

/// The statistics and diagnostics lines the player logs once a second (and the report prints at the end).
fn stats_lines(rt: &Runtime) -> Vec<String> {
        let mut lines = Vec::new();
        if let Ok(g) = rt.gpu.try_lock() {
            let (_, _, w, h) = g.kelvin.last_target;
            let runs: Vec<String> = g.kelvin.recent_runs.iter().rev().take(6).map(|r| format!("[{:.0},{:.0}..{:.0},{:.0} n{} blend={} rgba=({:.2},{:.2},{:.2},{:.2})]", r.0, r.1, r.2, r.3, r.4, r.6, r.7[0], r.7[1], r.7[2], r.7[3])).collect();
            let mut ign: Vec<_> = g.kelvin.ignored.iter().collect();
            ign.sort_by_key(|(m, c)| (std::cmp::Reverse(**c), **m));
            lines.push(format!("ignored 3D methods (top): {}", ign.iter().take(14).map(|(m, c)| format!("{m:#x}x{c}")).collect::<Vec<_>>().join(" ")));
            lines.push(format!("primitive types drawn: {:?}", g.kelvin.primitives_seen));
            lines.push(format!("draws (newest first): {}", runs.join(" ")));
            lines.push(format!("last semaphore releases (offset, value): {:x?}; total {}", &g.kelvin.semaphore_log[g.kelvin.semaphore_log.len().saturating_sub(6)..], g.kelvin.semaphore_log.len()));
            {
                let mut distinct: Vec<(u32, usize, u32, u32)> = Vec::new();
                for (i, (o, v)) in g.kelvin.semaphore_log.iter().enumerate() {
                    match distinct.iter_mut().find(|d| d.0 == *o) {
                        Some(d) => { d.1 += 1; d.3 = *v; }
                        None => distinct.push((*o, 1, i as u32, *v)),
                    }
                }
                lines.push(format!("semaphore offsets used (offset, releases, first at release #, last value): {:x?}", distinct));
            }
            lines.push(format!("first semaphore outside RAM (channel, handle, object words, object offset): {:x?}", g.bad_semaphore));
            lines.push(format!("headers before the first suspiciously long run (header, offset): {:x?}", g.suspicious_headers));
            lines.push(format!("semaphore context handle {:#x} -> object words {:x?}", g.kelvin.semaphore_handle, g.dma_object_words(g.kelvin.semaphore_handle)));
            if let Some(t) = &g.kelvin.odd_offset_trail {
                lines.push(format!("run header {:#x}; methods leading to the first odd semaphore offset: {}", g.kelvin.odd_header, t.iter().map(|(m, d)| format!("{m:x}={d:x}")).collect::<Vec<_>>().join(" ")));
            }
            lines.push(format!("distinct long command headers (count>16): {:x?}", g.long_runs));
            lines.push(format!("kicks (channel, from, to): {}", g.kick_log.iter().map(|(c, f, t)| format!("{c}:{f:#x}..{t:#x}")).collect::<Vec<_>>().join(" ")));
            lines.push(format!("command stream: {} kicks, last PUT {:?}, GET reg {:#x}; {}", g.kick_count, g.last_put[0], g.reg(0x0080_0044), g.last_exec));
            lines.push(format!("gpu: {} triangles drawn ({} skipped, {} culled), {} draws, {} clears ({} depth, {} colour), target {w}x{h}", g.kelvin.triangles_drawn, g.kelvin.triangles_skipped, g.kelvin.skipped_culled, g.kelvin.draw_calls, g.kelvin.clears, g.kelvin.z_clears, g.kelvin.color_clears));
            lines.push(format!("gpu interrupts: {}", g.interrupt_state().iter().map(|(n, v)| format!("{n}={v:#x}")).collect::<Vec<_>>().join(" ")));
        }
        if crate::control::take_sample_request() {
            let ids: Vec<(u32, u32)> = rt.native_ids.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(&a, &b)| (a, b)).collect();
            for (guest, native) in ids {
                if let Some(r) = sample_regs(native) {
                    lines.push(format!("thread t{guest} is at {} (eax={:#x} ecx={:#x} edx={:#x} esi={:#x} edi={:#x})", rt.where_is(r[46]), r[44], r[43], r[42], r[40], r[39]));
                }
            }
        }
        let failed = rt.failed_total.load(Ordering::Relaxed);
        lines.push(format!("kernel: {} calls, {} failed", rt.calls.load(Ordering::Relaxed), failed));
        {
            let r = rt.recent.lock().unwrap_or_else(|e| e.into_inner());
            let tail: Vec<String> = r.iter().rev().take(14).map(|l| l.split('(').next().unwrap_or(l).to_string()).collect();
            lines.push(format!("latest calls (newest first): {}", tail.join(" ")));
        }
        {
            let t = rt.thread_doing.lock().unwrap_or_else(|e| e.into_inner());
            let mut ids: Vec<_> = t.keys().copied().filter(|i| *i < 0x1000).collect();
            ids.sort();
            lines.push(format!("threads: {}", ids.iter().map(|i| format!("t{i} {}", t[i])).collect::<Vec<_>>().join("; ")));
        }
    lines
}
