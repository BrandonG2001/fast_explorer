; Inno Setup script for the Windows installer.
;
; Build from the repository root after `cargo build --release` and fetching PDFium:
;   iscc /DAppVersion=0.4.0 /DOutputName=fast_explorer-v0.4.0-windows-x86_64-setup ^
;        packaging\windows\fast_explorer.iss
;
; The installer is unsigned. By default it installs for the current user only (no
; administrator prompt, into %LOCALAPPDATA%\Programs); the first page offers an
; install for all users instead. Settings in %APPDATA%\Fast Explorer are kept on
; uninstall, as Windows apps usually do.

#ifndef AppVersion
  #error Pass the version: iscc /DAppVersion=x.y.z
#endif
#ifndef OutputName
  #define OutputName "fast_explorer-setup"
#endif

[Setup]
; The AppId identifies the app to Windows across versions: never change it, or
; upgrades would install side by side instead of replacing the old version.
AppId={{54C8C6B6-D7EB-4D0C-A030-6511FEA7E7D1}
AppName=Fast Explorer
AppVersion={#AppVersion}
AppPublisher=Fast Explorer
AppPublisherURL=https://github.com/BrandonG2001/fast_explorer
AppSupportURL=https://github.com/BrandonG2001/fast_explorer/issues
DefaultDirName={autopf}\Fast Explorer
DefaultGroupName=Fast Explorer
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\fast_explorer.exe
UninstallDisplayName=Fast Explorer
; Every path below (and every [Files] source) is relative to the repository root.
SourceDir=..\..
LicenseFile=LICENSE
SetupIconFile=assets\icon.ico
OutputDir=dist
OutputBaseFilename={#OutputName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Replacing the exe of a running copy fails, so ask to close it first.
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "target\release\fast_explorer.exe"; DestDir: "{app}"; Flags: ignoreversion
; Loaded from beside the exe: Everything SDK (search, folder sizes) and PDFium
; (PDF previews).
Source: "vendor\everything\Everything64.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "vendor\pdfium\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "vendor\everything\LICENSE.txt"; DestDir: "{app}\licenses"; DestName: "Everything-SDK.txt"; Flags: ignoreversion
Source: "vendor\pdfium\licenses\*"; DestDir: "{app}\licenses\pdfium"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Fast Explorer"; Filename: "{app}\fast_explorer.exe"
Name: "{autodesktop}\Fast Explorer"; Filename: "{app}\fast_explorer.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\fast_explorer.exe"; Description: "{cm:LaunchProgram,Fast Explorer}"; Flags: nowait postinstall skipifsilent
