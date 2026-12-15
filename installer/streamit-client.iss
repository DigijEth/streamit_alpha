; StreamIt Desktop Client - Inno Setup installer script
;
; Packages the Dioxus desktop build (apps/frontend, built with
; `dx build --platform desktop --release`) into a normal per-machine
; Windows installer: Program Files-style install dir, Start Menu shortcut,
; optional desktop shortcut, and a clean uninstaller. This is a plain
; desktop app (not a service) - no service install/start-up logic here.
;
; # Binary name
;
; apps/frontend's Cargo.toml now declares a single `[[bin]] name =
; "streamit_client"` (renamed from the package-default "frontend" - see
; that file's own comment for why a single rename, rather than a
; per-platform bin name, is the only option `dx` 0.7.10 actually supports).
; That rename also moves `dx`'s own build output directory from
; `target\dx\frontend\...` to `target\dx\streamit_client\...` (confirmed by
; inspecting the tree after a real build) - both the exe's own filename and
; its containing folder changed, not just the former.
;
; # Icon
;
; apps/frontend/Dioxus.toml's `[bundle].icon` / `[windows].icon_path`
; already point `dx build` at branding\streamit.ico, so streamit_client.exe
; ships with that icon embedded as its own PE resource on every desktop
; build. This script additionally carries the same .ico alongside the exe
; and points SetupIconFile and every [Icons] entry at it directly, so the
; installer .exe itself and every shortcut it creates show the real icon
; explicitly rather than depending on Windows' shell-icon-cache picking up
; the embedded resource correctly.
;
; Build the app first:
;   $env:Path = "C:\Users\mdavi\.cargo\bin;" + $env:Path
;   cd apps\frontend
;   dx build --platform desktop --release
;   cd ..\..
; which produces:
;   target\dx\streamit_client\release\windows\app\streamit_client.exe
;
; Then compile this script:
;   "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" installer\streamit-client.iss
; Output installer is written to installer\Output\.

#define MyAppName "StreamIt"
#define MyAppVersion "0.6.0"
#define MyAppPublisher "StreamIt"
#define MyAppExeName "streamit_client.exe"
#define MyBuildOutDir "..\target\dx\streamit_client\release\windows\app"
#define MyIconFile "..\branding\streamit.ico"
#define MyBundledDepsDir "bundled-deps"
[Setup]
; Fixed AppId (GUID) - keep this stable across releases so upgrades install
; over the previous version instead of side-by-side, and so the [Code]
; section below can find a previously-installed version's uninstaller via
; its registry key (which Inno derives from this same AppId - see that
; section's GetUninstallString, which has this exact GUID hardcoded to
; match; keep the two in sync if this value is ever touched). Distinct from
; the server installer's AppId (streamit-server.iss) - these are two
; separate products that can both be installed at once. NEVER change this
; value once released.
AppId={{9F6C6B8E-2E63-4C3F-9B1E-2B5B5E8F9A11}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
; Normal user app: no elevation required by default; Inno will still
; auto-elevate if the chosen install dir needs it (e.g. Program Files).
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=Output
OutputBaseFilename=StreamIt-Setup-{#MyAppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile={#MyIconFile}
UninstallDisplayIcon={app}\streamit.ico
; No admin-only per-machine state is written; installs to the current
; user's AppData by default via PrivilegesRequired=lowest above unless the
; user opts to elevate and pick a machine-wide directory.

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#MyBuildOutDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
; The desktop app loads its stylesheet, icons and scripts from this folder at
; runtime. It must be present: without it the app opens as unstyled black
; text on white (0.7.0 shipped that way when this line skipped a missing
; folder silently), so a missing folder now fails the installer build.
Source: "{#MyBuildOutDir}\assets\*"; DestDir: "{app}\assets"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#MyIconFile}"; DestDir: "{app}"; DestName: "streamit.ico"; Flags: ignoreversion
; FFmpeg shared libraries the native player (`streamit-media-player`)
; links against at runtime (avcodec/avformat/avutil/swscale/swresample) plus
; avfilter/avdevice, which those pull in as their own dependencies. See
; bundled-deps\SOURCES.md for exact provenance/version/checksums - same
; FFmpeg release as the build links against (n9.1 - see dev-tools\README.md).
Source: "{#MyBundledDepsDir}\avcodec-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\avformat-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\avutil-61.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\swscale-10.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\swresample-7.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\avfilter-12.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyBundledDepsDir}\avdevice-63.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\streamit.ico"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"; IconFilename: "{app}\streamit.ico"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon; IconFilename: "{app}\streamit.ico"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Clean up any files the app may have written next to itself (logs, caches)
; so the install directory doesn't linger after uninstall.
Type: filesandordirs; Name: "{app}"

[Code]
// Auto-uninstall a previously-installed version before this install
// proceeds, so upgrades never leave a stale differently-named exe (e.g. an
// old StreamIt.exe from before the streamit_client.exe rename) or a
// duplicate Add/Remove Programs entry behind. Looks up the previous
// install's own uninstaller via the registry key Inno Setup always
// registers at "...\Uninstall\{AppId}_is1" for a given AppId - since the
// AppId in [Setup] above is held stable across releases, this finds any
// prior release of this same product, not just the immediately preceding
// one. The GUID below is a plain Pascal string literal (not run through
// Inno's {param}-style constant expansion the way the [Setup] section's
// AppId= value above is, so it needs no brace-doubling here) and must be
// kept identical to that AppId value.
//
// Checked under both HKLM and HKCU: PrivilegesRequired=lowest above means
// a previous install may have been elevated (HKLM) or per-user (HKCU)
// depending on what the user chose at that install's own privileges
// dialog, and we don't know in advance which one applied last time.
function GetUninstallString(): String;
var
  sUnInstPath: String;
  sUnInstallString: String;
begin
  sUnInstPath := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{9F6C6B8E-2E63-4C3F-9B1E-2B5B5E8F9A11}_is1';
  sUnInstallString := '';
  if not RegQueryStringValue(HKLM, sUnInstPath, 'UninstallString', sUnInstallString) then
    RegQueryStringValue(HKCU, sUnInstPath, 'UninstallString', sUnInstallString);
  Result := sUnInstallString;
end;

// A copy of the client in Program Files with no uninstaller next to it was
// put there without this installer (or its registration was lost), so the
// registry lookup above never finds it. It stays on disk beside the new
// install and, being older, can open as the unstyled app. Offer to remove
// it; deleting from Program Files needs admin rights, so this asks Windows
// for them only when such a copy exists.
procedure RemoveUnregisteredCopy();
var
  sDir: String;
  iResultCode: Integer;
begin
  sDir := ExpandConstant('{commonpf64}\{#MyAppName}');
  if FileExists(sDir + '\{#MyAppExeName}') and not FileExists(sDir + '\unins000.exe') then
  begin
    if MsgBox('An older copy of StreamIt is in ' + sDir + '.' + #13#10 + #13#10 +
              'It was not installed by this installer and will not be updated. ' +
              'Remove it so only the new version is left?' + #13#10 + #13#10 +
              'Windows will ask for permission.',
              mbConfirmation, MB_YESNO) = IDYES then
    begin
      if not ShellExec('runas', ExpandConstant('{cmd}'), '/c rmdir /s /q "' + sDir + '"',
                       '', SW_HIDE, ewWaitUntilTerminated, iResultCode) or DirExists(sDir) then
        MsgBox('The older copy could not be removed. You can delete ' + sDir + ' yourself.',
               mbInformation, MB_OK);
    end;
  end;
end;

function InitializeSetup(): Boolean;
var
  sUnInstallString: String;
  iResultCode: Integer;
begin
  Result := True;
  RemoveUnregisteredCopy();
  sUnInstallString := GetUninstallString();
  if sUnInstallString <> '' then
  begin
    // Inno's own 'UninstallString' registry value is always just the
    // quoted path to unins000.exe with no extra arguments, so RemoveQuotes
    // + our own /VERYSILENT switches is safe here (unlike
    // 'QuietUninstallString', which already has its own trailing
    // arguments baked in and would need real command-line splitting).
    sUnInstallString := RemoveQuotes(sUnInstallString);
    Exec(sUnInstallString, '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART', '', SW_HIDE, ewWaitUntilTerminated, iResultCode);
  end;
end;
