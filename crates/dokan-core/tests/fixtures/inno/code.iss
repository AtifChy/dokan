[Setup]
AppName=dokan Inno code-root fixture
AppVersion=opaque-version
DefaultDirName={autopf}\dokan-code-root-fixture
OutputDir=output
OutputBaseFilename=code
Compression=none
SolidCompression=no
Uninstallable=no
CreateAppDir=no
PrivilegesRequired=lowest

[Files]
Source: "payload.txt"; DestDir: "{app}\bin"; DestName: "zed-under-app.txt"
Source: "payload.txt"; DestDir: "{code:GetInstallDir}"; DestName: "Zed.exe"

[Code]
function GetInstallDir(Param: String): String;
begin
  Result := ExpandConstant('{autopf}\dokan-code-root-fixture');
end;
