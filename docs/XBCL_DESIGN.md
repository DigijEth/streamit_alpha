# XBCL: StreamIt's Xbox compatibility layer (design)

Status: **design only, no code yet.** This document fixes scope, structure,
the two ways of running it, and the rules for how it is built.

## 1. What it is

XBCL runs Xbox One and Xbox Series (GDK) games the user owns on a Windows PC,
in the way Wine runs Windows programs on Linux:

- **No CPU emulation.** These consoles use x86-64 processors, so the game's
  code runs directly on the PC's CPU.
- **The console's operating-system interface is re-implemented** in Rust: the
  kernel calls, the GDK runtime, input, audio and storage the game expects.
- **The console's graphics interface is translated** to PC Direct3D 12: the
  game's command lists, its GPU shaders and its texture formats.

StreamIt's **Xbox channel** uses it. The server runs the layer; the client
shows the result. Users supply their own game files. StreamIt ships no game,
no Microsoft code and no keys.

## 2. Out of scope

- Xbox 360 (PowerPC: needs a CPU recompiler, a different project) and the
  original Xbox.
- Online services (Xbox Live, multiplayer servers). Offline only.
- Anything specific to one title. Compatibility work is driven by what the
  public system interfaces require, never by a single game.
- Getting around the protection of unreleased or leaked builds. The layer runs
  games the user owns and has legitimately obtained.

## 3. Rules for building it

1. **100% Rust, our own code.** Designed from public documentation and our own
   analysis of software we own. No code is copied from other compatibility
   layers or leaked material, whatever their licence. Studying how others
   approached a problem is fine; the implementation is ours.
2. **Public sources first:** Microsoft's published GDK documentation, AMD's
   published RDNA ISA manuals, open-source GPU driver documentation for the
   texture layouts, the PE file format specification, the Direct3D 12
   specification.
3. **No personal data** in the repo (game paths, account ids).
4. **Everything has a test** that can run without a console or a specific
   game: unit tests on synthetic binaries, shaders and textures.

## 4. Crates (all under `crates/`)

| Crate | Job |
| --- | --- |
| `xbcl-pe` | Loads Windows PE images: relocations, import tables, delay-loads, TLS, exception tables. Routes each import to our implementation, a Windows system DLL, or a stub. |
| `xbcl-kernel` | The console kernel interface: title memory, threads, modules, system information. |
| `xbcl-gdk` | The GDK runtime: users and saves (offline), storage, system queries, task queues. |
| `xbcl-input` | Gamepad (XInput) plus keyboard and mouse mapped to a gamepad. |
| `xbcl-audio` | Audio through the PC's audio API; the console codecs the games ship. |
| `xbcl-gfx` | The console's Direct3D 12 variant to PC D3D12: devices, heaps, pipelines, command-list replay, present. |
| `xbcl-shader` | Recompiler from the console GPU's machine code to HLSL, then DXIL via the DirectX shader compiler. Cached on disk. |
| `xbcl-tex` | Console texture layouts (tiling, mip chains, arrays, cubes, volumes) to PC textures. |
| `xbcl-cli` | `inspect` (what a game imports and what we support), `run`, `disasm`. |

## 5. Two ways to run it

### Mode A: server does everything

The server runs the game and the whole translation, renders on its GPU, and
streams video and audio to the client. The client sends controller input
back. The client can be any device that plays video.

- Works over the internet as well as a LAN.
- Reuses StreamIt's secure transport and the experimental HTTP/3 path for the
  video stream.
- The server must be **Windows with a Direct3D 12 GPU** that supports mesh
  shaders and shader model 6.6.

### Mode B: split between server and client

The goal is to use the client's GPU too. Where the split goes matters.

**What does not work.** Splitting at the graphics command boundary. On these
consoles the CPU and GPU share one memory with no copies: the game writes
vertices, constants and textures straight into memory the GPU reads. A client
GPU would need every such write mirrored over the network. With millions of
draws per frame that is far more than a home network carries. Splitting the
CPU work across two machines is out for the same reason: game threads share
memory constantly.

**What does work.** Splits where the traffic is small and the client's GPU does
real work:

1. **Server renders at reduced resolution; client upscales.** The server sends
   the low-resolution frame plus the depth and motion data an upscaler needs;
   the client reconstructs the full-resolution picture. Games that already use
   a temporal upscaler fit this naturally.
2. **Client frame interpolation:** the server renders at a lower frame rate and
   the client generates in-between frames.
3. **Client-side audio, input and display:** mixing, latency-critical input
   handling and presentation on the client.

Mode B is therefore "server renders less, client finishes the picture", not a
shared render. It is built after Mode A works, as an optional layer on the
stream, and measured before it is promised.

## 6. How it fits StreamIt

- A new **Xbox channel** on the Channels page (see the channel system). The
  server runs `xbcl-cli run` as a separate process per session.
- Session control rides the existing authenticated, pinned HTTPS API; the
  video stream rides the same connection options as other media.
- The channel lists the user's installed game packages from a folder they
  choose; nothing is downloaded for them.
- Per-game settings (resolution, controls) live in a small file beside the
  game, written by the user's own client, never shipped.

## 7. Phases

1. **Loader and inspection.** `xbcl-pe` and `xbcl-cli inspect`: load a PE,
   resolve imports, report what is supported. Tested on synthetic PE files.
2. **Kernel and runtime stubs.** Enough of `xbcl-kernel` and `xbcl-gdk` for a
   minimal test program (built by us) to start and exit cleanly.
3. **Graphics path.** A test program that clears the screen and draws a
   triangle through `xbcl-gfx`, then the shader recompiler on shaders compiled
   from our own test sources.
4. **Textures, audio, input.**
5. **Mode A in the channel:** capture, encode, stream, controller back.
6. **Real titles:** only after the above, using games the user owns, tracked
   by which system interfaces they need, not by title.
7. **Mode B experiments:** upscaling split first.

## 8. Open questions (to settle before phase 3)

- **How game packages are stored and unpacked.** Whether the files need
  decryption on a PC, and how that can be done with keys the user legitimately
  has, is not yet established. This decides what "the user supplies the game"
  means in practice and must be answered from public information first.
- **GPU requirements.** Mesh shaders and shader model 6.6 narrow the supported
  hardware; wave-size differences between GPU vendors cost speed on some.
- **Encoding on the server:** hardware video encoders differ by vendor.
- **Latency budget** for Mode A on a LAN and over the internet.
- **Legal review** of the reverse-engineering and distribution approach before
  any phase touching real game binaries.
