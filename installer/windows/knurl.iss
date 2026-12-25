; The Windows installer, built with Inno Setup 6 (https://jrsoftware.org/isinfo.php).
; Run script/package-windows.ps1 instead of compiling this by hand: it builds the
; release binaries and passes the defines below.
;
; - Installs for the current user by default (no administrator rights needed), into
;   %LOCALAPPDATA%\Programs\knurl; installing for all users is offered and asks for
;   them.
; - Optional: a desktop shortcut, "Open with Knurl" in File Explorer, and adding
;   the install folder to PATH. Each is removed again by the uninstaller.
; - Settings and other user data (%APPDATA%\knurl) are kept when uninstalling,
;   as editors usually do.
; - The Windows account of the command sandbox, if the user set one up, is not removed:
;   that needs an administrator. "Agent: Remove Command Sandbox" does it beforehand, and
;   the uninstaller says so if the account is still there.

#ifndef AppVersion
  #error Define AppVersion (script/package-windows.ps1 does)
#endif
#ifndef BinDir
  #error Define BinDir, the folder holding the release binaries
#endif
#ifndef RepoDir
  #error Define RepoDir, the repository root (for the license files)
#endif
#ifndef Licenses
  #error Define Licenses, the file with the licenses of the libraries
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif

#define AppName "Knurl"
#define AppExe "knurl.exe"
#define AgentExe "knurl-agent.exe"
#define RunnerExe "knurl-run.exe"
#define PluginExe "knurl-plugin.exe"
#define SandboxExe "knurl-sandbox.exe"

[Setup]
; Identifies the application to Windows across versions: never change it, or
; upgrades and uninstalling break.
AppId={{7F2E60D2-73D8-45B6-A495-FB8FA73FEA30}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName} contributors
VersionInfoVersion={#AppVersion}
VersionInfoDescription={#AppName} setup
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=knurl-{#AppVersion}-windows-x64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\..\assets\icon\knurl.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
; Running copies are closed (after asking) before files are replaced.
CloseApplications=yes
RestartApplications=no
; Adding to PATH needs other programs to be told the environment changed.
ChangesEnvironment=yes
#ifdef Sign
; The package script defines the "knurlsign" command (signtool with the chosen
; certificate) and Sign; the uninstaller is signed too, so removing Knurl
; shows the same publisher.
SignTool=knurlsign
SignedUninstaller=yes
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "contextmenu"; Description: "Add ""Open with {#AppName}"" to File Explorer for files and folders"; GroupDescription: "Other:"
Name: "addtopath"; Description: "Add to PATH (run knurl and knurl-agent from a terminal)"; GroupDescription: "Other:"

[Files]
Source: "{#BinDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\{#AgentExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\{#RunnerExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\{#PluginExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\{#SandboxExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\LICENSE-MIT"; DestDir: "{app}"; DestName: "LICENSE-MIT.txt"; Flags: ignoreversion
Source: "{#RepoDir}\LICENSE-APACHE"; DestDir: "{app}"; DestName: "LICENSE-APACHE.txt"; Flags: ignoreversion
Source: "{#Licenses}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; "Open with Knurl" for files, folders, and a folder's background. HKA is the
; current user's classes, or the machine's when installing for all users. The path
; is passed quoted, as one argument.
Root: HKA; Subkey: "Software\Classes\*\shell\{#AppName}"; ValueType: string; ValueName: ""; ValueData: "Open with {#AppName}"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\*\shell\{#AppName}"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#AppExe}"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\*\shell\{#AppName}\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\{#AppName}"; ValueType: string; ValueName: ""; ValueData: "Open with {#AppName}"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Directory\shell\{#AppName}"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#AppExe}"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\{#AppName}\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%V"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\{#AppName}"; ValueType: string; ValueName: ""; ValueData: "Open with {#AppName}"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\{#AppName}"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#AppExe}"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\{#AppName}\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%V"""; Tasks: contextmenu

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Code]
// PATH: the install folder is added to the user's PATH (or the machine's, when
// installing for all users) if the task is chosen, once, and removed on uninstall.
// Other entries are left exactly as they were.

function EnvRoot: Integer;
begin
  if IsAdminInstallMode then
    Result := HKEY_LOCAL_MACHINE
  else
    Result := HKEY_CURRENT_USER;
end;

function EnvKey: String;
begin
  if IsAdminInstallMode then
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
  else
    Result := 'Environment';
end;

function PathHas(Paths, Dir: String): Boolean;
begin
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Paths) + ';') > 0;
end;

procedure AddToPath(Dir: String);
var
  Paths: String;
begin
  if not RegQueryStringValue(EnvRoot, EnvKey, 'Path', Paths) then
    Paths := '';
  if PathHas(Paths, Dir) then
    exit;
  if (Paths <> '') and (Copy(Paths, Length(Paths), 1) <> ';') then
    Paths := Paths + ';';
  RegWriteExpandStringValue(EnvRoot, EnvKey, 'Path', Paths + Dir);
end;

procedure RemoveFromPath(Dir: String);
var
  Paths: String;
  At: Integer;
begin
  if not RegQueryStringValue(EnvRoot, EnvKey, 'Path', Paths) then
    exit;
  Paths := ';' + Paths + ';';
  At := Pos(';' + Uppercase(Dir) + ';', Uppercase(Paths));
  if At = 0 then
    exit;
  // Removes ";Dir", keeping the separator after it, then the added ends.
  Delete(Paths, At, Length(Dir) + 1);
  Paths := Copy(Paths, 2, Length(Paths) - 2);
  RegWriteExpandStringValue(EnvRoot, EnvKey, 'Path', Paths);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    AddToPath(ExpandConstant('{app}'));
end;

// The command sandbox's Windows account can only be removed by an administrator, and with
// the program that is about to go. So the user hears about it first. Accounts are found
// where setup hides them from the sign-in screen; one may belong to another user.
function InitializeUninstall: Boolean;
var
  Names: TArrayOfString;
  I: Integer;
begin
  Result := True;
  if not RegGetValueNames(HKLM64, 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\SpecialAccounts\UserList', Names) then
    exit;
  for I := 0 to GetArrayLength(Names) - 1 do
    if Pos('se-sandbox-', Names[I]) = 1 then
    begin
      Result := SuppressibleMsgBox(
        'The Windows account "' + Names[I] + '" of the command sandbox will stay on this computer.' + #13#10#13#10 +
        'To remove it, choose No, start {#AppName} and run "Agent: Remove Command Sandbox" from the command palette. Then uninstall again.' + #13#10#13#10 +
        'Uninstall {#AppName} anyway?',
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDYES) = IDYES;
      exit;
    end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}'));
end;
