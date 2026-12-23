; lince installer for Windows (Inno Setup 6.6 or later).
; Built by build.ps1, which passes AppVersion, StageDir and OutputDir.

#ifndef AppVersion
  #error Run build.ps1 instead of compiling this file directly
#endif

#define AppGuid "7C0B7E0E-3D0C-4C57-9E0B-5B8B2C6E41D7"
#define TaskName "lince"
; Window class of the running lince: MAIN_CLASS in crates/app/src/windows/win.rs
#define MainClass "lince.main.8d2f6c41"

[Setup]
AppId={{{#AppGuid}}
AppName=lince
AppVersion={#AppVersion}
AppVerName=lince {#AppVersion}
AppPublisher=crizcar
AppPublisherURL=https://github.com/crizcar/lince
AppSupportURL=https://github.com/crizcar/lince/issues
AppUpdatesURL=https://github.com/crizcar/lince/releases
VersionInfoVersion={#AppVersion}
VersionInfoDescription=lince installer
; lince only starts by itself from a folder that only administrators can
; change (see SECURITY.md), so the folder is not offered as a choice.
PrivilegesRequired=admin
DefaultDirName={autopf}\lince
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; The code below closes lince in order; the Restart Manager cannot.
CloseApplications=no
RestartApplications=no
; An upgrade shows whether lince starts with Windows today, not what was
; chosen when it was installed.
UsePreviousTasks=no
SetupMutex=lince-setup
SetupLogging=yes
SetupIconFile=lince.ico
UninstallDisplayIcon={app}\lince.ico
UninstallDisplayName=lince
WizardStyle=modern dynamic
WizardImageFile=wizard.png
WizardImageFileDynamicDark=wizard.png
WizardSmallImageFile=wizard-small.png
WizardSmallImageFileDynamicDark=wizard-small.png
ShowLanguageDialog=auto
Compression=lzma2/max
SolidCompression=yes
OutputDir={#OutputDir}
OutputBaseFilename=lince-{#AppVersion}-setup

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Messages]
en.WizardSelectTasks=Install lince
es.WizardSelectTasks=Instalar lince
en.SelectTasksDesc=Find apps and files as you type.
es.SelectTasksDesc=Encuentra apps y archivos mientras escribes.
en.SelectTasksLabel2=Click Install to continue.
es.SelectTasksLabel2=Haz clic en Instalar para continuar.
en.FinishedHeadingLabel=lince is ready
es.FinishedHeadingLabel=lince está listo
en.FinishedLabel=Press Alt+Space at any time to search.%n%nlince stays next to the clock while it is open.
es.FinishedLabel=Presiona Alt+Espacio en cualquier momento para buscar.%n%nMientras está abierto, lince se queda junto al reloj.
en.ClickFinish=
es.ClickFinish=
en.ConfirmUninstall=Do you want to uninstall %1?
es.ConfirmUninstall=¿Quieres desinstalar %1?

[CustomMessages]
en.StartWithWindows=Start lince with Windows (recommended)
es.StartWithWindows=Iniciar lince con Windows (recomendado)
en.OpenLince=Open lince now
es.OpenLince=Abrir lince ahora
en.ShortcutComment=Find apps and files
es.ShortcutComment=Busca apps y archivos
en.StillRunning=lince is still running and could not be closed. Exit it from its icon next to the clock and try again.
es.StillRunning=lince sigue abierto y no se pudo cerrar. Ciérralo desde su ícono junto al reloj e inténtalo de nuevo.
en.AutostartFailed=lince is installed, but it will not start with Windows by itself.
es.AutostartFailed=lince quedó instalado, pero no se iniciará solo con Windows.
en.DeleteData=Do you also want to delete your lince settings and history?%n%nChoose No if you plan to install lince again.
es.DeleteData=¿Quieres borrar también tu configuración y tu historial de lince?%n%nElige No si piensas volver a instalarlo.
en.DeleteDataFailed=Your lince settings and history could not be deleted.
es.DeleteDataFailed=No se pudieron borrar tu configuración y tu historial de lince.

[Tasks]
; Same name on purpose: only one of the two exists in a given run.
Name: "autostart"; Description: "{cm:StartWithWindows}"; Check: AutostartByDefault
Name: "autostart"; Description: "{cm:StartWithWindows}"; Flags: unchecked; Check: not AutostartByDefault

[Dirs]
; Also removed when it was there before (a copy put there by hand).
Name: "{app}"; Flags: uninsalwaysuninstall

[Files]
Source: "{#StageDir}\lince.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "lince.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; --toggle shows the launcher; without it a first start only adds the tray icon.
Name: "{autoprograms}\lince"; Filename: "{app}\lince.exe"; Parameters: "--toggle"; WorkingDir: "{app}"; IconFilename: "{app}\lince.ico"; Comment: "{cm:ShortcutComment}"

[Run]
; runascurrentuser: lince itself needs administrator rights and Setup already
; has them, so there is no second prompt. What lince opens is not elevated.
Filename: "{app}\lince.exe"; Parameters: "--toggle"; WorkingDir: "{app}"; Description: "{cm:OpenLince}"; Flags: nowait postinstall skipifsilent runascurrentuser
; Silent installs open it from OpenAfterSilentInstall.

[UninstallDelete]
; Left behind only by a power cut or a forced close.
Type: files; Name: "{win}\Temp\lince-index-*.tmp"

[Code]
const
  CLOSE_MESSAGE = $0010; { WM_CLOSE }
  ACCESS_TERMINATE = $0001;
  ACCESS_SYNCHRONIZE = $00100000;
  WAIT_DONE = 0;
  { Saving the file index takes well under a second; this is for slow disks. }
  CLOSE_TIMEOUT_MS = 20000;
  KILL_TIMEOUT_MS = 5000;
  START_TIMEOUT_MS = 5000;

var
  AutostartKnown, AutostartDefault: Boolean;
  ClosedLince, FilesInstalled: Boolean;

function GetWindowThreadProcessId(Wnd: HWND; var ProcessId: DWORD): DWORD;
  external 'GetWindowThreadProcessId@user32.dll stdcall';
function OpenProcess(Access: DWORD; Inherit: BOOL; ProcessId: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(Handle: THandle; Milliseconds: DWORD): DWORD;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function TerminateProcess(Handle: THandle; ExitCode: UINT): BOOL;
  external 'TerminateProcess@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';

function SetForegroundWindow(Wnd: HWND): BOOL;
  external 'SetForegroundWindow@user32.dll stdcall';

function RunningAsSystem: Boolean;
begin
  Result := CompareText(GetUserNameString, 'SYSTEM') = 0;
end;

function Schtasks(Args: String): Boolean;
var
  Code: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\schtasks.exe'), Args, '', SW_HIDE,
    ewWaitUntilTerminated, Code) and (Code = 0);
end;

function AutostartInstalled: Boolean;
begin
  Result := Schtasks('/Query /TN "{#TaskName}"');
end;

{ On for a first install (also over a copy put there by hand); an upgrade
  keeps what the user has now, which the tray menu can change. }
function AutostartByDefault: Boolean;
begin
  if not AutostartKnown then
  begin
    AutostartDefault := AutostartInstalled or not RegKeyExists(HKLM64,
      'Software\Microsoft\Windows\CurrentVersion\Uninstall\{{#AppGuid}}_is1');
    AutostartKnown := True;
  end;
  Result := AutostartDefault;
end;

{ How many lince.exe run from the installation folder, in any session;
  optionally ends them. }
function InstalledProcesses(Kill: Boolean): Integer;
var
  Locator, Service, Items, Item: Variant;
  Path: String;
  I: Integer;
begin
  Result := 0;
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Service := Locator.ConnectServer('.', 'root\CIMV2');
    Items := Service.ExecQuery('SELECT * FROM Win32_Process WHERE Name = "lince.exe"');
    for I := 0 to Items.Count - 1 do
    begin
      Item := Items.ItemIndex(I);
      Path := '';
      if not VarIsNull(Item.ExecutablePath) then
        Path := Item.ExecutablePath;
      if CompareText(Path, ExpandConstant('{app}\lince.exe')) = 0 then
      begin
        Result := Result + 1;
        if Kill then
          Item.Terminate();
      end;
    end;
  except
    Log('Could not list processes: ' + GetExceptionMessage);
  end;
end;

{ Ask the lince of this session to exit, so that it saves its index and
  history; end it only if it does not answer. Returns whether none is left. }
function StopLince: Boolean;
var
  Wnd: HWND;
  ProcessId: DWORD;
  Process: THandle;
  Waited: Integer;
begin
  Wnd := FindWindowByClassName('{#MainClass}');
  if Wnd <> 0 then
  begin
    ProcessId := 0;
    GetWindowThreadProcessId(Wnd, ProcessId);
    Process := OpenProcess(ACCESS_SYNCHRONIZE or ACCESS_TERMINATE, False, ProcessId);
    if Process <> 0 then
    begin
      ClosedLince := True;
      PostMessage(Wnd, CLOSE_MESSAGE, 0, 0);
      if WaitForSingleObject(Process, CLOSE_TIMEOUT_MS) = WAIT_DONE then
        Log('lince closed in order.')
      else
      begin
        Log('lince did not answer; ending it.');
        TerminateProcess(Process, 1);
        WaitForSingleObject(Process, KILL_TIMEOUT_MS);
      end;
      CloseHandle(Process);
    end;
  end;

  { Without a window yet, or in the session of another user. }
  Waited := 0;
  while (InstalledProcesses(True) > 0) and (Waited < KILL_TIMEOUT_MS) do
  begin
    Log('Ended a lince without a window in this session.');
    ClosedLince := True;
    Sleep(250);
    Waited := Waited + 250;
  end;
  Result := InstalledProcesses(False) = 0;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not StopLince then
    Result := CustomMessage('StillRunning');
end;

procedure SetUpAutostart;
var
  Output: TExecOutput;
  Code: Integer;
  Reason: String;
begin
  if not WizardIsTaskSelected('autostart') then
  begin
    if AutostartInstalled then
      Schtasks('/Delete /TN "{#TaskName}" /F');
    exit;
  end;
  if RunningAsSystem then
  begin
    Log('Running as SYSTEM: there is no user to start lince for.');
    exit;
  end;
  { lince registers its own task and refuses if its folder is not safe. }
  Code := -1;
  try
    if ExecAndCaptureOutput(ExpandConstant('{app}\lince.exe'), '--install-autostart',
      '', SW_HIDE, ewWaitUntilTerminated, Code, Output) and (Code = 0) then
      exit;
    Reason := StringJoin(#13#10, Output.StdErr);
  except
    Reason := GetExceptionMessage;
  end;
  Log(Format('Autostart failed (%d): %s', [Code, Reason]));
  if not WizardSilent then
    MsgBox(CustomMessage('AutostartFailed') + #13#10#13#10 + Reason, mbInformation, MB_OK);
end;

{ Through the logon task when there is one: started directly, lince would be a
  child of Setup, and winget waits for those to end too. }
procedure OpenAfterSilentInstall;
var
  Code, Waited: Integer;
begin
  if RunningAsSystem then
    exit;
  if WizardIsTaskSelected('autostart') and Schtasks('/Run /TN "{#TaskName}"') then
  begin
    Waited := 0;
    while Waited < START_TIMEOUT_MS do
    begin
      if FindWindowByClassName('{#MainClass}') <> 0 then
        exit;
      Sleep(100);
      Waited := Waited + 100;
    end;
    Log('The logon task did not start lince.');
  end;
  Exec(ExpandConstant('{app}\lince.exe'), '', ExpandConstant('{app}'), SW_SHOWNORMAL, ewNoWait, Code);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  { The only question: there is no "ready to install" page after it. }
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    FilesInstalled := True;
    SetUpAutostart;
    if WizardSilent then
      OpenAfterSilentInstall;
  end;
end;

{ Cancelled or failed after closing lince: leave it running as it was. }
procedure DeinitializeSetup;
var
  Code: Integer;
begin
  if ClosedLince and not FilesInstalled then
    Exec(ExpandConstant('{autopf}\lince\lince.exe'), '', '', SW_SHOWNORMAL, ewNoWait, Code);
end;

function HasParam(Name: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Name) = 0 then
      Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Delete: Boolean;
  Code: Integer;
begin
  if CurUninstallStep <> usUninstall then
    exit;
  if UninstallSilent then
    Delete := HasParam('/DELETEDATA')
  else
  begin
    { Or the question may show up without keyboard focus. }
    SetForegroundWindow(UninstallProgressForm.Handle);
    Delete := MsgBox(CustomMessage('DeleteData'), mbConfirmation,
      MB_YESNO or MB_DEFBUTTON2) = IDYES;
  end;
  StopLince;
  if AutostartInstalled then
    Schtasks('/Delete /TN "{#TaskName}" /F');
  { lince deletes them itself, as the desktop user and not as administrator. }
  if Delete then
    if not Exec(ExpandConstant('{app}\lince.exe'), '--delete-user-data', '', SW_HIDE,
      ewWaitUntilTerminated, Code) or (Code <> 0) then
    begin
      Log(Format('Deleting the user data failed (%d).', [Code]));
      if not UninstallSilent then
        MsgBox(CustomMessage('DeleteDataFailed'), mbInformation, MB_OK);
    end;
end;
