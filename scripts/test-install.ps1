[CmdletBinding()]
param()

# Offline checks for install.ps1 using local release assets as the download source.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$installer = Join-Path $repo 'install.ps1'
$work = Join-Path ([IO.Path]::GetTempPath()) ('dokan-install-test-' + [guid]::NewGuid().ToString('N'))

function Assert {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) {
        throw "assertion failed: $Message"
    }
}

function New-ByteFile {
    param([string]$Path, [string]$Version)
    $payload = New-Object byte[] 514
    $payload[0] = 0x4D
    $payload[1] = 0x5A
    [IO.File]::WriteAllBytes($Path, $payload)
    [IO.File]::AppendAllText($Path, "$Version/$(Split-Path -Leaf $Path)")
}

function Write-Utf8File {
    param([string]$Path, [string]$Value)
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [IO.File]::WriteAllText($Path, $Value, $encoding)
}

function New-FakeRelease {
    param(
        [string]$Directory,
        [string]$Version,
        [switch]$CorruptChecksum,
        [switch]$ZipSlip
    )
    New-Item -ItemType Directory -Path $Directory -Force | Out-Null
    $content = Join-Path $Directory "content-$Version"
    New-Item -ItemType Directory -Path $content -Force | Out-Null
    New-ByteFile (Join-Path $content 'dokan.exe') $Version
    New-ByteFile (Join-Path $content 'dokan-shim.exe') $Version
    Write-Utf8File (Join-Path $content 'LICENSE') 'MIT'
    $build = [ordered]@{
        version = $Version
        tag     = "v$Version"
        target  = 'x86_64-pc-windows-msvc'
        commit  = 'test'
    }
    Write-Utf8File (Join-Path $content 'build.json') ($build | ConvertTo-Json)

    $zip = Join-Path $Directory "dokan-$Version-x86_64-pc-windows-msvc.zip"
    if (Test-Path -LiteralPath $zip) {
        Remove-Item -LiteralPath $zip -Force
    }
    Compress-Archive -Path (Join-Path $content '*') -DestinationPath $zip

    if ($ZipSlip) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [IO.Compression.ZipFile]::Open($zip, 'Update')
        try {
            $entry = $archive.CreateEntry('../evil.txt')
            $writer = New-Object System.IO.StreamWriter($entry.Open())
            try { $writer.Write('escaped') } finally { $writer.Dispose() }
        }
        finally {
            $archive.Dispose()
        }
    }

    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($CorruptChecksum) {
        $hash = '0' * 64
    }
    Write-Utf8File (Join-Path $Directory 'SHA256SUMS') "$hash  $(Split-Path -Leaf $zip)`n"
}

$engine = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
    $engine = (Get-Command pwsh -ErrorAction Stop).Source
}

function Invoke-Installer {
    param([string[]]$Arguments)
    $merged = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $installer) + $Arguments
    $output = & $engine @merged 2>&1 | Out-String
    return [pscustomobject]@{
        Code   = $LASTEXITCODE
        Output = $output
    }
}

$originalUserPath = [Environment]::GetEnvironmentVariable('Path', 'User')

