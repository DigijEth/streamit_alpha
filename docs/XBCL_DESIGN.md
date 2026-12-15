# XBCL: StreamIt's Xbox compatibility layer (design)

Status: **early.** The shared foundation (`xbcl-common`) is being built first.
This document fixes scope, structure, the two ways of running it, and the
rules for how it is built.

## 1. What it is

One Rust layer that runs games from **all the Xbox consoles** the user owns,
and picks the right "core" for each game by detecting what it is, the way the
emulator cores in StreamIt are chosen.

The approach differs by console, and the dividing line is the CPU:

| Console | CPU | Approach |
| --- | --- | --- |
| Original Xbox | x86 | **Compatibility layer.** Game code runs natively; the kernel and Direct3D 8 interface are re-implemented and the NV2A GPU's work is translated. |
| Xbox One / Series (GDK) | x86-64 | **Compatibility layer.** Game code runs natively; the console libraries are re-implemented and the console GPU's shaders are recompiled for the PC GPU. |
| Xbox 360 | PowerPC (big-endian) | **Compatibility layer plus a CPU translator.** Everything except the CPU is the same kind of work; every PowerPC instruction needs translating to x86-64. Built last. |

StreamIt's **Xbox channel** uses it. The server runs the layer; the client
shows the result. Users supply their own game files. StreamIt ships no game,
no Microsoft code and no keys.

## 2. Out of scope

- Online services (Xbox Live, multiplayer servers). Offline only.
- Anything specific to one title. Compatibility work is driven by what the
  public system interfaces require, never by a single game.
- Getting around the protection of unreleased or leaked builds. The layer runs
  games the user owns and has legitimately obtained.

## 3. Rules for building it

1. **100% Rust, our own code.** Designed from public documentation, the
   published research of existing projects, and our own analysis of software we
   own. Nothing is copied from other projects or leaked material, whatever
   their licence. Reading how others solved a problem is fine; the
   implementation is ours. Their libraries are not linked in.
2. **Public sources first:** Microsoft's published GDK documentation, AMD's
   published GPU instruction manuals, community hardware documentation for the
   original Xbox, the PE file format specification, the Direct3D
   specifications, and the open homebrew SDK `nxdk` for test programs.
3. **No personal data** in the repo (game paths, account ids).
4. **Everything has a test** that runs without a console or a specific game:
   unit tests on synthetic binaries, shaders and textures.

## 4. Structure

### Detection picks the core

`xbcl-common` looks at what the user pointed at and names the console family:

- `XBEH` header: original Xbox executable.
- `XEX2` / `XEX1` header: Xbox 360 executable.
- A Windows-format executable in a folder with `MicrosoftGame.Config`: GDK
  (Xbox One / Series).
- Folders are recognised by their well-known files (`default.xbe`, `default.xex`).
- Disc images are recognised later, once their layouts are covered.

### Shared libraries (`xbcl-common`), written once

| Library | What it does | Used by |
| --- | --- | --- |
| **detect** | The detection above. | All |
| **handles** | NT-style handle table for kernel objects (threads, events, files). Each console maps its own function names and numbers onto it. | All |
| **vfs** | Console drive letters and paths to host folders; writes go to an overlay so the game folder is never modified. | All |
| **core interface** | What every core provides: load, run, frames, audio, input. | All |
| **loaders** | PE image loading; the other formats build on it. | All |
| **x86 runner** | Memory layout, thread setup, exception handling and call bridging for running game code natively. | Xbox, One, Series |
| **audio** | Mixing and codecs (XMA among them). | 360, Series |
| **input** | Gamepad plus keyboard and mouse mapped to a gamepad. | All |
| **gpu backend** | One PC Direct3D 12 backend that every console's graphics translator outputs to. | All |
| **capture** | Frame and audio capture for streaming. | All |

### Per-console crates (only what differs)

| Crate | Job |
| --- | --- |
| `xbcl-xbox` | Original Xbox: kernel and Direct3D 8 interface, NV2A translation. |
| `xbcl-gdk` | One / Series: GDK runtime, console Direct3D 12 variant, GPU shader recompiler (`xbcl-shader`) and texture layouts (`xbcl-tex`). |
| `xbcl-x360` + `xbcl-ppc` | 360: system libraries and Xenos GPU translation, plus the PowerPC-to-x86-64 translator. |
| `xbcl-cli` | `inspect` (what a game imports and what we support), `run`, `disasm`. |

## 5. Two ways to run it

### Mode A: server does everything

The server runs the game and the whole translation, renders on its GPU, and
streams video and audio to the client. The client sends controller input
back. The client can be any device that plays video.

- Works over the internet as well as a LAN.
- Reuses StreamIt's secure transport and the experimental HTTP/3 path for the
  video stream.
- The server must be **Windows with a Direct3D 12 GPU**; the GDK core also
  needs mesh shaders and shader model 6.6.

### Mode B: split between server and client

The goal is to use the client's GPU too. Where the split goes matters.

**What does not work.** Splitting at the graphics command boundary. On the
newer consoles the CPU and GPU share one memory with no copies: the game
writes vertices, constants and textures straight into memory the GPU reads. A
client GPU would need every such write mirrored over the network, which is far
more than a home network carries. Splitting the CPU work across two machines
is out for the same reason: game threads share memory constantly.

**What does work.** Splits where the traffic is small and the client's GPU does
real work:

1. **Server renders at reduced resolution; client upscales.** The server sends
   the low-resolution frame plus the depth and motion data an upscaler needs.
2. **Client frame interpolation:** the server renders at a lower frame rate and
   the client generates in-between frames.
3. **Client-side audio, input and display.**

Mode B is "server renders less, client finishes the picture", not a shared
render. It is built after Mode A works, and measured before it is promised.

## 6. How it fits StreamIt

- A new **Xbox channel** on the Channels page. The server runs the layer as a
  separate process per session.
- Session control rides the existing authenticated, pinned HTTPS API; the
  video stream rides the same connection options as other media.
- The channel lists the user's game files from a folder they choose; nothing
  is downloaded for them.
- Per-game settings live in a small file beside the game, written by the
  user's own client, never shipped.

## 7. Phases

1. **`xbcl-common`:** detection, handle table, file-system overlay, the core
   interface. All testable on synthetic data.
2. **Loaders and inspection:** PE loading and `xbcl-cli inspect`.
3. **Original Xbox core**, using nxdk test programs (open homebrew, no
   commercial games), then real titles the user owns.
4. **GDK core** (One / Series).
5. **Mode A in the channel:** capture, encode, stream, controller back.
6. **Xbox 360 core**, starting with the PowerPC translator.
7. **Mode B experiments:** upscaling split first.

## 8. Open questions

- **How game packages are stored and unpacked** on each console, and how that
  can be done with keys the user legitimately has. Decides what "the user
  supplies the game" means in practice; to be answered from public information
  first.
- **GPU requirements.** Mesh shaders and shader model 6.6 narrow the supported
  hardware for the GDK core; GPU wave-size differences cost speed on some.
- **Encoding on the server:** hardware video encoders differ by vendor.
- **Latency budget** for Mode A on a LAN and over the internet.
- **Legal review** of the reverse-engineering and distribution approach before
  any phase touching real game binaries.
