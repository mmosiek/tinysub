; Packs the folder "TinySub" into an installer: iscc /DVersion=1.2.3 windows\installer.iss

[Setup]
AppId={{6E0C5C0F-3B0B-4B7E-9C55-7F1D5A2B8E41}
AppName=TinySub
AppVersion={#Version}
AppPublisher=mmosiek
AppPublisherURL=https://github.com/mmosiek/tinysub
SourceDir=..
OutputDir=.
OutputBaseFilename=tinysub-windows-x64-setup
SetupIconFile=assets\tinysub.ico
UninstallDisplayIcon={app}\tinysub.exe
LicenseFile=LICENSE
DefaultDirName={autopf}\TinySub
DisableProgramGroupPage=yes
; Installs for the current user, so it does not need an administrator.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "TinySub\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\TinySub"; Filename: "{app}\tinysub.exe"
Name: "{autodesktop}\TinySub"; Filename: "{app}\tinysub.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\tinysub.exe"; Description: "{cm:LaunchProgram,TinySub}"; Flags: nowait postinstall skipifsilent
