; StreamIt Media Server - Inno Setup installer script
;
; Packages the "streamit_server.exe" binary (crates/server - which now has
; its own tray icon built in, see below), its built `apps/frontend` web
; bundle, and the three bundled FFmpeg/Chromaprint dependency binaries into
; a normal per-machine Windows installer: Program Files-style install dir,
; a Start Menu shortcut that launches the app directly in its normal
; interactive (tray + auto-open-browser) mode, an *optional* install-time
; task to also register it as a Windows Service, and a clean uninstaller
; that reverses all of it.
;
; # Tray is now built into streamit_server.exe - apps/tray is NOT packaged
;
; `crates/server/src/tray/mod.rs`'s module doc comment confirms this: the
; tray icon (and the "Open Web UI"/"View Logs"/"Open Data Folder"/
; "Restart"/"Exit" menu it drives) used to live in a standalone `apps/tray`
; binary that talked to a separately-running "StreamItServer" Windows
; Service purely from the outside, via the SCM. It's now merged directly
; into `crates/server` and runs the actual axum server in-process instead
; (see `crates/server/src/main.rs`'s module doc comment: a normal
; double-click/Start-Menu/terminal launch on Windows always goes through
; `tray::run_with_tray`, which owns the win32 message loop on the main
; thread while the server runs on a background thread of the same
; process). `apps/tray` itself hasn't been deleted from the workspace, but
; it is no longer part of this installer's default package, has no [Files]
; entry below, and gets no Startup-folder autostart entry - there's nothing
; left for a separate tray binary to do that streamit_server.exe doesn't
; already do itself when launched normally.
;
; # Service registration is now an OPTIONAL install-time task
;
; `crates/server` still does NOT have a "--install-service" flag (confirmed
; by reading crates/server/src/main.rs and src/service.rs): the binary only
; *detects* whether it was launched by the Service Control Manager
; (`service::try_run_as_service`, via `service_dispatcher::start`) and, if
; so, runs the service lifecycle headlessly (no tray, no browser-open -
; Session 0 has no UI to show either in). Registering the service in the
; SCM's database in the first place is still explicitly documented in
; service.rs as "the installer's job" - this script still does that via
; `sc create` in the [Run] section below, using the exact service name
; ("StreamItServer") and display name ("StreamIt Media Server")
; crates/server/src/service.rs hard-codes as SERVICE_NAME/
; SERVICE_DISPLAY_NAME - but now only when the "service" [Tasks] checkbox
; (unchecked by default) is selected at install time. Per the actual
; predominant single-user desktop-app use case, the out-of-the-box default
; is simply: install the app, launch it like any other desktop app, done -
; no SCM, no HKLM service key, no admin-elevated background process the
; user never asked for. Checking the box gets you the old always-on,
; starts-before-login behavior, unchanged in every other respect.
;
; # apps/frontend web bundling
;
; `crates/config/src/lib.rs`'s `default_frontend_static_dir()` resolves to
; "<the running exe's own directory>\web" (exe-relative, not cwd-relative -
; same reasoning as `default_data_dir()` below), and that function's own
; doc comment spells out the contract this installer must honor: "the
; installer/release build must honor: apps/frontend's `dx build --release`
; (\"web\" platform target) output belongs in a `web/` folder placed
; directly next to streamit_server.exe." `crates/server/src/main.rs`'s
; `run()` serves `<static_dir>/index.html` (and falls back to it for any
; unresolved path, as the SPA shell) at `/` - if that file isn't there, `/`
; 404s, so this is not optional for a zero-configuration install. This
; script's [Files] section copies the *contents* of `dx build --release`'s
; own output directory for the "web" platform
; (target\dx\streamit_client\release\web\public - confirmed by inspecting
; that directory after a real build: it contains index.html directly at its
; root, plus an assets\ subfolder) into "{app}\web".
;
; # ffmpeg/ffprobe/fpcalc discovery
;
; Unchanged from before - crates/transcode/src/binary.rs and
; crates/media-analysis/src/fingerprint.rs resolve these three tools via
; the FFMPEG_PATH/FFPROBE_PATH/FPCALC_PATH env vars (falling back to bare
; PATH lookup only if unset). A machine-wide (HKLM\...\Session
; Manager\Environment) env var change is NOT reliably visible to a service
; process started in the same install session (the SCM inherits its
; environment block at boot, not per-launch), so instead this script writes
; a REG_MULTI_SZ "Environment" value directly under this service's own
; registry key (HKLM\SYSTEM\CurrentControlSet\Services\StreamItServer\
; Environment) - the documented, immediate-effect, per-service environment
; mechanism the SCM re-reads on every start of that specific service, no
; reboot required. This registry write only makes sense (and only runs) as
; part of the same optional "service" task as the `sc create` call above it
; - see that section's comment for why it's grouped there rather than run
; unconditionally.
;
; # Data directory
;
; crates/config/src/lib.rs's `default_data_dir()` resolves to
; "<the running exe's own directory>\data" (exe-relative, not cwd-relative,
; specifically so it's correct under the SCM too - see that function's doc
; comment). This script pre-creates "{app}\data" via [Dirs] so that exact
; directory exists from first launch, service or otherwise. Server logs
; always go to "<data_dir>\logs\streamit-server.log" (crates/server/src/
; logging.rs's `log_file_path` - the exact path convention the in-process
; tray's own "View Logs" menu item opens), i.e. "{app}\data\logs\
; streamit-server.log" for a normal install - nothing extra to package or
; configure for that; the directory is created at first run.
;
; Build everything first:
;   $env:Path = "C:\Users\mdavi\.cargo\bin;" + $env:Path
;   cargo build --release -p server
;   cd apps\frontend
;   dx build --release
;   cd ..\..
; which produces:
;   target\release\streamit_server.exe
;   target\dx\streamit_client\release\web\public\index.html (+ assets\)
;
; Then compile this script:
;   "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" installer\streamit-server.iss
; Output installer is written to installer\Output\.

#define MyAppName "StreamIt Media Server"
#define MyAppVersion "0.1.0"
#define MyAppPublisher "StreamIt"
#define MyServerExeName "streamit_server.exe"
#define MyServiceName "StreamItServer"
#define MyServiceDisplayName "StreamIt Media Server"
#define MyBuildOutDir "..\target\release"
; apps/frontend's package is still named "frontend" (Cargo.toml), but its
; `[[bin]]` was renamed to "streamit_client" in the client-rename stage
; (apps/frontend/Cargo.toml), and `dx build` names its per-platform output
; directory after the *bin*, not the package - confirmed by an actual build:
; the "web" platform's output now lands at
; target\dx\streamit_client\release\web\public, not
; target\dx\frontend\release\web\public. Must track that bin name, not the
; package name.
#define MyFrontendBuildDir "..\target\dx\streamit_client\release\web\public"
#define MyBundledDepsDir "bundled-deps"
; The real app icon (repo root's branding\streamit.ico) - same file
; crates/server/build.rs + streamit_server.rc already embed into
; streamit_server.exe's own PE resources (see [Setup]'s SetupIconFile below
; and the [Icons] section's comment for how the two relate).
#define MyIconFile "..\branding\streamit.ico"

[Setup]
; Fixed AppId (GUID) - keep this stable across releases so upgrades install
; over the previous version instead of side-by-side. Distinct from the
; desktop client installer's AppId (streamit-client.iss) - these are two
; separate products that can both be installed at once. Already set from a
; prior stage - DO NOT change this value in future edits: the [Code]
; section's silent-uninstall-previous-version logic below hardcodes this
; exact same GUID to locate this product's uninstall registry key
; (Inno Setup itself names that key "<AppId>_is1"), so the two must always
; stay in sync.
AppId={{6C2E9C0A-6F0E-4C36-9C7C-2A9E6B7B2D41}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\StreamIt Server
DefaultGroupName=StreamIt Server
DisableProgramGroupPage=yes
; Program Files is the default install location regardless of whether the
; optional Windows Service task ends up selected, so admin rights are still
; required unconditionally here (writing the per-service registry
; Environment value, when that task IS selected, also needs HKLM access).
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=Output
OutputBaseFilename=StreamItServer-Setup-{#MyAppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; The installer .exe's own icon (shown in Explorer/taskbar for
; StreamItServer-Setup-*.exe itself, before anything is installed) - the
; real StreamIt icon, not Inno's generic default. Distinct from
; UninstallDisplayIcon below, which points at the *installed* app's own exe
; (already carrying the same icon embedded in its PE resources - see
; build.rs/streamit_server.rc - so it needs no IconFilename override here).
SetupIconFile={#MyIconFile}
UninstallDisplayIcon={app}\{#MyServerExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
; Unchecked by default - the predominant use case (per the actual reported
; usage) is a single desktop user who just wants to launch the app
; normally, not an always-on background service registered in the SCM.
; Checking this restores the previous installer's behavior exactly: the
; [Run] section below registers+starts the "StreamItServer" service only
; when this task is selected - see this script's header comment.
Name: "service"; Description: "Also install as a background Windows Service that starts automatically, even before login (advanced)"; Flags: unchecked

[Dirs]
; Pre-create the exact data directory crates/config's default_data_dir()
; resolves to for an exe living at "{app}\streamit_server.exe" - see this
; script's header comment. LocalSystem (the service's default account, used
; because [Run]'s "sc create" below doesn't pass an "obj=" account) already
; has full access to anything under Program Files, so no extra ACL work is
; needed here even when the optional service task is selected.
Name: "{app}\data"

[Files]
Source: "{#MyBuildOutDir}\{#MyServerExeName}"; DestDir: "{app}"; Flags: ignoreversion
; apps/frontend's `dx build --release` ("web" platform) output - copied
; flat into "{app}\web" so "{app}\web\index.html" exists, matching
; crates/config's `default_frontend_static_dir()` exactly. See this
; script's header comment.
Source: "{#MyFrontendBuildDir}\*"; DestDir: "{app}\web"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#MyBundledDepsDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\fpcalc.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; Launches streamit_server.exe directly, in its normal interactive mode
; (tray icon + auto-open the browser once the server's listening - see
; crates/server/src/tray/mod.rs) - NOT via the SCM/Windows Service, even if
; the optional "service" task above was also selected. No separate tray
; binary/shortcut anymore - see this script's header comment. No desktop
; shortcut: this installer never created one before, and none is added
; here either.
;
; No IconFilename= on either entry below: streamit_server.exe already has
; the real StreamIt icon embedded directly in its own PE resources (see
; crates/server/build.rs + streamit_server.rc, which link in the same
; branding\streamit.ico this script's SetupIconFile= above uses), so a
; shortcut targeting "{app}\{#MyServerExeName}" (or "{uninstallexe}", itself
; built from that same exe's resources) already inherits the correct icon
; for free - a separate IconFilename= pointing at the .ico would just be a
; second, redundant source of truth for the same picture.
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyServerExeName}"
Name: "{group}\{cm:UninstallProgram,StreamIt Server}"; Filename: "{uninstallexe}"

[Run]
; --- Optional: register + start the Windows Service ---------------------
; Only runs when the "service" task (see [Tasks] above) was selected at
; install time - every entry in this block is skipped entirely otherwise,
; so a default install registers no service at all.
;
; No "--install-service" flag exists on streamit_server.exe (confirmed by
; reading crates/server/src/main.rs/service.rs) - registration is done here
; via a plain "sc create", exactly as service.rs's own doc comment
; anticipates. Stop+delete any pre-existing registration first (e.g. a
; re-run of this installer over a previous install with the task selected
; both times) - sc.exe's exit code is not checked by Inno's [Run] on its
; own, so these two are safe no-ops the first time the service doesn't
; exist yet.
Filename: "{sys}\sc.exe"; Parameters: "stop {#MyServiceName}"; Flags: runhidden; StatusMsg: "Stopping any existing StreamIt Media Server service..."; Tasks: service
Filename: "{sys}\sc.exe"; Parameters: "delete {#MyServiceName}"; Flags: runhidden; StatusMsg: "Removing any existing StreamIt Media Server service registration..."; Tasks: service
Filename: "{sys}\sc.exe"; Parameters: "create {#MyServiceName} binPath= ""{app}\{#MyServerExeName}"" start= auto DisplayName= ""{#MyServiceDisplayName}"""; Flags: runhidden; StatusMsg: "Registering StreamIt Media Server service..."; Tasks: service
Filename: "{sys}\sc.exe"; Parameters: "description {#MyServiceName} ""StreamIt background media server (streams your library over the LAN)."""; Flags: runhidden; Tasks: service
Filename: "{sys}\sc.exe"; Parameters: "failure {#MyServiceName} reset= 86400 actions= restart/5000/restart/5000/restart/5000"; Flags: runhidden; Tasks: service
; Per-service FFMPEG_PATH/FFPROBE_PATH/FPCALC_PATH - see this script's
; header comment for why this is a per-service registry Environment value
; rather than a machine-wide env var, and why it's grouped into this same
; task-gated block (it targets this service's own registry key, which only
; exists once "sc create" above has actually run).
Filename: "{sys}\reg.exe"; Parameters: "add ""HKLM\SYSTEM\CurrentControlSet\Services\{#MyServiceName}"" /v Environment /t REG_MULTI_SZ /d ""FFMPEG_PATH={app}\ffmpeg.exe\0FFPROBE_PATH={app}\ffprobe.exe\0FPCALC_PATH={app}\fpcalc.exe"" /f"; Flags: runhidden; StatusMsg: "Configuring FFmpeg/Chromaprint paths for the service..."; Tasks: service
; Start it - auto-start already set by "sc create ... start= auto" above.
Filename: "{sys}\sc.exe"; Parameters: "start {#MyServiceName}"; Flags: runhidden; StatusMsg: "Starting StreamIt Media Server service..."; Tasks: service
; --- Launch the app for the user who's installing right now -------------
; Normal interactive launch (tray + auto-open-browser), same binary/mode as
; the Start Menu shortcut above - independent of whether the optional
; service task was selected.
Filename: "{app}\{#MyServerExeName}"; Description: "Launch StreamIt Media Server now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Reverse order: kill any running interactive instance first (it's just
; talking to its own in-process server, no external state of its own to
; lose), then stop+deregister the service - if one was ever registered;
; sc.exe's exit code isn't checked here either, so this is a safe no-op for
; the (now-common) case where the optional service task was never selected
; - before the [UninstallDelete] step below deletes streamit_server.exe out
; from under a still-running process.
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyServerExeName}"; Flags: runhidden; RunOnceId: "KillServer"
Filename: "{sys}\sc.exe"; Parameters: "stop {#MyServiceName}"; Flags: runhidden; RunOnceId: "StopService"
Filename: "{sys}\sc.exe"; Parameters: "delete {#MyServiceName}"; Flags: runhidden; RunOnceId: "DeleteService"

[UninstallDelete]
; The service's own registry key (and the Environment value under it), if
; it was ever created, is removed by "sc delete" above as part of normal
; SCM service deletion - no separate registry cleanup needed. Clean up any
; data/logs the running server wrote next to itself, plus the packaged web
; bundle, so nothing lingers post-uninstall.
Type: filesandordirs; Name: "{app}"

[Code]
// --- Auto-uninstall any previous version before installing this one -------
//
// AppId (see [Setup] above) is a stable per-product GUID, so Inno Setup
// already treats a repeat install as an in-place upgrade by default (same
// {app} directory, same entry in "Programs and Features" - no side-by-side
// duplicate). That default alone still isn't a full "clean slate" though:
// this version's [Files]/[Icons]/[Run] only ever *add to or overwrite*
// {app} - they never run the *previous* installed version's own
// [UninstallRun]/[UninstallDelete] steps first. During this project's
// active iteration that matters concretely: an older build's
// [UninstallDelete] might cover a different set of paths, or an older
// build's service registration might use a binPath/description this
// version's [Run] block never touches because it assumes "sc create" is
// starting from nothing. So on top of Inno's built-in upgrade handling,
// explicitly detect a previously-installed version via the uninstall
// registry key Inno Setup itself writes on every install
// (HKLM\...\Uninstall\<AppId>_is1, keyed by the exact AppId above) and run
// *that older version's own* uninstaller completely silently - which in
// turn runs whatever that older version's [UninstallRun] (stop/delete the
// service, taskkill the running exe) and [UninstallDelete] (wipe {app})
// steps were - before this installer's own [Files]/[Run] section ever
// touches disk. This is the standard Inno Setup "auto-uninstall previous
// version" recipe (RegQueryStringValue + Exec of the found
// UninstallString), not anything StreamIt-specific.
const
  // Must match [Setup]'s AppId above exactly - see that section's comment.
  UninstallRegKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{6C2E9C0A-6F0E-4C36-9C7C-2A9E6B7B2D41}_is1';

// Reads the previous version's own UninstallString (the exact command its
// installer registered to uninstall itself) out of the registry key above.
// Checks HKLM first (this installer, and any prior version built the same
// way, both require PrivilegesRequired=admin and so register per-machine
// under HKLM), falling back to HKCU only in case some other build of this
// product was ever installed per-user. Returns '' if no previous version is
// found under either.
function GetUninstallString(): String;
var
  sUnInstallString: String;
begin
  sUnInstallString := '';
  if not RegQueryStringValue(HKLM, UninstallRegKey, 'UninstallString', sUnInstallString) then
    RegQueryStringValue(HKCU, UninstallRegKey, 'UninstallString', sUnInstallString);
  Result := sUnInstallString;
end;

function IsUpgrade(): Boolean;
begin
  Result := (GetUninstallString() <> '');
end;

// Runs the previous version's own uninstaller (found via GetUninstallString
// above) fully silently - /VERYSILENT suppresses its wizard UI entirely,
// /SUPPRESSMSGBOXES auto-answers any message boxes it would otherwise show,
// /NORESTART stops it from rebooting the machine on our behalf mid-install -
// and waits (ewWaitUntilTerminated) for it to fully finish before this
// function returns, so this installer's own [Files]/[Run] steps always run
// against a filesystem/registry/SCM state the old version has already
// cleaned up after itself.
function UninstallOldVersion(): Integer;
var
  sUnInstallString: String;
  iResultCode: Integer;
begin
  Result := 0;
  sUnInstallString := GetUninstallString();
  if sUnInstallString <> '' then
  begin
    sUnInstallString := RemoveQuotes(sUnInstallString);
    if Exec(sUnInstallString, '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART', '', SW_HIDE, ewWaitUntilTerminated, iResultCode) then
      Result := 3
    else
      Result := 2;
  end
  else
    Result := 1;
end;

function InitializeSetup(): Boolean;
begin
  if IsUpgrade() then
    UninstallOldVersion();
  // Always proceed with this install regardless of the outcome above - if
  // no previous version was found, or removing it happened to fail, that's
  // not a reason to block installing this one (e.g. a corrupted prior
  // uninstall entry should never be able to brick all future installs).
  Result := True;
end;