try {
    New-Item -ItemType Directory -Path $work -Force | Out-Null

    $release010 = Join-Path $work 'release-0.1.0'
    $release020 = Join-Path $work 'release-0.2.0'
    $releaseRc2 = Join-Path $work 'release-0.3.0-rc2'
    $releaseRc10 = Join-Path $work 'release-0.3.0-rc10'
    $release030 = Join-Path $work 'release-0.3.0'
    $releaseBad = Join-Path $work 'release-bad-checksum'
    $releaseSlip = Join-Path $work 'release-zip-slip'
    New-FakeRelease $release010 '0.1.0'
    New-FakeRelease $release020 '0.2.0'
    New-FakeRelease $releaseRc2 '0.3.0-rc2'
    New-FakeRelease $releaseRc10 '0.3.0-rc10'
    New-FakeRelease $release030 '0.3.0'
    New-FakeRelease $releaseBad '0.1.0' -CorruptChecksum
    New-FakeRelease $releaseSlip '0.1.0' -ZipSlip

    $root = Join-Path $work 'root'
    $bin = Join-Path $root 'bin'

    [Console]::Out.WriteLine('canonical version validation')
    foreach ($invalidVersion in @('01.2.3', '1.02.3', '1.2.03', '1.2.3-rc0', '1.2.3-rc01', '1.2.3-rc', '1.2.3-RC1')) {
        $result = Invoke-Installer @('-Version', $invalidVersion, '-Root', (Join-Path $work 'root-invalid'), '-BaseUrl', $release010, '-NoPath')
        Assert ($result.Code -eq 2) "invalid version $invalidVersion exited $($result.Code): $($result.Output)"
    }

    [Console]::Out.WriteLine('release candidate ordering')
    $rcRoot = Join-Path $work 'root-rc'
    $result = Invoke-Installer @('-Version', '0.3.0-rc2', '-Root', $rcRoot, '-BaseUrl', $releaseRc2, '-NoPath')
    Assert ($result.Code -eq 0) "rc2 install exited $($result.Code): $($result.Output)"
    $result = Invoke-Installer @('-Version', '0.3.0-rc10', '-Root', $rcRoot, '-BaseUrl', $releaseRc10, '-NoPath')
    Assert ($result.Code -eq 0) "rc10 upgrade exited $($result.Code): $($result.Output)"
    $result = Invoke-Installer @('-Version', '0.3.0-rc2', '-Root', $rcRoot, '-BaseUrl', $releaseRc2, '-NoPath')
    Assert ($result.Code -eq 1) "rc2 downgrade exited $($result.Code): $($result.Output)"
    $result = Invoke-Installer @('-Version', '0.3.0', '-Root', $rcRoot, '-BaseUrl', $release030, '-NoPath')
    Assert ($result.Code -eq 0) "stable upgrade exited $($result.Code): $($result.Output)"
    $result = Invoke-Installer @('-Version', '0.3.0-rc10', '-Root', $rcRoot, '-BaseUrl', $releaseRc10, '-NoPath')
    Assert ($result.Code -eq 1) "stable-to-rc downgrade exited $($result.Code): $($result.Output)"

    [Console]::Out.WriteLine('fresh install')
    $result = Invoke-Installer @('-Version', '0.1.0', '-Root', $root, '-BaseUrl', $release010, '-NoPath')
    Assert ($result.Code -eq 0) "fresh install exited $($result.Code): $($result.Output)"
    Assert (Test-Path -LiteralPath (Join-Path $bin 'dokan.exe')) 'dokan.exe was not installed'
    Assert (Test-Path -LiteralPath (Join-Path $bin 'dokan-shim.exe')) 'dokan-shim.exe was not installed'
    Assert (Test-Path -LiteralPath (Join-Path $bin 'installed.json')) 'installed.json was not written'
    $marker = Get-Content -LiteralPath (Join-Path $bin 'installed.json') -Raw | ConvertFrom-Json
    Assert ($marker.version -eq '0.1.0') 'marker version is wrong'
    Assert ($marker.source -eq 'github-release') 'marker source is wrong'
    $installedHash = (Get-FileHash -LiteralPath (Join-Path $bin 'dokan.exe') -Algorithm SHA256).Hash

    [Console]::Out.WriteLine('self-update excludes repairs and removal')
    $lock = [IO.File]::Open((Join-Path $bin '.self-update.lock'), 'CreateNew', 'Write', 'None')
    try {
        $result = Invoke-Installer @('-Version', '0.2.0', '-Root', $root, '-BaseUrl', $release020, '-NoPath', '-Force')
        Assert ($result.Code -eq 5) "concurrent repair exited $($result.Code): $($result.Output)"
        $result = Invoke-Installer @('-Root', $root, '-Uninstall', '-Force')
        Assert ($result.Code -eq 5) "concurrent removal exited $($result.Code): $($result.Output)"
    }
    finally {
        $lock.Dispose()
        Remove-Item -LiteralPath (Join-Path $bin '.self-update.lock')
    }
    $journal = Join-Path $bin '.dokan-self-update.json'
    Write-Utf8File $journal 'pending'
    $result = Invoke-Installer @('-Root', $root, '-Uninstall', '-Force')
    Assert ($result.Code -eq 5 -and $result.Output -match '--recover') 'pending self-update did not block removal'
    Assert ((Get-Content $journal -Raw) -eq 'pending') 'installer changed the self-update journal'
    Remove-Item -LiteralPath $journal

    [Console]::Out.WriteLine('idempotent reinstall')
    $result = Invoke-Installer @('-Version', '0.1.0', '-Root', $root, '-BaseUrl', $release010, '-NoPath')
    Assert ($result.Code -eq 0) "reinstall exited $($result.Code): $($result.Output)"
    Assert ($result.Output -match 'already installed') 'reinstall did not report the existing version'
    Assert ((Get-FileHash -LiteralPath (Join-Path $bin 'dokan.exe') -Algorithm SHA256).Hash -eq $installedHash) 'reinstall changed dokan.exe'

    [Console]::Out.WriteLine('locked upgrades preserve the installation and allow retry')
    $upgrade = @('-Version', '0.2.0', '-Root', $root, '-BaseUrl', $release020, '-NoPath')
    $executables = @('dokan-shim.exe', 'dokan.exe')
    $originals = foreach ($name in ($executables + 'installed.json')) {
        Get-FileHash -LiteralPath (Join-Path $bin $name)
    }
    foreach ($name in ($executables + 'installed.json')) {
        $lock = [IO.File]::Open((Join-Path $bin $name), 'Open', 'Read', 'Read')
        try { $result = Invoke-Installer $upgrade } finally { $lock.Dispose() }
        Assert ($result.Code -eq 5) "locked $name exited $($result.Code): $($result.Output)"
        foreach ($original in $originals) {
            Assert ((Get-FileHash -LiteralPath $original.Path).Hash -eq $original.Hash) "locking $name changed $($original.Path)"
        }
    }
    $result = Invoke-Installer $upgrade
    Assert ($result.Code -eq 0) "upgrade retry exited $($result.Code): $($result.Output)"
    Assert ((Get-Content (Join-Path $bin 'installed.json') -Raw | ConvertFrom-Json).version -eq '0.2.0') 'retry left the old marker'
    foreach ($name in $executables) {
        $expected = Get-FileHash -LiteralPath (Join-Path $release020 "content-0.2.0/$name")
        Assert ((Get-FileHash -LiteralPath (Join-Path $bin $name)).Hash -eq $expected.Hash) "retry did not install $name"
    }

    [Console]::Out.WriteLine('checksum mismatch is rejected')
    $badRoot = Join-Path $work 'root-bad'
    $result = Invoke-Installer @('-Version', '0.1.0', '-Root', $badRoot, '-BaseUrl', $releaseBad, '-NoPath')
    Assert ($result.Code -eq 3) "checksum mismatch exited $($result.Code): $($result.Output)"
    Assert (-not (Test-Path -LiteralPath (Join-Path $badRoot 'bin'))) 'checksum failure created bin'

    [Console]::Out.WriteLine('zip slip is rejected')
    $slipRoot = Join-Path $work 'root-slip'
    $result = Invoke-Installer @('-Version', '0.1.0', '-Root', $slipRoot, '-BaseUrl', $releaseSlip, '-NoPath')
    Assert ($result.Code -eq 3) "zip slip exited $($result.Code): $($result.Output)"
    Assert (-not (Test-Path -LiteralPath (Join-Path $slipRoot 'evil.txt'))) 'zip slip wrote outside the staging directory'

    [Console]::Out.WriteLine('unmanaged bin is refused')
    $unmanagedRoot = Join-Path $work 'root-unmanaged'
    $unmanagedBin = Join-Path $unmanagedRoot 'bin'
    New-Item -ItemType Directory -Path $unmanagedBin -Force | Out-Null
    $personal = @('stray.txt', '.old-personal/keep.txt', '.install-personal/keep.txt', '.installed-personal.json')
    foreach ($name in $personal) {
        $path = Join-Path $unmanagedBin $name
        [IO.Directory]::CreateDirectory((Split-Path -Parent $path)) | Out-Null
        Write-Utf8File $path $name
    }
    $unmanaged = @('-Version', '0.1.0', '-Root', $unmanagedRoot, '-BaseUrl', $release010, '-NoPath')
    foreach ($force in @($false, $true)) {
        $code = if ($force) { 0 } else { 4 }
        if ($force) { $unmanaged += '-Force' }
        $result = Invoke-Installer $unmanaged
        Assert ($result.Code -eq $code) "unmanaged bin expected $code, got $($result.Code): $($result.Output)"
        foreach ($name in $personal) {
            Assert ((Get-Content -LiteralPath (Join-Path $unmanagedBin $name) -Raw) -ceq $name) "installer changed $name"
        }
    }
    Assert (Test-Path -LiteralPath (Join-Path $unmanagedBin 'dokan.exe')) 'forced install did not place dokan.exe'

    [Console]::Out.WriteLine('downgrade needs force')
    $upgradeRoot = Join-Path $work 'root-upgrade'
    $result = Invoke-Installer @('-Version', '0.2.0', '-Root', $upgradeRoot, '-BaseUrl', $release020, '-NoPath')
    Assert ($result.Code -eq 0) "0.2.0 install exited $($result.Code): $($result.Output)"
    $result = Invoke-Installer @('-Version', '0.1.0', '-Root', $upgradeRoot, '-BaseUrl', $release010, '-NoPath')
    Assert ($result.Code -eq 1) "downgrade exited $($result.Code): $($result.Output)"
    $result = Invoke-Installer @('-Version', '0.1.0', '-Root', $upgradeRoot, '-BaseUrl', $release010, '-NoPath', '-Force')
    Assert ($result.Code -eq 0) "forced downgrade exited $($result.Code): $($result.Output)"
    $marker = Get-Content -LiteralPath (Join-Path $upgradeRoot 'bin/installed.json') -Raw | ConvertFrom-Json
    Assert ($marker.version -eq '0.1.0') 'forced downgrade did not record 0.1.0'

    [Console]::Out.WriteLine('uninstall keeps package data')
    New-Item -ItemType Directory -Path (Join-Path $root 'apps/demo') -Force | Out-Null
    $result = Invoke-Installer @('-Root', $root, '-Uninstall')
    Assert ($result.Code -eq 0) "uninstall exited $($result.Code): $($result.Output)"
    Assert (-not (Test-Path -LiteralPath (Join-Path $bin 'dokan.exe'))) 'uninstall left dokan.exe'
    Assert (-not (Test-Path -LiteralPath (Join-Path $bin 'dokan-shim.exe'))) 'uninstall left dokan-shim.exe'
    Assert (-not (Test-Path -LiteralPath (Join-Path $bin 'installed.json'))) 'uninstall left installed.json'
    Assert (Test-Path -LiteralPath (Join-Path $root 'apps/demo')) 'uninstall removed package data'

    $finalUserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    Assert ($finalUserPath -eq $originalUserPath) 'the test changed the user PATH'

    [Console]::Out.WriteLine('installer tests passed')
}
finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
