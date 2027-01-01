[Setup]
AppName=dokan duplicate destination fixture
AppVersion=1.0
DefaultDirName={autopf}\dokan-duplicate-fixture
OutputDir=output
OutputBaseFilename=duplicate
Compression=lzma2
SolidCompression=no
Uninstallable=no
CreateAppDir=no
PrivilegesRequired=lowest

[Files]
Source: "payloads\text-a.txt"; DestDir: "{app}"; DestName: "dupe.txt"
Source: "payloads\text-b.txt"; DestDir: "{app}"; DestName: "dupe.txt"
Source: "payloads\extension-a"; DestDir: "{app}"; DestName: "dupe"
Source: "payloads\extension-b"; DestDir: "{app}"; DestName: "dupe"
Source: "payloads\multi-a.bin"; DestDir: "{app}"; DestName: "dupe.tar.gz"
Source: "payloads\multi-b.bin"; DestDir: "{app}"; DestName: "dupe.tar.gz"
Source: "payloads\repeat-source.txt"; DestDir: "{app}"; DestName: "repeat.dat"
Source: "payloads\repeat-source.txt"; DestDir: "{app}"; DestName: "repeat.dat"
