# Changelog

All notable changes to StreamIt are recorded here. Every change gets an
entry under **Unreleased** as it is made; when a release is cut, that section
is renamed to the release's version and date.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Sections: **Added**, **Changed**, **Fixed**, **Removed**, **Build**.

This repository builds two apps, and each entry says which one it affects:
**Server** (`crates/server`, `streamit_server.exe`, plus its tray app) and
**Client** (`apps/frontend`, `streamit_client.exe`).

## [Unreleased]

### Added
- XBCL: **Xbox disc images (XISO) play in place.** A new XDVDFS reader (`xbcl-common::xiso`) opens trimmed and whole-disc dumps, and the runner takes a `.iso` wherever it took a game folder: `default.xbe` is read from the image and the image itself becomes `D:`, so a 3.5 GB game costs no disk space. The file layer (`Vfs`) gained `stat`, `read_range`, `list` and `materialize` so a drive's base can be a folder or a disc; writes still go to the overlay and the image is never touched. `xbcl iso <disc.iso> [ls [path] | get <path> <out>]` looks inside one. First disc run: Halo boots into its cache setup and runs stably.
- XBCL: **first DirectSound take-over (silent audio).** The XDK's audio library lives in its own `DSOUND` section of the game, and its start-up spins in a dozen places waiting for the audio chip (which XBCL doesn't have) to clear a flag in memory. On load, every such poll loop in that section (`cmp`/`test` on memory followed by a jump straight back to itself) has its jump replaced with no-ops, so the waits fall through; chip-register polls are left to the device models. The audio chip also gained its interrupt status/enable/acknowledge registers. Halo gets past its audio start-up because of this; it doesn't draw yet. Switch off with `XBCL_NO_HLE=1`.
- XBCL: **software methods and the display flip protocol in the graphics chip.** Found by watching where Halo's main thread spun (in the Direct3D library, waiting on a fence): the library calls into its own interrupt handler by pushing a `NO_OPERATION` with a non-zero value. The chip now records the trapped method/channel/value, raises the PGRAPH error interrupt and holds the command stream until the handler acknowledges it. The flip counters (`SET_FLIP_READ/WRITE/MODULO`, `FLIP_INCREMENT_WRITE`, `PGRAPH_INCREMENT`) are modelled and `FLIP_STALL` pauses the stream until the display side has caught up. Halo now runs thousands of frames instead of stalling in the first few (it still draws no triangles). Behaviour learned from xemu's public register header and source, own code.
- XBCL: **cache and save files.** `NtSetInformationFile` now answers the allocation-size class (reserve space) with success; Halo sets one on every `z:\cache00N.map` and on `z:\savegame.bin`, and the "invalid class" it used to get made the save file look unusable. Halo's cache set-up (five cache files written on first run) runs clean.
- XBCL: `KeTickCount` now follows the real elapsed time (one tick per millisecond). It used to be bumped once per 1 ms sleep, and Windows sleeps in ~15 ms steps, so the game's clock ran more than ten times slow.
- XBCL: the command processor's GET register now follows the chip: it moves when a kick has been run (or stops where a stall holds it), not the instant PUT is written; a new kick continues after the pending one, and a game writing GET itself cancels what was waiting. More debugging aids: `XBCL_DUMP=0xADDR:N` (guest memory), `XBCL_REGS=0xLO-0xHI` (chip registers), a kick log in the report, and the stack addresses behind the hottest chip access.
- XBCL: **the FIFO reset now moves the command processor** (fixes Halo's second graphics start-up replaying its first one forever). When the game re-creates its device it writes 0 to the FIFO's own `DMA_GET`/`DMA_PUT` (PFIFO 0x3244/0x3240), plants a jump to the new buffer at address 0 and kicks. A write to `DMA_GET` now resets the channel's GET, drops what was pending and any stall, so the chip follows the jump into the new buffer. Halo goes from ~1,700 kernel calls in 40 s (stuck repeating) to ~12,000 and gets on to its first colour clear. `XBCL_GPU_LOG=<file>` logs the FIFO/command-processor register writes in order.
- XBCL: `ObReferenceObjectByHandle` accepts the "current thread" (-2) and "current process" (-1) pseudo-handles instead of answering invalid-handle; Halo's loader thread asks for its own thread this way.
- XBCL: `XBCL_CALL_LOG=<file>` logs every kernel synchronisation call (events, threads, waits, timers, interrupts) in order; `XBCL_SAMPLE=<n>` sets how many instruction-pointer samples the report takes per thread. `XBCL_CALL_LOG_ALL=1` logs every kernel call, the thread report shows each thread's game-image return addresses, and the report lists the game instructions that touch the graphics chip most (this is how Halo's "block until the GPU is idle" loop was found).
- XBCL: debugging aids: `XBCL_PATCH=addr=hexbytes;...` patches the loaded game, `XBCL_APU_TRACE=<file>` logs every audio-chip register access in order, and the report now shows the graphics chip's interrupt registers and the library take-over count.
- XBCL: kernel `NtDeviceIoControlFile` (disk and DVD geometry, "is there a disc?"; anything else reports "invalid device request" with its code), `NtSetInformationFile` delete-on-close, and emulation of `rep movsd`/`rep stosd` block copies into hardware (the audio chip's code upload).
- XBCL: the kernel pool and virtual-memory regions are kept above 64 MB, so big games get the same amount of contiguous memory on every launch (Halo needs about 49 MB and used to run out on some launches).
- XBCL: GPU model fixes taken from the public register-combiner spec and program evidence: the alpha half of a combiner stage reads blue when its channel flag is clear, spare0 alpha starts as texture 0 alpha, E*F has zero alpha; the vertex unit sends a scalar result to the instruction's own temporary when the multiply unit is idle, and treats 0 x anything as 0.
- XBCL: the graphics command reader now follows ring-buffer jumps (the new-style wrap), so frame fences keep advancing and the dashboard keeps animating; vertex-data bursts no longer spill into neighbouring registers; handles are looked up per channel; the player window has a black background, a start-up caption and the settings box opens beside it; more diagnostics in the debug console (command stream, semaphores, threads).
- **Server:** the yellow wash over the dashboard is fixed. Its vertex programs
  end with `ndc * scale + offset` and the offset it sends is only the
  half-pixel nudge, so every dashboard draw landed around the top-left corner and
  the translucent layers piled up there. The chip adds the viewport centre, which
  for a full-surface viewport equals the scale; XBCL now does the same, and the
  dashboard renders with its real colours (green art on black). Also: face
  culling (cull face, front face winding), `debug.*` experiment switches on the
  hook (`flip_winding`, `no_cull`, `no_depth`, `no_viewport_origin`), the kernel
  failure counter is uncapped and each failure is written to the console, the
  log and settings stay beside the real program even when the launcher runs a
  temporary copy, `/` and `\` are treated alike in game file paths, and the
  stats line shows the primitive types drawn and the most-ignored GPU methods.
- **Server:** the video debugger grew a **Console** tab (the log, with Copy,
  Save as... and Clear) and a control hook for tools: the log is also
  `xbcl-debug.log`, and commands (`set key=value`, `save`, `get`,
  `screenshot file`, `restart`, `log text`) written to `xbcl-command.txt` are
  carried out live and answered in the log; see `docs/XBCL_DEBUG_HOOK.md`. The
  **AMD** tab now has a handheld section: it reads the machine's model from the
  BIOS (ROG Ally, ROG Ally X, Steam Deck) with a profile, power mode and watt
  limit saved for the later handheld-control step, plus the Vulkan switches;
  the NVIDIA tab keeps its Vulkan switches. The player logs GPU and kernel
  statistics once a second.
- **Server:** the video test player (`xbcl-run32 --window`) is now the video
  debugger. It has a **Settings** button across the top (or F2), and the
  settings box also opens by itself when the player starts. Tabs: **General**
  (window size 1x/1.5x/2x, smooth or sharp scaling, keep 4:3 or stretch, frame
  limit 60/30/unlimited, show fps, and a debug view: normal, textures only,
  vertex colours only, or the whole raw render surface) with *Save and restart*,
  and **AMD** and **NVIDIA** tabs reserved for the later Vulkan renderer (their
  options are saved but greyed out) with *Save and close*. Settings live in
  `xbcl-video.ini` beside the program. Controller settings will come after the
  video work is finished.
- **Server:** the window now shows whole frames: a finished picture is copied
  at the game's end-of-frame fence, so a viewer never sees a half-drawn frame,
  and the biggest surface drawn into is taken as the screen (small offscreen
  surfaces no longer replace it). `--dump-frame` also writes the full-size
  unfiltered surface (`*.full.png`), and reports show combiner programs
  with pixel counts, texture formats and the bounding boxes of recent draws.
  Colour is still wrong: most of the dashboard is drawn with a combiner that
  outputs the vertex colour alone, and that colour comes out bright yellow
  from the dashboard's lighting program, while the textures themselves decode
  correctly (`XBCL_DEBUG_MODE=tex` shows them).
- **Server:** `xbcl-run32 <game.xbe> --window` shows the game's picture live in a
  window (about 60 fps, scaled to the window) and turns the keyboard into the
  gamepad: arrow keys = D-pad, Enter = Start, Backspace = Back, Z/X/A/S =
  A/B/X/Y, Q/W = triggers, Esc or the close button ends the run. With no time
  given it runs until the window is closed. Add `--mount C=<folder>` to run
  the dashboard.
- **Server:** the audio output interface (the AC'97 "PCM out" DMA engine) is
  modelled: the game's buffer list is walked at 48 kHz, completion and
  end-of-list statuses are raised (and acknowledged by writing ones), and the
  audio interrupt (vector 0x36) calls the game's handler. The dashboard
  programs it but never starts it, because the sound it would play is mixed
  by the console's separate audio processor (APU), which is not built yet, so
  there is still no sound.
- **Server:** the retail dashboard now reads the gamepad (its input library
  enumerates the controller and receives scripted button reports) and reacts:
  after Down and A presses (`--press down@8,a@11`) its screen changes to the
  dashboard's cell-wall background, drawn as a black field with a yellow cell
  lattice (the tint is still unverified against a real console).
- **Server:** the 3D engine now has the register combiners (the pixel-colour
  stage: general stages and the final stage, with input mappings, dot
  products, output scaling) and four independent texture stages. With them
  the retail dashboard's picture shows real content: the "XBOX LIVE" and menu
  labels appear over its artwork (washed out so far; blending and some
  combiner modes are still approximations, marked in the code). Mounting
  `Y=` as well as `C=` lets it find its own files.
- **Server:** the first picture from the retail dashboard. It renders into a
  2x anti-aliased surface and then clears its bookkeeping, so the runner now
  remembers the last surface drawn into and shows it averaged down to the
  display size when the display buffer is empty. The result is the dashboard's
  background with its ring-and-orb artwork and a title bar, but with wrong
  colours (no lighting or texture-combiner stage yet) and no text; reports now
  show pixels drawn per surface.
- **Server:** the GPU model follows the published register and method map
  more closely: the texture pitch register is now the right one
  (`SET_TEXTURE_CONTROL1`, 0x1B10), the 2D surface and image-blit engines
  (classes 0x62 and 0x9F, which games use to put a finished picture on the
  screen) are built, the display-start writes, class bindings and per-engine
  method counts are shown in reports, and subchannel 0 is always the 3D
  engine. The dashboard still shows black: it never uses the blit engine, and
  at the end of a 12-second run it is looking for audio files that are not in
  the folder provided (`Y:\Audio\...`).
- **Server:** graphics groundwork found by decoding the dashboard's own vertex
  programs (a readable disassembly now shows in reports): register 12 of a
  vertex program is the output position (read back to finish the viewport
  maths), vertex-program output is already in window coordinates, the display
  can be read from the address the game gave the kernel when the display hardware
  was not told one, 16-bit displays are shown correctly, the engine bound to
  each command-stream channel is identified from the chip's object table, and
  a memory-to-memory copy engine exists. The dashboard's picture is still
  black: it renders into a 2x anti-aliased buffer and moves the result to the
  screen with an engine call that is not built yet.
- **Server:** **the retail Xbox Dashboard now runs through XBCL** (all of its
  start-up and into its render loop, about 170,000 kernel calls in 12 seconds;
  no picture yet). It needed a long list of kernel functions, all new here:
  SHA-1, HMAC-SHA-1, RC4, DES/triple DES (CBC) and modular exponentiation (each
  with standard test vectors), semaphores, mutexes, directory listing, device
  objects, system memory, calendar-time conversion, SMBus/SMC/tray answers,
  `KeSetTimerEx` and `KeWaitForMultipleObjects`, memory statistics, the network
  PHY (no link) and the data the kernel exports (version, hardware info, image
  name, disk names). Signature checks say "valid", since running the user's
  own files is the goal. The runner can show a folder as a drive
  (`--mount C=folder`) and follows the drive links a program makes for itself
  (the dashboard re-points C:, Y:, X: and T:). The 3D engine gained indexed
  drawing, and the vertex-program output flag was corrected (found by decoding
  the dashboard's own programs). The picture itself is still black: the
  viewport, the pixel combiners and the 2x anti-aliased surface are next.
- **Server:** a QCOW2
  disk-image reader and a FATX file-system reader (both with tests) and the
  command `xbcl hdd <image.qcow2> [ls <drive> [path] | get <drive> <path> <out>]`,
  which lists the Xbox hard drive's partitions and copies files out of them.
  (The first full-system experiment, booting the console BIOS in a virtual machine, was dropped: XBCL is a compatibility layer, not an emulator.)
- **Server:** **the first 3D picture.** The 3D engine now draws triangles: it
  reads vertex arrays (floats, bytes, shorts), runs them through the chip's
  fixed-function transform (the composite matrix) or through a vertex program
  (`vsh`: an interpreter for the NV2A's vertex program instruction set, with
  tests), assembles triangle lists, strips, fans and quads, samples swizzled
  and linear textures (the swizzle is a bit-interleave of x and y), and fills the
  triangles with their interpolated colour times the texture. Lighting,
  depth testing, blending and the pixel combiners are not done yet. The
  homebrew's splash screen now shows its yellow textured sphere under the
  credits text, with visible gaps where depth and ordering still matter.
- **Server:** depth testing (a 16- or 24-bit zeta surface, cleared with the
  surface and compared per pixel with the game's chosen function), and a
  begin/end pair now collects every vertex between them before assembling
  primitives, because games split one mesh into draw calls of at most 256
  vertices and a triangle can straddle two. With that, the homebrew's splash
  screen renders correctly: a yellow textured Pac-Man with its mouth open,
  above the credits text. Lighting, blending and the pixel combiners remain.
- **Server:** the 3D engine gains alpha test, blending (the usual source and
  destination factors), block-compressed textures (DXT1, DXT3, DXT5, with
  tests) and a faster path for the GPU model's per-pixel memory access (a
  cache of the last checked memory region). In a release build the homebrew's
  render loop now runs at well over 60 frames per second.
- **Server:** **USB gamepad.** The two USB host controllers now work (OpenHCI):
  they walk the endpoint and transfer lists the game's input library builds,
  perform control transfers (descriptors, set address, set configuration, the
  Xbox controller's own requests), poll the interrupt endpoint for the input
  report, handle short packets as the specification says, queue finished
  transfers and raise the controller's interrupt (the interrupt thread now
  calls only the handlers registered for the right vector). A controller is
  plugged into the first port; the homebrew's library enumerates it fully.
  `--press start@4,a@6` scripts button presses for testing. Devices address
  memory physically, and the console's low virtual addresses are physical, so
  the runner translates device addresses (ranges where the number means itself,
  the rest an offset into the RAM window) and keeps contiguous memory out of
  those ranges.
- **Server:** fixes found by running the homebrew for longer: deferred
  procedure calls now run on one worker thread from a queue (a thread per call
  piled up thousands of 16 MB-stack threads and stalled the game after about
  ten seconds), the pad only answers a poll when its state changed (like the
  real one) so it no longer raises a controller interrupt every millisecond,
  the first command-buffer kick starts where the buffer starts instead of
  reading all of RAM below it as commands, and reports no longer pause game
  threads unless asked (`XBCL_SAMPLE=1`), which could wedge them. Scripted
  presses are delivered as proper input reports (Start shows up as 0x10 in
  byte 2, A as 0xFF in byte 4).
- **Docs:** `docs/XBCL_DESIGN.md`, the design for StreamIt's Xbox compatibility
  layer (XBCL, in Rust): a Wine-style layer that runs Xbox One/Series games the
  user owns on a Windows PC, powering a future Xbox channel. Covers scope,
  crates, the two run modes (server does everything; server and client split
  by upscaling) and the build phases. Design only; no code yet.
- **Server:** `crates/xbcl-common`, the shared foundation of the Xbox compatibility
  layer, now multi-console (original Xbox, 360, One/Series; `docs/XBCL_DESIGN.md`
  updated to match). First pieces: console detection from a game's first bytes
  or folder, an NT-style kernel handle table, and a file-system overlay that
  keeps the game folder read-only (writes go to a separate folder), plus the
  `Core` interface each console core implements. 17 tests.
- **Server:** `xbcl-common` can now read Windows PE executables: headers, sections,
  imports (names and ordinals, with their import-table addresses), and it can
  lay an image out in memory with base relocations applied for any load
  address. It never runs anything. Tested on a hand-built file, with every
  truncation and single-byte corruption of it (errors, never panics), and on
  real Windows system DLLs (kernel32, user32, ntdll, d3d12). 23 tests.
- **Server:** `xbcl-common` reads original Xbox executables (`.xbe`): header,
  certificate (title id and name), sections and the kernel imports by ordinal,
  and lays the image out as it sits in Xbox memory. Checked against hand-built
  files only; not yet against a real XBE. 28 tests.
- **Server:** new `xbcl` command-line tool (`crates/xbcl-cli`). `xbcl inspect
  <file or folder>` reports a game's console, sections and imports (an Xbox
  game's kernel ordinals, or a GDK game's DLLs with the console-only ones
  flagged) and how many XBCL implements (none yet). Reads only; runs nothing.
- **Server:** new `xbcl-xbox` crate, the original Xbox core's kernel layer. A
  table of all 371 Xbox kernel exports by ordinal with their calling
  conventions (generated from the public-domain `nxdk` definitions), a
  guest-memory interface, a guest heap, and the first 15 kernel functions
  (pool and contiguous memory, `RtlInitAnsiString`, performance counter,
  events, `NtClose`, `HalReturnToFirmware`, `DbgPrint`); any other function a
  game calls is reported by name. `xbcl inspect` now names each kernel import
  and marks it implemented or missing. 17 tests. No game is run yet: the
  runner is not written.
- **Server:** the XBE loader is now checked against a real original Xbox
  homebrew program: its header, 11 sections, entry point and all 95 kernel
  imports read correctly, and every import is a real kernel export (an
  opt-in test: set `XBCL_TEST_XBE` to any `.xbe`). XBCL implements 12 of that
  program's 95 kernel imports; the rest, plus graphics, are the work list.
- **Server:** `xbcl-xbox` gains the file functions, bringing it to 26 kernel
  functions: `NtCreateFile`/`NtOpenFile` (all six dispositions, directories,
  a drive-root open), `NtReadFile`/`NtWriteFile` (file pointer, explicit
  offsets, append), `NtQueryInformationFile`/`NtSetInformationFile`,
  `NtQueryFullAttributesFile`, `NtFlushBuffersFile` and the symbolic-link
  functions. A new name space (`\??\D:` to `\Device\CdRom0` to drive D:)
  resolves paths. Writing to a file on the disc copies it to an overlay first,
  so the game folder is never changed. XBCL now implements 23 of the real
  homebrew program's 95 kernel imports. 32 tests, also run as 32-bit programs.
- **Server:** two small easter eggs, both harmless: a game that `DbgPrint`s
  "xyzzy" gets "Nothing happens." in the debug log, and `xbcl xyzzy` answers
  like the old cave.
- **Server:** `xbcl-xbox` gains virtual memory (`NtAllocateVirtualMemory`,
  `NtFreeVirtualMemory`, `NtQueryVirtualMemory`: page-aligned, zeroed pages, a
  requested address honoured or refused, committing inside a reserved range
  without wiping it), the time functions (`KeQuerySystemTime` in NT 1601-epoch
  ticks, `KeQueryInterruptTime`) and the string and memory helpers
  (`RtlEqualString`, `RtlCompareMemoryUlong`, ANSI to Unicode and back, and
  their free functions). 36 kernel functions in all, 44 tests (also run as
  32-bit programs). XBCL now implements 32 of the real homebrew program's 95
  kernel imports. Page protection and real reserve/commit are not modelled.
- **Server:** `xbcl-xbox` gains threads, waiting and critical sections.
  `NtWaitForSingleObject(Ex)`, `NtWaitForMultipleObjectsEx` (any/all, up to 64
  objects), `KeDelayExecutionThread`, `NtYieldExecution`,
  `PsCreateSystemThreadEx`, `PsTerminateSystemThread`, `NtSuspendThread`,
  `NtResumeThread` and the four `Rtl*CriticalSection` functions (kept in the
  game's own memory, recursive, with a stray Leave ignored). The kernel itself
  never blocks: a call that can't finish returns a wait request, and the new
  `SharedKernel` wrapper parks the real host thread until it can, or until the
  timeout runs out. Thread creation queues events for the runner to start real
  threads from. 49 kernel functions in all, 55 tests (also as 32-bit
  programs), including real multi-threaded ones. XBCL now implements 43 of the
  homebrew program's 95 kernel imports. The critical-section header layout and
  thread ids are assumed, not yet checked against a real game; `Ke*` events,
  timers and DPCs are still to come.
- **Server:** XBCL detection now recognises Xbox One dev-mode apps, which ship as
  `.appx` / `.msix` (and bundle) packages rather than a GDK folder: a zip with
  one of those extensions goes to the Xbox One / Series core. A file merely
  named `.appx` that isn't a zip is not recognised. Checked against real
  homebrew for each console (original Xbox, 360, Xbox One); the package contents are listed by `xbcl inspect`; running one is
  still to come.
- **Server:** `xbcl-xbox` gains the `Ke*` dispatcher objects and the hardware
  corner of the kernel. Events, timers and DPCs that live in the game's own
  memory (`KeInitializeEvent`, `KeSetEvent`, `KeWaitForSingleObject`,
  `KeInitializeTimerEx`, `KeSetTimer`, `KeCancelTimer`, `KeInitializeDpc`,
  `KeInsertQueueDpc`); timers expire against the clock and queue their DPC for
  the runner. Interrupt levels (`KfRaiseIrql`, `KfLowerIrql`,
  `KeRaiseIrqlToDpcLevel`), `KeStallExecutionProcessor`, `RtlNtStatusToDosError`,
  and the hardware calls (`Av*` including `AvSetDisplayMode`, which records the
  game's frame buffer for the graphics side, `Hal*`, `Mm*` physical-memory
  helpers, `Ob*`, interrupt connect). There is no hardware underneath, so
  most of these answer "fine" and remember what was asked; physical address =
  guest address and the interrupt vector numbers are assumed. 80 kernel
  functions in all, 59 tests (also as 32-bit programs). XBCL now implements
  80 of the homebrew program's 95 kernel imports; what's left is mostly data
  exports (`KeTickCount` and friends, which the loader will provide), file
  control calls, `XeLoadSection` and exception unwinding.
- **Server:** new `xbcl-runner` crate and `xbcl-run32` program: the first
  runner for original-Xbox games. It lays an XBE out at its own base address in
  a 32-bit process, points every kernel import at a generated machine-code stub
  (stdcall, cdecl and fastcall, tested by really executing them) that calls the
  kernel layer, mounts the game folder as D:, starts the entry point on a real
  thread and reports how the run ended: the kernel function that isn't written
  yet, a crash with registers and stack, or a halt. Run against a real homebrew
  program it gets through the Xbox startup code (threads, timers, the E: drive
  and its TDATA/UDATA folders, the T: and U: links) before stopping. Still
  open: the game's per-thread FS segment. Windows refuses to create the
  descriptor (LDT) it needs on this machine, so the next step is another way
  to give game code its thread block. Also new: `NtQueryVolumeInformationFile`
  (a roomy fake 8 GB drive) and directory creation through `NtCreateFile`.
  82 kernel functions, 59 + 7 tests.
- **Server:** the runner now gives game code its per-thread data without a
  descriptor of its own (Windows refuses to make one for a 32-bit process on
  64-bit Windows): a few unused slots of the thread block carry the Xbox's
  values while game code runs and the originals come back whenever Rust code
  runs. With that, the homebrew gets through all of XAPI's startup (drive
  letters, TDATA/UDATA, section lookups, thread-local storage) in about 100
  kernel calls. It now stops reading the raw disk's sector at 0x800 (a layout
  XBCL doesn't know yet, so the raw disk reads fail and the game restarts
  itself). The raw disk (`\Device\Harddisk0\Partition0`) opens as a scratch file.
- **Server:** the runner takes the homebrew through XAPI's whole startup and
  into the graphics library. The cache-partition database on the raw disk
  turned out to be something the game initialises itself (a magic number, a
  version and an end marker it writes when they're missing), and it divides by
  the kernel's `HalDiskCachePartitionCount`, which is now 3 like a real drive.
  The rest of the fixed hard-drive layout exists as devices and drives (C:,
  X:, Y:, Z:). The run now ends in Direct3D's start-up poking the GPU's
  registers at 0xFD000000, which is what the graphics work picks up next.
- **Server:** the runner now talks to the graphics chip and the I/O ports.
  The NV2A register window (0xFD000000) is a small model (`nv2a`): chip id,
  PCI header, memory size, a running timer, a cache-flush bit that completes
  at once, and a command processor that takes in a buffer the moment the game
  says it is full, recording every access. When game code touches those
  addresses (or runs `in`/`out`, `wbinvd`) Windows raises a fault; the runner
  decodes the instruction (with the `iced-x86` decoder), does what the hardware
  would have done and carries on (`mmio`, `ports`). The console's 64 MB of RAM
  is mapped at 0x80000000 as on the real machine, and contiguous memory is
  carved from it. New kernel functions: `MmClaimGpuInstanceMemory`.
  Direct3D's start-up from the homebrew now runs through its first few
  hundred thousand register accesses; the run ends in a stack overflow after
  the first buffer is submitted, which is the next thing to find out. Reports
  now show the busiest registers and the instruction that touched them last.
- **Server:** the homebrew now gets through Direct3D's whole start-up and into
  audio and input setup (thousands of kernel calls instead of a few hundred).
  What it took: the command processor reads the game's command buffer when
  the game says it is full (headers, jumps, calls, returns, and "set
  reference", which games poll to wait for the GPU); interrupt-status
  registers clear when acknowledged and the command processor reports idle;
  USB host controllers (OHCI) that report no device plugged in; an audio
  front-end register that reads "booted"; relative file opens and plain
  `D:\...` paths; the guest stack is now 16 MB (the instruction decoder's
  tables overflowed 1 MB in a debug build); the game's thread block reads 0
  for the "deferred call running" flag; and the runner relaunches itself when
  Windows happens to occupy the game's address range. Reports list the calls
  that failed, a rough backtrace on a crash, and the busiest registers. It
  currently stops inside DirectSound's start-up, whose own allocator returns
  nothing; no frame is drawn yet.
- **Server:** the homebrew now runs steadily for as long as it is watched (about
  40,000 kernel calls in 8 seconds, four game threads, no crash) once its
  start-up passes DirectSound. New for that: the AC'97 codec reports ready and
  its reset bits clear themselves, the audio front end reports lots of free
  room, the console's RAM is also visible at 0xF0000000 (a second view of the
  same memory, as on the real machine; textures and command buffers are
  addressed through it), and the file queries it makes (volume information,
  file index). A background beat now checks timers and runs their DPCs every
  millisecond, and reports show what each thread is doing, where it is
  executing, and its registers. It is now waiting on the graphics library's
  command-buffer bookkeeping, which is the start of real command execution.
- **Server:** **first picture from an original-Xbox game.** The command buffer
  turned out to be addressed by physical address (its DMA object covers all of
  RAM), so the command reader now reads from the start of the RAM window, and
  real command streams flow through: object bindings, surface set-up, clears,
  state, 12 draw calls. A first piece of the 3D engine (`kelvin`) tracks the
  render target (address, pitch, format, clip) and performs colour clears, and
  `xbcl-run32 <game> <seconds> --dump-frame out.png` saves whatever the display
  is scanning out (a small PNG writer is included). On the homebrew, that image
  is its start-up credits screen, drawn into the frame buffer by the game
  itself. Triangles are not drawn yet (the draw calls are only counted).
- **Server:** the original-Xbox runner now has a heartbeat: the display's
  vertical blank fires 60 times a second as a real interrupt (the chip's master
  interrupt register reports it, the game's registered handler is called on its
  own thread), `KeSynchronizeExecution` runs the game's routine, semaphore
  releases write into the memory window the game named (found by looking the
  handle up in the chip's object table), and `NtQueryInformationFile` /
  `NtQueryVolumeInformationFile` cover what the game asks. With those the
  homebrew's render loop runs: about 95 frames in 10 seconds, each with a
  clear and a dozen draw calls. Nothing is rasterised yet, so the frame is
  black. Start-up is also reliable now: the address clash is decided per
  program file, so on a clash the runner runs a temporary copy of itself.
- **Server:** **Experimental HTTP/3.** With `http3 = true` under `[server]`
  (or `STREAMIT_SERVER__HTTP3=true`) the server also serves the same app over
  QUIC on the same port number over UDP, with its own certificate, and HTTPS
  responses advertise it with `Alt-Svc: h3=":<port>"`. Off by default;
  HTTP/2 over TCP stays for browsers and networks that block UDP. Built on
  `quinn` and `h3` with StreamIt's own bridge into the axum app (request
  bodies up to 16 MB, responses streamed). Tested with a real HTTP/3 round
  trip on loopback.
- **Client:** **Use HTTP/3 for video (experimental)** in Settings › Network. With it on
  and the server's HTTP/3 enabled, direct-play video streams over QUIC:
  StreamIt fetches the bytes with HTTP/3 range requests (new `media-h3` crate,
  same pinned certificate check as HTTPS) and the player reads them through
  a custom FFmpeg I/O context (`Source::Stream`). Any failure falls back to
  HTTPS. Tested end to end: a video whose index sits at the end of the file
  opens in the player over HTTP/3.
- **Client:** `crates/ps-remote-play`, StreamIt's own PlayStation Remote Play
  client (PS4/PS5), started. Step 1 of 7 is in: the stream key agreement
  (ECDH P-256/P-521 with signed keys), the per-direction key schedule, and
  per-packet AES-CTR encryption with rotating GMAC authentication, plus the
  session-control header cipher. Implemented in Rust from ripcord's published
  protocol specification (Apache-2.0); no chiaki code. Sony's fixed protocol
  values are not shipped: the user supplies them. 22 tests, against NIST
  SP 800-38A and RFC 4231 vectors and the spec's rules.
- **Client:** `ps-remote-play` step 2: finding PS5 and PS4 consoles on the
  network (`SRCH` on UDP 9302 / 987, awake or rest mode, name, id and
  firmware) and waking one from rest mode (`WAKEUP`). `cargo run -p
  ps-remote-play --example discover` lists the consoles on this network.
  Verified against a real PS5 on the LAN. It takes an optional target
  address, since with a VPN adapter installed `255.255.255.255` can leave
  through the VPN and reaches no console; the network's own broadcast
  address works.
- **Client:** `ps-remote-play` step 4: session control for PS5 and PS4: the
  `/sess/init` request and nonce, the `/sess/ctrl` request with its encrypted
  fields, and the binary control channel after it (heartbeats answered,
  sign-in passcode, session ready, rest mode, resync on a garbled stream).
  Tested end to end against a simulated console on loopback.
- **Client:** `ps-remote-play` step 5: the stream transport (Takion) for PS5
  and PS4. The reliable layer over UDP (connection handshake, acknowledged and
  retransmitted control messages with out-of-order handling), the stream
  connect sequence (protocol version, encrypted launch spec, key agreement
  with the console, per-packet sealing both ways, heartbeats, loss reports and
  keyframe requests), and the video and audio packet reader that rebuilds
  whole frames from fragments and repairs lost ones with the console's error
  correction. Tested end to end against a simulated console over real UDP
  sockets on this machine; it has not yet been run against a real console.
- **Client:** `ps-remote-play` pairing (`/sess/rgst`): the PIN route (the
  8-digit code from Settings Ã¢ÂÂº System Ã¢ÂÂº Remote Play Ã¢ÂÂº Pair Device, plus
  the PSN account id) and the account route, and the pairing record it
  returns. `cargo run -p ps-remote-play --example pair -- <console ip> <PIN>
  <account id>` pairs and saves the record to the user's own config folder;
  nothing about a user's console is stored in the app.
- **Client:** **Channels âº Settings âº PlayStation Remote Play**: finds PS5 and PS4
  consoles on every network this PC is on (each network's own broadcast
  address, so a VPN adapter can't swallow the search) and pairs with one:
  the PIN from the console, and the account from **Sign in with PlayStation**
  (Sony's own sign-in page in a StreamIt window) or typed in by hand for a
  console that never signs in to PSN. Pairings are saved in the user's own
  config folder. Sign-in needs Sony's Remote Play app sign-in client in the
  constants file; without it the account id is typed in.
- **Client:** `ps-remote-play` step 3: the session key derivation for PS5
  and PS4, the per-field context keys, the streaminfo IV, and pairing
  crypto for both routes: PIN (the 8-digit code on the console) and account
  (a PSN account ID, which can be entered by hand for offline jailbroken
  consoles).
- **Client:** Sony's Remote Play constants (the PS4/PS5 tables and keys and
  the three PS3 session keys, identical for every console) are built in, so
  Remote Play works without the user finding them. A file of the user's own
  can replace them; the `bundled-constants` build feature (on by default)
  leaves them out.
- **Client:** PS3 Remote Play in `ps-remote-play`: discovery (`SRCH`/`RESP`)
  and Wake-on-LAN, the `PREMO` session request, session keys and auth
  values, the chunked audio/video stream with key-frame and audio
  decryption (H.264, MPEG-4, AAC, ATRAC3), and the controller-state cipher.
  Learned from Open Remote Play; StreamIt's own Rust.
- **Client:** **Channels** page (top nav, desktop). The first channel is
  **PlayStation Plus**: StreamIt opens Sony's PlayStation Plus app to stream
  PS Plus games from Sony's cloud. At startup it checks for
  `C:\Program Files (x86)\PlayStationPlus\pspluslauncher.exe`; if the app
  is not found it is not offered. The Settings tab sets a custom path (the
  program or a folder to search); when set, only that path is checked.
- **Client:** **Config files** tab in a core's settings, for cores that keep
  settings in files of their own (Dolphin's `Dolphin.ini` and `GFX.ini`).
  Every key in the file is editable; on/off values are switches; keys the
  core overwrites from its options at every launch are locked and say so.
- **Client:** **My Games** now has two tabs, **Library** (the game grid, as
  before) and **Cores**. `/games?tab=cores` opens the Cores tab directly.
- **Client:** The **Cores** tab is a store with one card per offered core:
  console artwork, the core's name, consoles, description, authors, licence,
  BIOS status ("BIOS: 2 of 4 found", required and optional told apart, files
  checked against the known-good MD5), and a Stable / Nightly / Archived
  badge. Filter by console or search by name, console or author. The
  nightly checkbox and **Install from file** are in the store's toolbar.
  Installed cores show a **Settings** button in place of Install; cores in the
  cores folder that the store does not offer are listed below the grid.
- **Client:** Per-core **settings window** with Video, Sound, BIOS, Hacks &
  fixes, Cheats and Advanced tabs. The core's own options are read from the
  installed core itself and saved in RetroArch's format
  (`config/<core>/<core>.opt` in the emulation folder), so settings carry
  over to and from RetroArch. StreamIt's own per-core settings (aspect ratio,
  integer scaling, vsync, volume, audio latency, cheats and cheat folder,
  automatic per-game fixes) are saved beside it in `streamit-core.json`. The
  BIOS tab lists every file the core looks for, with its status and a button
  to open the BIOS folder. Settings apply when a game is launched; this build
  cannot launch games yet, and the window says so.
- **Client:** Console artwork from libretro's retroarch-assets (CC BY 4.0),
  credited in the store footer and in `apps/frontend/assets/consoles/NOTICE`.
- **Client:** Emulator cores now install from **RetroArch stable** by default (currently
  1.22.2), one core at a time. libretro only publishes stable cores as a single
  ~230 MB bundle, so the first stable install downloads that bundle once and
  keeps it in the emulation folder (`core-bundles/`); every later stable
  install is extracted from the saved copy.
- **Client:** **"Use nightly builds"** checkbox in the core installer, for the latest
  per-core nightly downloads instead. The choice is remembered.
- **Client:** **DuckStation** can be installed again on Windows, from the archived
  RetroArch 1.10.1 stable bundle (libretro no longer publishes it). It is
  labelled "Archived" in the installer.
- This changelog.
- **Server:** `streamit_server.exe --init-identity` creates the server's HTTPS
  certificate (if it doesn't exist yet) and exits.
- **Server:** The server installer creates the server's own certificate and adds
  it to the server PC's trusted roots, so the web UI opens there without a
  browser warning. Uninstalling removes the trust; the certificate stays with
  the server's data so a reinstall keeps the same identity. No certificate is
  ever shipped in an installer; each server makes its own.
- README: an **Emulator BIOS files** section listing open-source BIOS
  replacements per console (PS1 OpenBIOS, Game Boy, GBA, DS, MSX, Amiga,
  Xbox) and which consoles need no BIOS. PS2 lists Play!, which runs
  without a BIOS.
- **Client:** On startup, a saved `http://` server address is moved to
  `https://` once the server answers over HTTPS (the certificate is pinned on
  first contact, as in setup).

### Changed
- **Client:** The core installer no longer sits on the games screen; it is the
  **Cores** tab of My Games. Installing (stable bundle or nightly), the
  one-time notice and install-from-file work as before.
- **Both:** **HTTPS is now the default.** The server always serves HTTPS with
  its self-signed certificate, in local mode as well as external. Plain
  `http://` requests to the same port are redirected to `https://`. External
  mode now only adds the router port mapping and the admin-password
  requirement.
- **Both:** The server advertises `tls=1` on the network, and the client's
  server discovery connects to discovered servers over HTTPS. Older servers
  without the flag are still reached over HTTP.
- **Server:** The tray's "Open Web UI" link uses `https://`.
- **Client:** Core downloads run in the background, so the window no longer freezes while
  a core installs. The button reads "Downloading core bundleÃÂ¢ÃÂÃÂ¦" when a stable
  install needs the one-time bundle download.
- **Client:** macOS installs cores from nightly builds only, since libretro publishes no
  stable core bundle for macOS; the installer says so instead of offering a
  choice that cannot work.

### Fixed
- **Client:** The client crashed on launch once its server address moved to
  HTTPS (`hyper-util: http2 feature is not enabled`): the pinned TLS setup
  offers HTTP/2 and the server accepts it, but the client's HTTP library was
  built without HTTP/2. `reqwest` now has its `http2` feature in
  `client-api` and the client.
- **Client:** Opening Settings for the Mesen or VBA-M core crashed the app.
  Settings now open for every core in the store.
- **Client:** The stable (1.22.2) builds of Dolphin, BlastEm and FCEUmm list
  their options only once a game is running, so the settings window showed
  "no options" for them. It now says why and that the nightly builds list
  them.
- **Client:** The core settings window no longer writes to its state while it
  is being drawn (a Dioxus warning).
- **Client:** Tests render the core store card and the settings options to
  HTML and check what they show, including a test that renders every option
  of every real core (run against all 32 nightly and stable cores).
- **Client:** The profile menu (Account, Playback settings, Controllers, Log out) was
  clipped by the top bar and could not be clicked. The bar now clips only
  sideways, so the menu drops down fully.
- **Client:** The gear menu on a title's detail page was cut off at the bottom of the
  header. The header's backdrop is clipped instead of the whole header.
- **Client:** Core downloads no longer fail after 30 seconds on slower connections (the
  HTTP client's default whole-transfer timeout is removed for downloads).
- **Client:** The "no published build" message for a core had a long run of stray spaces
  in the middle of the sentence.
- **Client:** "Install a core from a file" now shows its full help text and a
  placeholder naming this platform's core file type (`.dll`, `.so`, `.dylib`).
  Both had been written but never displayed, and the help text wrongly said
  the app never downloads cores.
- **Client:** The client installer packaged no styles when the web assets
  folder was missing at build time and still reported success, so the
  installed app showed plain black text on white. The assets are now
  required; the installer will not build without them.
- **Client:** An older copy of the client in Program Files that was never
  registered as installed survived upgrades and could open as the unstyled
  app. The client installer now finds such a copy and offers to remove it.
- **Client:** A core-installer test wrote a fake `snes9x` core into the real
  emulation folder of the machine running the tests. Tests now use a
  temporary folder.

### Build
- **Both:** `build-installers.bat` (double-click) builds the release server, web
  UI and desktop client, then both installers into `installer\Output\`.
  It checks the tools it needs first and stops with a clear message if one
  is missing. Nothing is installed or launched.
- **Client:** Depends on the rebuilt `streamit-emulation` workspace (sibling checkout at
  `../streamit-emulation`); see that repository's changelog.
- **Client:** FFmpeg moved from 9.0 to **9.1** (`ffmpeg-next` 9.1.0,
  `ffmpeg-sys-next` 9.1.1, BtbN `n9.1` LGPL shared build). The 9.0 build is no
  longer published. No player code changed, and the DLL names the installer
  ships are the same. `dev-tools/README.md` and `.cargo/config.toml` updated,
  including what to do the next time the FFmpeg build moves on.
- **Both:** Build scripts and proc-macros are now compiled with optimisations
  (`[profile.*.build-override] opt-level = 3`). Unoptimised, FFmpeg's binding
  generator overflowed Windows' 1 MB stack and the client would not build.
  The apps themselves are compiled exactly as before.
- **Server:** no code changes in this release so far.

## [0.7.0-alpha] - 2026-08-24

### Added
- Emulator cores install from the libretro buildbot with one click, behind a
  notice covering what is and is not downloaded.
- Local game library: lists games the PC storefronts already installed and
  launches them through their own launcher.
- Genre grouping, per-console game grouping, a gear menu on the item header,
  ratings from OMDb and TMDB, and fuzzy title matching for every provider.

### Fixed
- Discovery no longer strands a client on an unreachable address: the server
  advertises only routable interfaces, the client verifies a candidate before
  storing it, and a saved address that stops answering sends the user back to
  the server list.
- Scanning no longer produces duplicate rows for one file (a
  check-then-insert race with no unique index underneath).

## [0.6.0] - 2026-08-24

### Added
- First alpha: self-hosted media server and native Rust player.

[Unreleased]: https://github.com/streamitalpha/streamit_alpha/compare/v0.7.0-alpha...HEAD
[0.7.0-alpha]: https://github.com/streamitalpha/streamit_alpha/releases/tag/v0.7.0-alpha
