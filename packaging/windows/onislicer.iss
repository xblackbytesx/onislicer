; SPDX-License-Identifier: AGPL-3.0-or-later
; The Windows installer (Inno Setup 6), run by package.ps1, which defines Version and Stage.
; For the current user by default, so it needs no administrator; the first page offers all users.

[Setup]
; Never change the AppId: a newer version finds and replaces the older one by it.
AppId={{8C2B1D5E-3F0A-4E57-9B7C-6A41D0E2F9A3}
AppName=OniSlicer
AppVersion={#Version}
AppVerName=OniSlicer {#Version}
AppPublisher=The OniSlicer contributors
AppPublisherURL=https://github.com/xblackbytesx/onislicer
AppSupportURL=https://github.com/xblackbytesx/onislicer/issues
VersionInfoVersion={#Version}
DefaultDirName={autopf}\OniSlicer
DefaultGroupName=OniSlicer
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
ChangesAssociations=yes
SetupIconFile=..\..\crates\oni-gui\assets\icon.ico
UninstallDisplayIcon={app}\onislicer.exe
WizardStyle=modern
Compression=lzma2
SolidCompression=yes

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\OniSlicer"; Filename: "{app}\onislicer.exe"
Name: "{autodesktop}\OniSlicer"; Filename: "{app}\onislicer.exe"; Tasks: desktopicon

[Registry]
; Projects open in OniSlicer. Models only get it added to "Open with": what opens an STL file is
; the user's choice.
Root: HKA; Subkey: "Software\Classes\.oni"; ValueType: string; ValueData: "OniSlicer.Project"; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\OniSlicer.Project"; ValueType: string; ValueData: "OniSlicer project"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\OniSlicer.Project\DefaultIcon"; ValueType: string; ValueData: "{app}\onislicer.exe,0"
Root: HKA; Subkey: "Software\Classes\OniSlicer.Project\shell\open\command"; ValueType: string; ValueData: """{app}\onislicer.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\OniSlicer.Model"; ValueType: string; ValueData: "3D model"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\OniSlicer.Model\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "OniSlicer"
Root: HKA; Subkey: "Software\Classes\OniSlicer.Model\shell\open\command"; ValueType: string; ValueData: """{app}\onislicer.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\.stl\OpenWithProgids"; ValueType: string; ValueName: "OniSlicer.Model"; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.3mf\OpenWithProgids"; ValueType: string; ValueName: "OniSlicer.Model"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\onislicer.exe"; Description: "{cm:LaunchProgram,OniSlicer}"; Flags: nowait postinstall skipifsilent
