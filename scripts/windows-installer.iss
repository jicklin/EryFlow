#ifndef Payload
  #error Pass /DPayload=<portable directory>
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
[Setup]
SetupIconFile=..\assets\icons\EryFlow.ico
AppId=EryFlow.Desktop
AppName=EryFlow
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\EryFlow
PrivilegesRequired=lowest
DefaultGroupName=EryFlow
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\EryFlow.exe
OutputDir=..\dist
OutputBaseFilename=EryFlow-windows-{#Arch}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes
#if Arch == "arm64"
ArchitecturesAllowed=arm64
#else
ArchitecturesAllowed=x64compatible
#endif

[Files]
Source: "{#Payload}\EryFlow.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\input-engine\*"; DestDir: "{app}\input-engine"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#Payload}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\EryFlow"; Filename: "{app}\EryFlow.exe"

[Registry]
Root: HKCU; Subkey: "Software\Classes\*\shell\EryFlow.SendFile"; ValueType: string; ValueName: "MUIVerb"; ValueData: "通过 EryFlow 发送"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\*\shell\EryFlow.SendFile"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\EryFlow.exe,0"
Root: HKCU; Subkey: "Software\Classes\*\shell\EryFlow.SendFile"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Single"
Root: HKCU; Subkey: "Software\Classes\*\shell\EryFlow.SendFile\command"; ValueType: string; ValueData: """{app}\EryFlow.exe"" --send-file ""%1"""
