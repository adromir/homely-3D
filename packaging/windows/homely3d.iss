#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

[Setup]
AppId={{8D6B2A1E-7A42-4F55-9C64-4A73851B0A2F}
AppName=Homely 3D
AppVersion={#MyAppVersion}
AppPublisher=Adromir
AppPublisherURL=https://github.com/adromir/homely-3D
DefaultDirName={autopf}\Homely 3D
DefaultGroupName=Homely 3D
AllowNoIcons=yes
LicenseFile=..\..\LICENSE
OutputDir=..\..\target\installer
OutputBaseFilename=Homely3D-{#MyAppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\target\release\homely-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\homely-mcp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\assets\logo.png"; DestDir: "{app}\assets"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Homely 3D"; Filename: "{app}\homely-app.exe"
Name: "{group}\{cm:UninstallProgram,Homely 3D}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Homely 3D"; Filename: "{app}\homely-app.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\homely-app.exe"; Description: "{cm:LaunchProgram,Homely 3D}"; Flags: nowait postinstall skipifsilent
