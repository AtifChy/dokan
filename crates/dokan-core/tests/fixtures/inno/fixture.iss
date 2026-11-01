[Setup]
AppName=dokan extraction fixture
AppVersion=opaque-version
DefaultDirName={autopf}\dokan-fixture
OutputDir=output
OutputBaseFilename=stored
Compression=none
SolidCompression=no
Uninstallable=no
CreateAppDir=no
PrivilegesRequired=lowest

[Files]
Source: "payload.txt"; DestDir: "{app}\bin"; DestName: "tool.txt"
Source: "payload.txt"; DestDir: "{app}\shared"; DestName: "copy.txt"
Source: "payload.txt"; DestDir: "{tmp}"; DestName: "outside.txt"
