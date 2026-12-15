# Builds both StreamIt apps and their installers.
#
#   Double-click build-installers.bat (it runs this script), or:
#   powershell -ExecutionPolicy Bypass -File build-installers.ps1
#
# Steps: release server, release web UI, release desktop client, then both
# Inno Setup installers. The installers end up in installer\Output\.
# Nothing is installed or launched.

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

function Step($text) { Write-Host "`n=== $text" -ForegroundColor Cyan }
function Fail($text) { Write-Host "`nFAILED: $text" -ForegroundColor Red; exit 1 }

# --- Tools -------------------------------------------------------------
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$ffmpegBin = Join-Path $env:USERPROFILE '.streamit-dev-tools\ffmpeg-n9.1-win64-lgpl-shared\bin'
$env:PATH = "$cargoBin;$ffmpegBin;$env:PATH"
# libclang include paths for the FFmpeg bindings (set once per user).
$bindgen = [Environment]::GetEnvironmentVariable('BINDGEN_EXTRA_CLANG_ARGS', 'User')
if ($bindgen) { $env:BINDGEN_EXTRA_CLANG_ARGS = $bindgen }

$iscc = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
    'C:\Program Files\Inno Setup 6\ISCC.exe'
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Fail 'cargo (Rust) was not found.' }
if (-not (Get-Command dx -ErrorAction SilentlyContinue)) { Fail 'dx (Dioxus CLI) was not found. Install it with: cargo install dioxus-cli' }
if (-not (Test-Path (Join-Path $ffmpegBin 'avcodec-63.dll'))) { Fail "FFmpeg 9.1 not found at $ffmpegBin (see dev-tools\README.md)." }
if (-not $iscc) { Fail 'Inno Setup 6 (ISCC.exe) was not found.' }
foreach ($f in 'ffmpeg.exe', 'ffprobe.exe', 'fpcalc.exe', 'avcodec-63.dll') {
    if (-not (Test-Path (Join-Path 'installer\bundled-deps' $f))) { Fail "installer\bundled-deps\$f is missing (see installer\bundled-deps\SOURCES.md)." }
}

# --- Server ------------------------------------------------------------
Step 'Server (release)'
cargo build --release -p server
if ($LASTEXITCODE -ne 0) { Fail 'the server build failed.' }

# --- Web UI (served by the server) ---------------------------------------
Step 'Web UI (release)'
$webOut = 'target\dx\streamit_client\release\web'
# Start clean so the installer only gets files from this build.
if (Test-Path $webOut) { Remove-Item -Recurse -Force $webOut }
Push-Location apps\frontend
dx build --platform web --release
$webExit = $LASTEXITCODE
Pop-Location
# dx's wasm-opt step is known to crash on this machine; the unoptimised
# output it leaves behind is complete, so judge by the output, not the exit code.
if (-not (Test-Path "$webOut\public\index.html")) { Fail 'the web UI build produced no output.' }
if ($webExit -ne 0) { Write-Host 'Note: dx reported an error (usually wasm-opt); the web output is present and is used.' -ForegroundColor Yellow }

# --- Desktop client ------------------------------------------------------
Step 'Desktop client (release)'
Push-Location apps\frontend
dx build --platform desktop --release
$desktopExit = $LASTEXITCODE
Pop-Location
$clientDir = 'target\dx\streamit_client\release\windows\app'
if ($desktopExit -ne 0 -or -not (Test-Path "$clientDir\streamit_client.exe")) { Fail 'the desktop client build failed.' }
if (-not (Test-Path "$clientDir\assets\*")) { Fail 'the client build has no assets folder (the app would look unstyled).' }

# --- Installers ----------------------------------------------------------
Step 'Installers'
Push-Location installer
& $iscc /Q streamit-server.iss
if ($LASTEXITCODE -ne 0) { Pop-Location; Fail 'the server installer failed.' }
& $iscc /Q streamit-client.iss
if ($LASTEXITCODE -ne 0) { Pop-Location; Fail 'the client installer failed.' }
Pop-Location

Step 'Done'
Get-ChildItem installer\Output\*.exe | ForEach-Object {
    Write-Host ("{0}  ({1:N1} MB, {2})" -f $_.FullName, ($_.Length / 1MB), $_.LastWriteTime)
}
