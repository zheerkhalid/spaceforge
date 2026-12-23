; SpaceForge installer (Inno Setup 6). Installs for the current user only:
; no administrator rights are needed to install or to run.

#ifndef AppVersion
  #define AppVersion "1.2.0"
#endif
; scripts\package.ps1 passes these two when the build output is not in .\target.
#ifndef ExeFile
  #define ExeFile "..\target\release\SpaceForge.exe"
#endif
#ifndef IconFile
  #define IconFile "..\target\spaceforge.ico"
#endif

[Setup]
AppId={{6E2C9A41-5D38-4F7B-A0C6-93B1E4D27F58}
AppName=SpaceForge
AppVersion={#AppVersion}
AppVerName=SpaceForge {#AppVersion}
AppPublisher=Zheer Khalid
AppPublisherURL=https://zheer.dev
AppSupportURL=https://github.com/zheerkhalid/spaceforge
AppUpdatesURL=https://github.com/zheerkhalid/spaceforge/releases
DefaultDirName={autopf}\SpaceForge
DefaultGroupName=SpaceForge
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=SpaceForge-Setup
SetupIconFile={#IconFile}
UninstallDisplayIcon={app}\SpaceForge.exe
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
LicenseFile=..\LICENSE
VersionInfoVersion={#AppVersion}
VersionInfoCompany=Zheer Khalid (zheer.dev)
VersionInfoDescription=SpaceForge Setup

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "foldermenu"; Description: "Add ""Analyze with SpaceForge"" to the right-click menu of folders and drives"; GroupDescription: "Explorer:"; Flags: unchecked

[Files]
Source: "{#ExeFile}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\SpaceForge"; Filename: "{app}\SpaceForge.exe"
Name: "{group}\Uninstall SpaceForge"; Filename: "{uninstallexe}"
Name: "{autodesktop}\SpaceForge"; Filename: "{app}\SpaceForge.exe"; Tasks: desktopicon

[Registry]
; The optional Explorer menu entry (the same keys the Settings page switches on and off).
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SpaceForge"; ValueType: string; ValueName: ""; ValueData: "Analyze with SpaceForge"; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SpaceForge"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\SpaceForge.exe"",0"; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SpaceForge\command"; ValueType: string; ValueName: ""; ValueData: """{app}\SpaceForge.exe"" ""%1"""; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Drive\shell\SpaceForge"; ValueType: string; ValueName: ""; ValueData: "Analyze with SpaceForge"; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Drive\shell\SpaceForge"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\SpaceForge.exe"",0"; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Drive\shell\SpaceForge\command"; ValueType: string; ValueName: ""; ValueData: """{app}\SpaceForge.exe"" ""%1"""; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\SpaceForge"; ValueType: string; ValueName: ""; ValueData: "Analyze with SpaceForge"; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\SpaceForge"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\SpaceForge.exe"",0"; Tasks: foldermenu
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\SpaceForge\command"; ValueType: string; ValueName: ""; ValueData: """{app}\SpaceForge.exe"" ""%V"""; Tasks: foldermenu
; Always removed on uninstall, whether Setup or the Settings page created them.
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SpaceForge"; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Drive\shell\SpaceForge"; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\SpaceForge"; Flags: dontcreatekey uninsdeletekey

[Run]
Filename: "{app}\SpaceForge.exe"; Description: "{cm:LaunchProgram,SpaceForge}"; Flags: nowait postinstall skipifsilent
