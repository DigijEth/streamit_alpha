# Bundled Dependency Sources

Binaries staged here for the StreamIt Windows installer. All are official,
static, x86_64 Windows builds fetched directly from each project's GitHub
Releases. Do not swap these for builds from unofficial mirrors.

## ffmpeg.exe / ffprobe.exe

- **Source project**: FFmpeg (https://ffmpeg.org)
- **Build provider**: BtbN/FFmpeg-Builds (official community CI that publishes
  ready-to-use static Windows/Linux FFmpeg binaries — the build referenced by
  FFmpeg's own "Download" page for Windows)
- **Release page**: https://github.com/BtbN/FFmpeg-Builds/releases/tag/latest
- **Exact archive downloaded**: `ffmpeg-n9.0-latest-win64-lgpl-9.0.zip`
- **Download URL**: https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.0-latest-win64-lgpl-9.0.zip
- **FFmpeg version**: `n9.0.1-4-gb3ef323dd2-20260817` (FFmpeg 9.0.1 release branch, static build dated 2026-08-17)
- **Build variant**: `lgpl` (static) — chosen over the `gpl`/`gpl-shared`/`lgpl-shared`
  variants offered in the same release. Confirmed via `ffmpeg -version`
  configuration string: built with `--enable-version3` and **without**
  `--enable-gpl`, and with GPL-only components explicitly disabled
  (`--disable-libx264 --disable-libx265 --disable-libxavs2 --disable-libxvid
  --disable-frei0r --disable-librubberband --disable-avisynth --disable-whisper`).
- **License**: LGPL v2.1 (upgraded to **LGPL v3** because of `--enable-version3`,
  which pulls in a small number of LGPLv3-only components). No GPL-licensed
  code is linked in. This is the cleaner variant for StreamIt to redistribute
  without triggering GPL copyleft obligations on the rest of the installer.
- **Archive SHA-256**: `3cfc7830eca31b5bf28476c8831d8d61babbe6ca01654b31dbfdfdee5c379806`
  — verified against the release's published `checksums.sha256`
  (https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/checksums.sha256), match confirmed.
- **Extracted from**: `ffmpeg-n9.0-latest-win64-lgpl-9.0/bin/ffmpeg.exe` and
  `.../bin/ffprobe.exe` inside the archive.

| File | Size (bytes) | SHA-256 |
|---|---|---|
| ffmpeg.exe | 114,403,328 | `3686e46730b09c1abe44dcb9ce86261fe3927e30c22cc8e1f44646844a4e909c` |
| ffprobe.exe | 114,197,504 | `435a8a0b3ad58930c0ea1b60e8b658264a397c9c60533d121bb91e72c943ec82` |

**Verified working** (run 2026-08-17, on Windows, via PowerShell):

```
> ffmpeg.exe -version
ffmpeg version n9.0.1-4-gb3ef323dd2-20260817 Copyright (c) 2000-2026 the FFmpeg developers
...

> ffprobe.exe -version
ffprobe version n9.0.1-4-gb3ef323dd2-20260817 Copyright (c) 2007-2026 the FFmpeg developers
...
```

Both executables launched successfully and printed a real version string
matching the archive's build.

## fpcalc.exe

- **Source project**: Chromaprint / AcoustID (https://acoustid.org/chromaprint)
- **Release page**: https://github.com/acoustid/chromaprint/releases/tag/v1.6.1
- **Exact archive downloaded**: `chromaprint-fpcalc-1.6.1-windows-x86_64.zip`
- **Download URL**: https://github.com/acoustid/chromaprint/releases/download/v1.6.1/chromaprint-fpcalc-1.6.1-windows-x86_64.zip
- **Version**: 1.6.1
- **License**: LGPL v2.1 (Chromaprint library and the `fpcalc` command-line
  tool are both LGPL-2.1; `fpcalc` itself statically links a small FFmpeg
  decoding shim also built LGPL for this release, per Chromaprint's own
  release process).
- **Archive size**: 1,816,911 bytes

| File | Size (bytes) | SHA-256 |
|---|---|---|
| fpcalc.exe | 4,146,176 | `00dcc56d911f2dea84737aa9dc8e2d118c9eb7a037d815d1ed001d8593e8fbee` |

**Verified working** (run 2026-08-17, on Windows, via PowerShell):

```
> fpcalc.exe -version
fpcalc version 1.6.1 (FFmpeg Lavc62.11.100 Lavf62.3.100 SwR6.1.100)
```

Executable launched successfully and printed a real version string.

## avcodec-63.dll / avformat-63.dll / avutil-61.dll / swscale-10.dll / swresample-7.dll / avfilter-12.dll / avdevice-63.dll

- **Source project**: FFmpeg (https://ffmpeg.org)
- **Build provider**: BtbN/FFmpeg-Builds (same trusted publisher as
  ffmpeg.exe/ffprobe.exe above)
- **Release page**: https://github.com/BtbN/FFmpeg-Builds/releases/tag/latest
- **Exact archive downloaded**: `ffmpeg-n9.0-latest-win64-lgpl-shared-9.0.zip`
- **Download URL**: https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.0-latest-win64-lgpl-shared-9.0.zip
- **FFmpeg version**: n9.0.1 release branch — deliberately the `shared` build
  from the **same `n9.0` release tag** as ffmpeg.exe/ffprobe.exe above (not
  the newer rolling `master-latest` tag), so the desktop client's native
  player (`streamit-media-player`, which links `avcodec`/`avformat`/etc.
  directly via `ffmpeg-next`/`ffmpeg-sys-next` 9.0.0) and the server's
  transcode subprocess stay on the exact same FFmpeg version.
- **Build variant**: `lgpl-shared` — the dynamic-library counterpart of the
  `lgpl` static variant already used for ffmpeg.exe/ffprobe.exe (same
  license reasoning: no GPL-licensed code linked in).
- **Archive SHA-256**: `5f85d0374f1d68196654c08f60a6655be7e7e0bae4b23f17f654494b70e8a265`
  — verified against the release's published `checksums.sha256`, match
  confirmed.
- **Extracted from**: `ffmpeg-n9.0-latest-win64-lgpl-shared-9.0/bin/*.dll`
  inside the archive (the corresponding `lib/*.lib` import libraries and
  `include/` headers, from the same archive, are used at build time only —
  not bundled in the installer).

| File | Size (bytes) | SHA-256 |
|---|---|---|
| avcodec-63.dll | 71,069,184 | `83f749bf21c86d71c4b5c6053c5ffffd5dbd67a3144b7210d8e686a0a2d11db` |
| avdevice-63.dll | 3,923,968 | `d2fcfffcab8acea81a869b40c97445894998b8be28727ca8167ef45d44dcb7` |
| avfilter-12.dll | 30,014,976 | `ef5bc68e5bfb0a9e394a5ae2765a4c8b79ff401d2237cf736e0dbf34245bda3` |
| avformat-63.dll | 22,153,728 | `c29671a84fce3043a22e2368ddd80c9680831b17e65d8033afe0425aca6085b` |
| avutil-61.dll | 2,939,392 | `f044bbda47b4812484628f695404e63a902207968dedbe49f2785848d6d858` |
| swresample-7.dll | 722,944 | `65fae8757e6b37508bbd993c7a0db2a15d4df62993d32c950280ae13e7b1f36` |
| swscale-10.dll | 2,479,616 | `89b580a2554bd24bf4b29aef9ef490174127043cb9b43463f6857adc88ceb40` |

Not independently smoke-tested standalone (unlike ffmpeg.exe/ffprobe.exe
above, these are libraries, not executables) — verified instead by linking
`streamit-media-player` against them and confirming `streamit_client.exe`
launches and opens its window successfully with them present alongside it.

## Summary

| Binary | Version | License | Size | Runs & prints version? |
|---|---|---|---|---|
| ffmpeg.exe | n9.0.1 (static, LGPL build) | LGPL v3 (no GPL components) | 114,403,328 bytes (~109 MB) | Yes |
| ffprobe.exe | n9.0.1 (static, LGPL build) | LGPL v3 (no GPL components) | 114,197,504 bytes (~109 MB) | Yes |
| fpcalc.exe | 1.6.1 | LGPL v2.1 | 4,146,176 bytes (~4.0 MB) | Yes |

All three files were downloaded directly from their projects' official GitHub
Releases (no third-party mirrors), and for ffmpeg/ffprobe the archive
SHA-256 was verified against the publisher's own checksums file before
extraction.
