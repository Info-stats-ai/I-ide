; Installer for I on Windows (Inno Setup 6). Built by
; script/package-tester-windows.ps1, which passes /DAppVersion and /DSourceDir.
; Installs for the current user (no admin rights), adds a Start menu entry,
; makes i-ide:// invite links open I, and comes with an uninstaller.

#define AppName "I"
#define AppExe "I.exe"

[Setup]
AppId={{6F5B3E2A-1C4D-4B8E-9A7F-2D0E5C3B1A90}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=I
AppPublisherURL=https://i-ide.dev
DefaultDirName={localappdata}\Programs\I
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputBaseFilename=I-{#AppVersion}-windows-x64-setup
OutputDir={#SourceDir}\..
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile={#SourceDir}\app-icon.ico
UninstallDisplayIcon={app}\{#AppExe}
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE-*.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\conpty.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\OpenConsole.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; i-ide:// invite links open I.
Root: HKCU; Subkey: "Software\Classes\i-ide"; ValueType: string; ValueName: ""; ValueData: "URL:I invite link"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\i-ide"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\i-ide\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExe},0"
Root: HKCU; Subkey: "Software\Classes\i-ide\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""

[Run]
Filename: "{app}\{#AppExe}"; Description: "Open I now"; Flags: nowait postinstall skipifsilent
