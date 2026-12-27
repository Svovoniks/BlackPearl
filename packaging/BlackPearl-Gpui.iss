#ifndef AppFiles
#error "Build with scripts/installer-gpui-windows.ps1"
#endif

[Setup]
AppId={{7689C511-6EAB-413B-904D-BD88E8872C81}
AppName=BlackPearl GPUI
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\BlackPearl-GPUI
DefaultGroupName=BlackPearl GPUI
DisableDirPage=yes
UsePreviousAppDir=no
PrivilegesRequired=lowest
MinVersion=10.0.17763
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputFolder}
OutputBaseFilename=BlackPearl-GPUI-Setup-{#AppVersion}-win-x64
SetupIconFile=..\src\BlackPearl.Desktop\Assets\BlackPearl.ico
UninstallDisplayIcon={app}\blackpearl.exe
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "{#AppFiles}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\BlackPearl GPUI"; Filename: "{app}\blackpearl.exe"

[Registry]
Root: HKCU; Subkey: "Software\Classes\BlackPearl.GPUI.Video"; ValueType: string; ValueName: ""; ValueData: "Video"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\BlackPearl.GPUI.Video\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\blackpearl.exe,0"
Root: HKCU; Subkey: "Software\Classes\BlackPearl.GPUI.Video\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\blackpearl.exe"" ""%1"""
Root: HKCU; Subkey: "Software\BlackPearl-GPUI\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "BlackPearl GPUI"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\BlackPearl-GPUI\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Watch your videos alone or together."
Root: HKCU; Subkey: "Software\BlackPearl-GPUI\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: "{app}\blackpearl.exe,0"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "BlackPearl GPUI"; ValueData: "Software\BlackPearl-GPUI\Capabilities"; Flags: uninsdeletevalue
#include Associations

[Run]
Filename: "{app}\blackpearl.exe"; Description: "Open BlackPearl"; Flags: nowait postinstall skipifsilent
Filename: "{app}\blackpearl.exe"; Flags: nowait skipifnotsilent; Check: Updating

[Code]
function Updating: Boolean;
begin
  Result := ExpandConstant('{param:BLACKPEARLUPDATE|0}') = '1';
end;
