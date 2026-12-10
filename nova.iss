; Nova Server Installer
; Updated for service-based deployment (Phase 15)
; Place this file in the root of your project (next to Cargo.toml)

#define MyAppName "Nova Server"
#define MyAppVersion "0.1.0 Beta"
#define MyAppPublisher "Zero"
#define MyAppURL "Origin1985.com"
#define MyAppExeName "nova-server.exe"
; Numeric version stamped into the setup exe's version resource. Keep equal to
; [workspace.package] version in Cargo.toml, which nova-server.exe,
; nova_shim.dll and nova-relay.exe carry (SignPath: one product version per
; build, product name "Nova" on every signed file).
#define MyAppFileVersion "0.1.0"

[Setup]
AppId={{73D98A91-6B50-4367-9514-D155DB9DF4D6}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
OutputBaseFilename=Nova_Alpha_Setup
SolidCompression=yes
WizardStyle=modern dynamic
VersionInfoProductName=Nova
VersionInfoVersion={#MyAppFileVersion}
VersionInfoProductVersion={#MyAppFileVersion}
VersionInfoTextVersion={#MyAppFileVersion}
VersionInfoProductTextVersion={#MyAppFileVersion}
VersionInfoDescription=Nova Setup
VersionInfoCompany=Bobby "Zero" Spicer
VersionInfoCopyright=Copyright (c) 2026 Bobby "Zero" Spicer. Licensed under MIT OR Apache-2.0.

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
; System changes Nova makes on its own, disclosed here and ticked by default.
; Unticking one records it as off in nova.toml ([network] upnp / wake_on_lan)
; BEFORE the service first starts, so Nova never makes that change.
Name: "upnp"; \
    Description: "Ask my router to forward two ports (UPnP), so Echo can reach this PC when I am away from home"; \
    GroupDescription: "Network changes Nova makes. Untick either to set it up yourself (you can change these later in nova.toml):"
Name: "wakeonlan"; \
    Description: "Turn on Wake-on-LAN on this PC's network adapter, so Echo and Moonlight can wake it from sleep"; \
    GroupDescription: "Network changes Nova makes. Untick either to set it up yourself (you can change these later in nova.toml):"

[Files]
; Main binaries (relative to .iss location)
Source: "target\release\nova-server.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\nova_shim.dll"; DestDir: "{app}"; Flags: ignoreversion

; Echo signaling relay + the script that registers it and wires nova.toml.
; Without these a reinstall leaves Echo with "no relay" (2026-10-05).
; relay-data\ is NOT shipped: the relay mints its own identity on first run,
; and that folder survives uninstall so the pin stays stable across reinstalls.
Source: "target\release\nova-relay.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "install-relay.ps1"; DestDir: "{app}"; Flags: ignoreversion

; Licences: Nova's own (MIT OR Apache-2.0) plus every bundled third-party
; component's notice. MIT, BSD and Apache all require the notice to travel
; with the binaries, so these ship with every install.
; Only the notices for what THIS installer ships: the host's Rust crates, the
; NVIDIA SDK code in nova_shim.dll, and the Virtual Display Driver. The Echo
; client licences (FFmpeg, Opus, C++/WinRT) ship with the Echo apps instead.
Source: "LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "licenses\RUST_CRATES_HOST.md"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\NVIDIA-Video-Codec-SDK-MIT.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\Virtual-Display-Driver-MIT.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion

; Virtual Display Driver files (adjust this path if your VDD folder is elsewhere).
; Never shipped from the upstream package: devcon.exe (Microsoft's tool, not
; ours to redistribute; Nova installs the driver itself with --install-vdd) and
; the Virtual Audio Driver (VAD), which Nova does not use.
Source: "VirtualDisplayDriver\*"; DestDir: "{app}\VirtualDisplayDriver"; Flags: ignoreversion recursesubdirs createallsubdirs; Excludes: "*.pdb,VDD Control.exe,*.iss,devcon.exe,\SignedDrivers\x86\VAD,\SignedDrivers\x86\VAD\*,\SignedDrivers\ARM64\VAD,\SignedDrivers\ARM64\VAD\*"

[InstallDelete]
; Earlier installers shipped these; an upgrade must not leave them behind.
Type: files; Name: "{app}\VirtualDisplayDriver\Dependencies\devcon.exe"
Type: filesandordirs; Name: "{app}\VirtualDisplayDriver\SignedDrivers\x86\VAD"
Type: filesandordirs; Name: "{app}\VirtualDisplayDriver\SignedDrivers\ARM64\VAD"

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
; 1. Install the Virtual Display Driver (this triggers the "doo-doo" noise).
;    Nova creates the Root\MttVDD device and binds MttVDD.inf itself, through
;    SetupAPI; it finds the INF for this CPU under {app}\VirtualDisplayDriver.
;    An existing device is updated rather than duplicated on upgrade.
Filename: "{app}\{#MyAppExeName}"; \
    Parameters: "--install-vdd"; \
    StatusMsg: "Installing the virtual display driver..."; \
    Flags: runhidden waituntilterminated

; 2. Register NovaService (removes any old scheduled task first)
Filename: "{app}\{#MyAppExeName}"; \
    Parameters: "--install-service"; \
    Flags: runhidden waituntilterminated

; 3. Start the service. RecordNetworkChoices first writes the UPnP and
;    Wake-on-LAN checkboxes into nova.toml, so the service starts with them.
Filename: "{sys}\sc.exe"; Parameters: "start NovaService"; \
    BeforeInstall: RecordNetworkChoices; \
    Flags: runhidden waituntilterminated

; 4. Register + start the Echo relay, then point nova.toml at it (fills in
;    `[echo.signaling]` only when empty, and restarts the service if it did).
;    Runs after the service so the nova.toml it waits for exists.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; \
    Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\install-relay.ps1"" -AppDir ""{app}"""; \
    Flags: runhidden waituntilterminated; StatusMsg: "Setting up the Echo relay..."


[UninstallRun]
; 0. Stop and unregister the Echo relay
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; \
    Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\install-relay.ps1"" -AppDir ""{app}"" -Uninstall"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveRelay"

; 1. Stop and remove the Nova service first
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall-service"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveService"

; 2. Remove the Virtual Display Driver's device from Windows
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall-vdd"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveVdd"

; 3. Belt-and-suspenders: also remove old scheduled task
Filename: "{app}\{#MyAppExeName}"; Parameters: "--uninstall"; \
    Flags: runhidden waituntilterminated; RunOnceId: "RemoveTask"

; 4. Force kill anything still running
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyAppExeName}"; \
    Flags: runhidden waituntilterminated; RunOnceId: "KillNova"
[Code]
function OnOff(Selected: Boolean): String;
begin
  if Selected then
    Result := 'on'
  else
    Result := 'off';
end;

// The two network checkboxes on the Tasks page -> nova.toml, via
// `nova-server.exe --configure-network`. Runs before the service starts, so
// an unticked change is never made even once. A failure is reported rather
// than ignored, because Nova would otherwise fall back to both being on.
procedure RecordNetworkChoices;
var
  ResultCode: Integer;
  Args: String;
begin
  Args := '--configure-network --upnp=' + OnOff(WizardIsTaskSelected('upnp')) +
          ' --wake-on-lan=' + OnOff(WizardIsTaskSelected('wakeonlan'));
  if not Exec(ExpandConstant('{app}\{#MyAppExeName}'), Args, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
     or (ResultCode <> 0) then
    SuppressibleMsgBox('Nova could not save your UPnP and Wake-on-LAN choices (error ' + IntToStr(ResultCode) + ').' + #13#10#13#10 +
      'Open nova.toml in ' + ExpandConstant('{app}') + ' and set "upnp" and "wake_on_lan" under [network] to true or false, then restart the NovaService service.',
      mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if CurStep = ssInstall then
  begin
    // Stop the service before copying new files (prevents "file in use" on upgrade)
    Exec(ExpandConstant('{app}\nova-server.exe'), '--uninstall-service', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    
    // Kill any stray host process
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nova-server.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);

    // The relay holds nova-relay.exe open too; the setup script restarts it
    Exec(ExpandConstant('{sys}\schtasks.exe'), '/End /TN NovaEchoRelay', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM nova-relay.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    
    Sleep(1500);
  end;
end;