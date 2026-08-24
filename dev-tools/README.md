# Dev-tools setup (native desktop client)

Building `crates/streamit-media-player` (and anything that depends on it —
`apps/frontend`'s desktop target) requires two things on disk that are
**not** checked into this repo, because they're large binary toolchain
dependencies, not project source or redistributable assets. `.cargo/config.toml`
at the repo root points at them via `~/.streamit-dev-tools/` (i.e.
`C:\Users\<you>\.streamit-dev-tools\`), so any machine building this repo
needs that directory populated the same way once.

## 1. FFmpeg dev package → `~/.streamit-dev-tools/ffmpeg-n9.0-win64-lgpl-shared/`

`ffmpeg-sys-next` needs FFmpeg's headers + import libs (`.lib`) + runtime
DLLs to link against — not the same thing as `ffmpeg.exe`/`ffprobe.exe`
(those are just CLI tools; this is the actual C library).

- **Source**: BtbN/FFmpeg-Builds — https://github.com/BtbN/FFmpeg-Builds/releases/tag/latest
- **Exact file**: `ffmpeg-n9.0-latest-win64-lgpl-shared-9.0.zip`
- **Direct URL**: https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.0-latest-win64-lgpl-shared-9.0.zip
- **Why this exact one, not `master-latest`**: the `n9.0` tag is
  version-matched to `ffmpeg-next`/`ffmpeg-sys-next` 9.0.0 (what
  `crates/streamit-media-player/Cargo.toml` pins) and to the FFmpeg version
  already bundled in `installer/bundled-deps/` for the server's
  `ffmpeg.exe`/`ffprobe.exe`. The rolling `master-latest` build was tried
  first and doesn't work cleanly — it's ahead of any tagged `ffmpeg-next`
  release, causing dozens of "non-exhaustive match"/"cannot find value"
  compile errors from renamed/added enum variants across `ffmpeg-next`'s
  own source (real upstream API drift, not a bug in this project's code).
- Extract the zip; the resulting `ffmpeg-n9.0-latest-win64-lgpl-shared-9.0/`
  folder (containing `bin/`, `lib/`, `include/`) should be placed/renamed to
  `~/.streamit-dev-tools/ffmpeg-n9.0-win64-lgpl-shared/`.
- **Verify**: archive SHA-256 should be
  `5f85d0374f1d68196654c08f60a6655be7e7e0bae4b23f17f654494b70e8a265`
  (checked against the release's own `checksums.sha256`).

## 2. libclang 18.1.1 → `~/.streamit-dev-tools/libclang-18.1.1/`

`bindgen` (used by `ffmpeg-sys-next`'s build script) needs `libclang.dll` to
parse FFmpeg's C headers. **Do not use whatever LLVM is newest on this
machine's PATH** — as of writing that's LLVM 22.1.0, which has a real
struct-layout computation bug for the `x86_64-pc-windows-msvc` target: it
silently emits *opaque, 1-byte placeholder structs* for things bindgen
can't fully lay out (confirmed on something as simple as the standard C
`struct tm`), while still recording the *correct* expected size in its own
generated compile-time assertions — so the crate fails to compile with
`attempt to compute 1_usize - N_usize, which would overflow` errors that
have nothing to do with FFmpeg at all. Older/mainstream LLVM 18.1.1 does
not have this bug.

- **Source**: the `libclang` PyPI wheel (a small, standalone `libclang.dll`
  redistribution — not the full ~1GB LLVM toolchain, which isn't needed
  since `ffmpeg-sys-next`'s bindgen dependency uses the `"runtime"` feature,
  i.e. dynamic-loads `libclang.dll` directly rather than spawning a real
  `clang.exe`)
- **Exact file**: `libclang-18.1.1-py2.py3-none-win_amd64.whl` (~26MB)
- **Direct URL**: https://files.pythonhosted.org/packages/0b/2d/3f480b1e1d31eb3d6de5e3ef641954e5c67430d5ac93b7fa7e07589576c7/libclang-18.1.1-py2.py3-none-win_amd64.whl
- A `.whl` is just a zip file — extract it (e.g. `unzip libclang-18.1.1-py2.py3-none-win_amd64.whl -d libclang-18.1.1`)
  directly into `~/.streamit-dev-tools/libclang-18.1.1/`. `.cargo/config.toml`
  points `LIBCLANG_PATH` at
  `libclang-18.1.1/libclang-18.1.1.data/platlib/clang/native/` inside it,
  where `libclang.dll` actually ends up.

## Why `BINDGEN_EXTRA_CLANG_ARGS` is also needed

Unlike a real `clang.exe` invocation, `bindgen` calling into `libclang.dll`
directly via its C API gets none of the MSVC-toolchain auto-detection a
real `clang` binary performs (locating the Visual Studio/Windows SDK
install via the registry). `.cargo/config.toml` passes the MSVC/Windows SDK
include paths explicitly, hardcoded to this machine's actual install
(VS2022 Professional, Windows 10.0.26100.0 SDK). If Visual Studio is ever
reinstalled/updated to a different version, update the paths in
`.cargo/config.toml`'s `BINDGEN_EXTRA_CLANG_ARGS` to match (check
`C:\Program Files\Microsoft Visual Studio\2022\<edition>\VC\Tools\MSVC\<version>\include`
and `C:\Program Files (x86)\Windows Kits\10\Include\<version>`).
