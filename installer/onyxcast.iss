; The installer (docs/concept.md §8.4), compiled by `cargo xtask package`:
;
;   ISCC /DVersion=0.2.0 /DNumeric=0.2.0.0 /DSource=<unpacked package>
;        /DIcon=<onyxcast.ico> /O<folder> onyxcast.iss
;
; It installs for the user who runs it, into their own Programs folder, so
; Windows never asks for an administrator. Settings, scenes and passwords
; are not its business: an update and an uninstall leave them alone.

#ifndef Version
  #error Compile this with `cargo xtask package`
#endif

#ifndef Pack
  #define Pack "lzma2/max"
#endif

[Setup]
; Never change the id: updates and the uninstaller find the program by it.
AppId={{8C0B7D5E-3A52-4C1B-9E53-6F1D2A9C7B40}
AppName=Onyxcast
AppVersion={#Version}
AppVerName=Onyxcast {#Version}
AppPublisher=D3nisty
AppPublisherURL=https://github.com/D3nisty/onyxcast
AppUpdatesURL=https://github.com/D3nisty/onyxcast/releases
AppCopyright=Copyright (C) 2026 D3nisty. GPL-3.0-or-later
VersionInfoVersion={#Numeric}
VersionInfoTextVersion={#Version}
VersionInfoProductTextVersion={#Version}
VersionInfoDescription=Onyxcast Setup

PrivilegesRequired=lowest
DefaultDirName={autopf}\Onyxcast
DisableProgramGroupPage=yes
DisableDirPage=auto
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041

; The app holds this while it runs: Setup asks to close it instead of
; ending a stream by itself.
AppMutex=Local\Onyxcast
CloseApplications=no

SourceDir={#Source}
OutputBaseFilename=Onyxcast-{#Version}-setup
SetupIconFile={#Icon}
UninstallDisplayIcon={app}\Onyxcast.exe
UninstallDisplayName=Onyxcast
WizardStyle=modern dynamic
Compression={#Pack}
SolidCompression=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"

[Messages]
en.UninstalledAll=%1 was removed. Your settings and scenes stay in %%APPDATA%%\Onyxcast, in case you come back.
de.UninstalledAll=%1 wurde entfernt. Deine Einstellungen und Szenen bleiben in %%APPDATA%%\Onyxcast, falls du wiederkommst.

[CustomMessages]
en.RuntimeMissing=Onyxcast needs Microsoft's Visual C++ runtime, which this PC doesn't have yet.%n%nOpen Microsoft's download now?
de.RuntimeMissing=Onyxcast braucht Microsofts Visual-C++-Laufzeit, die auf diesem PC noch fehlt.%n%nDen Download von Microsoft jetzt öffnen?
en.CameraToo=The virtual camera belongs to this Onyxcast. Remove it from Windows too?%n%nWindows then asks for permission. Otherwise other programs go on listing a camera that no longer works.
de.CameraToo=Die virtuelle Kamera gehört zu diesem Onyxcast. Soll sie auch aus Windows entfernt werden?%n%nWindows fragt dann um Erlaubnis. Sonst zeigen andere Programme weiter eine Kamera an, die nicht mehr geht.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[InstallDelete]
; What an older version had and this one doesn't. Only in a folder that is
; Onyxcast's: somebody may have picked one with a "data" of their own.
Type: filesandordirs; Name: "{app}\bin"; Check: HasOnyxcast
Type: filesandordirs; Name: "{app}\core"; Check: HasOnyxcast
Type: filesandordirs; Name: "{app}\data\libobs"; Check: HasOnyxcast

[Files]
; Other programs may have the virtual camera loaded right now; it is the
; same file in most versions, so one that couldn't be deleted may stay.
Source: "core\win-dshow\data\obs-virtualcam-module*.dll"; DestDir: "{app}\core\win-dshow\data"; Flags: onlyifdoesntexist
Source: "*"; Excludes: "\README.txt,\core\win-dshow\data\obs-virtualcam-module*.dll"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Onyxcast"; Filename: "{app}\Onyxcast.exe"
Name: "{autodesktop}\Onyxcast"; Filename: "{app}\Onyxcast.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\Onyxcast.exe"; Description: "{cm:LaunchProgram,Onyxcast}"; Flags: nowait postinstall skipifsilent

[Code]
const
  CameraKey = 'SOFTWARE\Classes\CLSID\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}\InprocServer32';
  RuntimeUrl = 'https://aka.ms/vs/17/release/vc_redist.x64.exe';

var
  Known: Boolean;
  Ours: Boolean;

// Whether the folder held an Onyxcast before anything was changed.
function HasOnyxcast: Boolean;
begin
  if not Known then begin
    Ours := FileExists(ExpandConstant('{app}\bin\64bit\onyxcast.exe'));
    Known := True;
  end;
  Result := Ours;
end;

function RuntimeMissing: Boolean;
begin
  Result := not (FileExists(ExpandConstant('{sys}\vcruntime140.dll'))
    and FileExists(ExpandConstant('{sys}\vcruntime140_1.dll'))
    and FileExists(ExpandConstant('{sys}\msvcp140.dll')));
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if (CurStep = ssPostInstall) and RuntimeMissing then
    if SuppressibleMsgBox(CustomMessage('RuntimeMissing'), mbConfirmation, MB_YESNO, IDNO) = IDYES then
      ShellExec('open', RuntimeUrl, '', '', SW_SHOWNORMAL, ewNoWait, Code);
end;

// The virtual camera's folder, if Windows knows the one of this Onyxcast.
function OwnCamera(Root: Integer; Name: String): String;
var
  Module: String;
begin
  Result := '';
  if RegQueryStringValue(Root, CameraKey, '', Module) then
    if CompareText(Module, ExpandConstant('{app}\core\win-dshow\data\') + Name) = 0 then
      Result := '"' + Module + '"';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Module32, Module64, Command: String;
  Code: Integer;
begin
  if (CurUninstallStep <> usUninstall) or UninstallSilent then
    Exit;
  Module32 := OwnCamera(HKLM32, 'obs-virtualcam-module32.dll');
  Module64 := OwnCamera(HKLM64, 'obs-virtualcam-module64.dll');
  if (Module32 = '') and (Module64 = '') then
    Exit;
  if MsgBox(CustomMessage('CameraToo'), mbConfirmation, MB_YESNO) <> IDYES then
    Exit;
  Command := '/c "cd .';
  if Module32 <> '' then
    Command := Command + ' & regsvr32.exe /u /s ' + Module32;
  if Module64 <> '' then
    Command := Command + ' & regsvr32.exe /u /s ' + Module64;
  ShellExec('runas', ExpandConstant('{sys}\cmd.exe'), Command + '"', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;
