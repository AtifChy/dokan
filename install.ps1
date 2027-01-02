#Requires -Version 5.1
<#
.SYNOPSIS
Installs a prebuilt dokan release under the selected dokan root.

.DESCRIPTION
Downloads the release archive and SHA256SUMS, verifies the digest, then places
dokan.exe and dokan-shim.exe under <root>\bin. Program files are installed state:
uninstalling removes only bin, while packages, buckets and other root data stay.

Precedence for the root matches the CLI: -Root, DOKAN_ROOT, %LOCALAPPDATA%\dokan,
then %USERPROFILE%\.dokan. No administrator rights are needed.

.PARAMETER Version
Release version such as 0.1.0-rc6, or latest (default).
Release candidates use X.Y.Z-rcN, where N is a positive integer.

.PARAMETER Root
Dokan root. Falls back to DOKAN_ROOT, %LOCALAPPDATA%\dokan, %USERPROFILE%\.dokan.

.PARAMETER Repository
GitHub repository publishing the release.

.PARAMETER BaseUrl
Release asset base used by tests. Accepts an HTTP(S) base or a local directory.

.PARAMETER Force
Replaces unmanaged files in bin, reinstalls the same version, or downgrades.

.PARAMETER NoPath
Skips adding <root>\bin to DOKAN_PATH and PATH (or directly to PATH when use_dokan_path is false).

.PARAMETER EnvironmentKey
HKCU registry subkey holding user environment variables. Intended for isolated tests.

.PARAMETER Uninstall
Removes both executables, the marker and Dokan-managed PATH entries. Other root data stays.
#>
[CmdletBinding()]
param(
    [string]$Version = 'latest',
    [string]$Root,
    [string]$Repository = 'AtifChy/dokan',
    [string]$BaseUrl,
    [string]$EnvironmentKey = 'Environment',
    [switch]$Force,
    [switch]$NoPath,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'

$script:Target = 'x86_64-pc-windows-msvc'
$script:ExitCode = 1
$script:AsScript = -not [string]::IsNullOrEmpty($PSCommandPath)
$script:Executables = @('dokan-shim.exe', 'dokan.exe')
$script:UpdateLock = '.self-update.lock'

function Fail {
    param([int]$Code, [string]$Message)
    $script:ExitCode = $Code
    throw (New-Object System.Exception $Message)
}

function Write-Step {
    param([string]$Message)
    [Console]::Out.WriteLine($Message)
}

function Normalize-Directory {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    return [IO.Path]::GetFullPath($Path)
}

function Resolve-Root {
    param([string]$Requested)
    $environmentRoot = $env:DOKAN_ROOT
    if (-not [string]::IsNullOrWhiteSpace($Requested)) {
        $chosen = $Requested
        $source = '-Root'
    }
    elseif (-not [string]::IsNullOrWhiteSpace($environmentRoot)) {
        $chosen = $environmentRoot
        $source = 'DOKAN_ROOT'
    }
    elseif (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        $chosen = Join-Path $env:LOCALAPPDATA 'dokan'
        $source = 'LOCALAPPDATA'
    }
    elseif (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
        $chosen = Join-Path $env:USERPROFILE '.dokan'
        $source = 'USERPROFILE'
    }
    else {
        Fail 2 'no dokan root is available: pass -Root or set DOKAN_ROOT'
    }

    $root = Normalize-Directory $chosen
    if (Test-Path -LiteralPath $root -PathType Leaf) {
        Fail 2 "the dokan root is a file: $root"
    }
    if ($source -ne '-Root' -and -not [string]::IsNullOrWhiteSpace($environmentRoot)) {
        $normalizedEnvironment = Normalize-Directory $environmentRoot
        if (-not [string]::Equals($root, $normalizedEnvironment, [StringComparison]::OrdinalIgnoreCase)) {
            Write-Step "warning: DOKAN_ROOT is set to $normalizedEnvironment, installing to $root"
        }
    }
    return $root
}

function Resolve-Version {
    param([string]$Requested, [string]$Repository, [string]$BaseUrl)
    if ([string]::IsNullOrWhiteSpace($Requested) -or $Requested -eq 'latest') {
        if (-not [string]::IsNullOrWhiteSpace($BaseUrl)) {
            Fail 2 '-BaseUrl requires an explicit -Version'
        }
        $uri = "https://api.github.com/repos/$Repository/releases/latest"
        try {
            $release = Invoke-RestMethod -Uri $uri -UseBasicParsing -Headers @{
                'User-Agent' = 'dokan-install'
                'Accept'     = 'application/vnd.github+json'
            }
        }
        catch {
            Fail 1 "could not resolve the latest release: $($_.Exception.Message). Pass -Version X.Y.Z."
        }
        $tag = [string]$release.tag_name
        if ([string]::IsNullOrWhiteSpace($tag)) {
            Fail 1 'the latest release has no tag name'
        }
        $version = $tag.TrimStart('v', 'V')
    }
    else {
        $version = $Requested.Trim()
        if ($version.StartsWith('v') -or $version.StartsWith('V')) {
            $version = $version.Substring(1)
        }
    }
    if ($version -cnotmatch '\A(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-rc[1-9][0-9]*)?\z') {
        Fail 2 "unsupported version '$version': expected X.Y.Z or X.Y.Z-rcN"
    }
    return $version
}

function Compare-Version {
    param([string]$Left, [string]$Right)
    $leftParts = $Left -split '-rc'
    $rightParts = $Right -split '-rc'
    $order = ([version]$leftParts[0]).CompareTo([version]$rightParts[0])
    if ($order -ne 0) { return $order }
    if ($leftParts.Count -eq 2 -and $rightParts.Count -eq 1) { return -1 }
    if ($leftParts.Count -eq 1 -and $rightParts.Count -eq 2) { return 1 }
    if ($leftParts.Count -eq 2) {
        return ([bigint]$leftParts[1]).CompareTo([bigint]$rightParts[1])
    }
    return 0
}

function Get-ReleaseBase {
    param([string]$BaseUrl, [string]$Repository, [string]$Version)
    if (-not [string]::IsNullOrWhiteSpace($BaseUrl)) {
        return $BaseUrl.TrimEnd('/', '\')
    }
    return "https://github.com/$Repository/releases/download/v$Version"
}

function Get-Asset {
    param([string]$Base, [string]$Name, [string]$Destination)
    if ($Base -match '^https?://') {
        $location = "$Base/$Name"
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        try {
            Invoke-WebRequest -Uri $location -OutFile $Destination -UseBasicParsing
        }
        catch {
            throw "download failed for ${Name}: $($_.Exception.Message)"
        }
    }
    else {
        $location = Join-Path $Base $Name
        if (-not (Test-Path -LiteralPath $location -PathType Leaf)) {
            throw "release asset not found: $location"
        }
        Copy-Item -LiteralPath $location -Destination $Destination
    }
}

function Assert-Checksum {
    param([string]$ZipPath, [string]$SumsPath, [string]$ZipName)
    $expected = @()
    foreach ($line in (Get-Content -LiteralPath $SumsPath)) {
        if ($line -match '^\s*([0-9A-Fa-f]{64})\s+\*?(.+?)\s*$') {
            $name = $matches[2]
            if ([string]::Equals($name, $ZipName, [StringComparison]::OrdinalIgnoreCase)) {
                $expected += $matches[1].ToLowerInvariant()
            }
        }
    }
    if ($expected.Count -ne 1) {
        Fail 3 "SHA256SUMS must contain exactly one entry for $ZipName"
    }
    $actual = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected[0]) {
        Fail 3 "SHA-256 mismatch for ${ZipName}: expected $($expected[0]), got $actual"
    }
}

function Expand-ReleaseArchive {
    param([string]$ZipPath, [string]$Destination)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $root = [IO.Path]::GetFullPath($Destination).TrimEnd('\') + '\'
    $archive = [IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        foreach ($entry in $archive.Entries) {
            $name = $entry.FullName
            if ([string]::IsNullOrEmpty($name)) { continue }
            $normalized = $name.Replace('/', '\')
            if ([IO.Path]::IsPathRooted($normalized) -or $normalized -match '(^|\\)\.\.(\\|$)') {
                Fail 3 "archive entry escapes the destination: $name"
            }
            $full = [IO.Path]::GetFullPath((Join-Path $Destination $normalized))
            if (-not $full.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) {
                Fail 3 "archive entry escapes the destination: $name"
            }
        }
    }
    finally {
        $archive.Dispose()
    }
    if (Test-Path -LiteralPath $Destination) {
        Remove-Item -LiteralPath $Destination -Recurse -Force
    }
    [IO.Compression.ZipFile]::ExtractToDirectory($ZipPath, $Destination)
}

function Test-PeFile {
    param([string]$Path)
    $stream = [IO.File]::OpenRead($Path)
    try {
        if ($stream.Length -lt 2) { return $false }
        $header = New-Object byte[] 2
        [void]$stream.Read($header, 0, 2)
        return ($header[0] -eq 0x4D -and $header[1] -eq 0x5A)
    }
    finally {
        $stream.Dispose()
    }
}

function Read-Marker {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    try {
        return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
    }
    catch {
        return $null
    }
}

function Write-Marker {
    param([string]$Path, [string]$Json)
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [IO.File]::WriteAllText($Path, $Json, $encoding)
}

function Get-FileSha256 {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Split-PathValue {
    param([string]$Value)
    if ([string]::IsNullOrEmpty($Value)) { return @() }
    return @($Value -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
}

function Get-PathComparisonKey {
    param([string]$Entry)
    $value = $Entry.Trim().Trim('"')
    if ([string]::IsNullOrWhiteSpace($value)) { return '' }
    if ($value.StartsWith('%') -and $value.EndsWith('%')) { return $value }
    $expanded = $value
    try {
        $expanded = [Environment]::ExpandEnvironmentVariables($value)
    }
    catch {
    }
    if ($expanded.Contains(';') -or $expanded.Contains('%')) {
        return $value.TrimEnd('\')
    }
    try {
        return [IO.Path]::GetFullPath($expanded).TrimEnd('\')
    }
    catch {
        return $expanded.TrimEnd('\')
    }
}

function Test-PathListContainsRaw {
    param([string]$Value, [string]$Entry)
    $wanted = $Entry.Trim().Trim('"')
    foreach ($existing in (Split-PathValue $Value)) {
        if ([string]::Equals($existing.Trim().Trim('"'), $wanted, [StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    return $false
}

function Use-DokanPathVariable {
    param([string]$Root)
    $configPath = Join-Path $Root 'config.json'
    if (-not (Test-Path -LiteralPath $configPath -PathType Leaf)) { return $true }
    try {
        $config = Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json
        if ($null -ne $config -and $config.PSObject.Properties.Name -contains 'use_dokan_path') {
            if ($config.use_dokan_path -is [bool] -and -not $config.use_dokan_path) {
                return $false
            }
        }
    }
    catch {
    }
    return $true
}

function Get-UserEnvironmentVariable {
    param([string]$Name)
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($EnvironmentKey, $false)
    if ($null -eq $key) {
        return [pscustomobject]@{ Exists = $false; Value = ''; Kind = [Microsoft.Win32.RegistryValueKind]::ExpandString }
    }
    try {
        $raw = $key.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $raw) {
            return [pscustomobject]@{ Exists = $false; Value = ''; Kind = [Microsoft.Win32.RegistryValueKind]::ExpandString }
        }
        return [pscustomobject]@{ Exists = $true; Value = [string]$raw; Kind = $key.GetValueKind($Name) }
    }
    finally {
        $key.Close()
    }
}

function Send-EnvironmentChanged {
    if (-not [string]::Equals($EnvironmentKey, 'Environment', [StringComparison]::OrdinalIgnoreCase)) {
        return
    }
    if (-not ('Dokan.EnvironmentBroadcast' -as [type])) {
        Add-Type -Namespace Dokan -Name EnvironmentBroadcast -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Auto)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hWnd, uint Msg, System.UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out System.UIntPtr lpdwResult);
'@
    }
    $result = [UIntPtr]::Zero
    [void][Dokan.EnvironmentBroadcast]::SendMessageTimeout([IntPtr]0xFFFF, 0x001A, [UIntPtr]::Zero, 'Environment', 0x0002, 5000, [ref]$result)
}

function Set-UserEnvironmentVariable {
    param([string]$Name, [string]$Value, [Microsoft.Win32.RegistryValueKind]$Kind)
    $base = [Microsoft.Win32.Registry]::CurrentUser
    $key = $base.OpenSubKey($EnvironmentKey, $true)
    if ($null -eq $key) { $key = $base.CreateSubKey($EnvironmentKey) }
    if ($null -eq $key) { Fail 1 'could not open the user environment registry key' }
    try {
        $key.SetValue($Name, $Value, $Kind)
    }
    finally {
        $key.Close()
    }
    Send-EnvironmentChanged
}

function Remove-UserEnvironmentVariable {
    param([string]$Name)
    $base = [Microsoft.Win32.Registry]::CurrentUser
    $key = $base.OpenSubKey($EnvironmentKey, $true)
    if ($null -eq $key) { return }
    try {
        if ($null -ne $key.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)) {
            $key.DeleteValue($Name, $false)
        }
    }
    finally {
        $key.Close()
    }
    Send-EnvironmentChanged
}

function Test-PathListContains {
    param([string]$Value, [string]$Entry)
    $wanted = Get-PathComparisonKey $Entry
    foreach ($existing in (Split-PathValue $Value)) {
        if ([string]::Equals((Get-PathComparisonKey $existing), $wanted, [StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    return $false
}

function Test-UserPathContains {
    param([string]$Entry)
    $state = Get-UserEnvironmentVariable 'Path'
    return (Test-PathListContains $state.Value $Entry)
}

function Add-ProcessPathEntry {
    param([string]$Entry)
    if (-not [string]::Equals($EnvironmentKey, 'Environment', [StringComparison]::OrdinalIgnoreCase)) {
        return
    }
    if (-not (Test-PathListContains ([string]$env:Path) $Entry)) {
        if ([string]::IsNullOrWhiteSpace($env:Path)) {
            $env:Path = $Entry
        }
        else {
            $env:Path = $env:Path.TrimEnd(';') + ';' + $Entry
        }
    }
}

function Remove-ProcessPathEntry {
    param([string]$Entry)
    if (-not [string]::Equals($EnvironmentKey, 'Environment', [StringComparison]::OrdinalIgnoreCase)) {
        return
    }
    $wanted = Get-PathComparisonKey $Entry
    $env:Path = (@(Split-PathValue $env:Path | Where-Object { -not [string]::Equals((Get-PathComparisonKey $_), $wanted, [StringComparison]::OrdinalIgnoreCase) }) -join ';')
}

function Add-UserPath {
    param([string]$Entry)
    if (Test-UserPathContains $Entry) {
        Add-ProcessPathEntry $Entry
        return $false
    }
    $state = Get-UserEnvironmentVariable 'Path'
    if ([string]::IsNullOrWhiteSpace($state.Value)) {
        $updated = $Entry
    }
    else {
        $updated = $state.Value.TrimEnd(';') + ';' + $Entry
    }
    # Preserve REG_EXPAND_SZ so existing %VAR% entries keep expanding
    Set-UserEnvironmentVariable 'Path' $updated $state.Kind
    if (-not (Test-UserPathContains $Entry)) {
        Fail 1 "could not add $Entry to the user PATH"
    }
    Add-ProcessPathEntry $Entry
    return $true
}

function Add-UserDokanPath {
    param([string]$Entry)
    $changed = $false
    $dokanState = Get-UserEnvironmentVariable 'DOKAN_PATH'
    if (-not (Test-PathListContains $dokanState.Value $Entry)) {
        if ([string]::IsNullOrWhiteSpace($dokanState.Value)) {
            $updatedDokan = $Entry
        }
        else {
            $updatedDokan = $dokanState.Value.TrimEnd(';') + ';' + $Entry
        }
        $dokanKind = if ($dokanState.Exists) {
            $dokanState.Kind
        }
        elseif ($updatedDokan.Contains('%')) {
            [Microsoft.Win32.RegistryValueKind]::ExpandString
        }
        else {
            [Microsoft.Win32.RegistryValueKind]::String
        }
        Set-UserEnvironmentVariable 'DOKAN_PATH' $updatedDokan $dokanKind
        $changed = $true
        $dokanState = Get-UserEnvironmentVariable 'DOKAN_PATH'
        if (-not (Test-PathListContains $dokanState.Value $Entry)) {
            Fail 1 "could not add $Entry to DOKAN_PATH"
        }
    }

    $pathState = Get-UserEnvironmentVariable 'Path'
    $all = @(Split-PathValue $pathState.Value)
    $wantedEntry = Get-PathComparisonKey $Entry
    $kept = @($all | Where-Object {
        $trimmed = $_.Trim().Trim('"')
        if ($trimmed.Contains('%')) { return $true }
        return -not [string]::Equals((Get-PathComparisonKey $_), $wantedEntry, [StringComparison]::OrdinalIgnoreCase)
    })
    $removedDirect = ($kept.Count -ne $all.Count)
    $hasReference = Test-PathListContainsRaw ($kept -join ';') '%DOKAN_PATH%'
    if (-not $hasReference) {
        $kept = @($kept) + '%DOKAN_PATH%'
    }
    if ($removedDirect -or -not $hasReference -or -not $pathState.Exists -or $pathState.Kind -ne [Microsoft.Win32.RegistryValueKind]::ExpandString) {
        # PATH must be REG_EXPAND_SZ so Windows expands %DOKAN_PATH%
        Set-UserEnvironmentVariable 'Path' ($kept -join ';') ([Microsoft.Win32.RegistryValueKind]::ExpandString)
        $changed = $true
    }

    if ([string]::Equals($EnvironmentKey, 'Environment', [StringComparison]::OrdinalIgnoreCase)) {
        if (-not (Test-PathListContains ([string]$env:DOKAN_PATH) $Entry)) {
            if ([string]::IsNullOrWhiteSpace($env:DOKAN_PATH)) {
                $env:DOKAN_PATH = $Entry
            }
            else {
                $env:DOKAN_PATH = $env:DOKAN_PATH.TrimEnd(';') + ';' + $Entry
            }
        }
        Add-ProcessPathEntry $Entry
    }
    return $changed
}

function Remove-UserPath {
    param([string]$Entry)
    $state = Get-UserEnvironmentVariable 'Path'
    if ([string]::IsNullOrEmpty($state.Value)) { return $false }
    $wanted = Get-PathComparisonKey $Entry
    $all = @(Split-PathValue $state.Value)
    $kept = @($all | Where-Object { -not [string]::Equals((Get-PathComparisonKey $_), $wanted, [StringComparison]::OrdinalIgnoreCase) })
    if ($kept.Count -eq $all.Count) { return $false }
    if ($kept.Count -eq 0) {
        Remove-UserEnvironmentVariable 'Path'
    }
    else {
        Set-UserEnvironmentVariable 'Path' ($kept -join ';') $state.Kind
    }
    Remove-ProcessPathEntry $Entry
    return $true
}

function Remove-UserDokanPath {
    param([string]$Entry)
    $removed = $false
    $dokanState = Get-UserEnvironmentVariable 'DOKAN_PATH'
    if ($dokanState.Exists -and -not [string]::IsNullOrEmpty($dokanState.Value)) {
        $wanted = Get-PathComparisonKey $Entry
        $all = @(Split-PathValue $dokanState.Value)
        $kept = @($all | Where-Object { -not [string]::Equals((Get-PathComparisonKey $_), $wanted, [StringComparison]::OrdinalIgnoreCase) })
        if ($kept.Count -ne $all.Count) {
            $removed = $true
            if ($kept.Count -eq 0) {
                Remove-UserEnvironmentVariable 'DOKAN_PATH'
                [void](Remove-UserPath '%DOKAN_PATH%')
            }
            else {
                Set-UserEnvironmentVariable 'DOKAN_PATH' ($kept -join ';') $dokanState.Kind
            }
        }
    }
    if (Remove-UserPath $Entry) {
        $removed = $true
    }
    if ([string]::Equals($EnvironmentKey, 'Environment', [StringComparison]::OrdinalIgnoreCase)) {
        $wanted = Get-PathComparisonKey $Entry
        $env:DOKAN_PATH = (@(Split-PathValue ([string]$env:DOKAN_PATH) | Where-Object { -not [string]::Equals((Get-PathComparisonKey $_), $wanted, [StringComparison]::OrdinalIgnoreCase) }) -join ';')
        Remove-ProcessPathEntry $Entry
    }
    return $removed
}

# Refuse to mutate unmanaged files unless the caller explicitly forces the operation.
function Assert-ManagedBin {
    param([string]$Bin, $Marker, [bool]$Force, [string]$Action)
    $content = @()
    if (Test-Path -LiteralPath $Bin -PathType Container) {
        $content = @(Get-ChildItem -LiteralPath $Bin -Force | Where-Object Name -ne $script:UpdateLock)
    }
    if ($null -eq $Marker -and $content.Count -gt 0 -and -not $Force) {
        Fail 4 "refusing to $Action unmanaged files in $Bin. Re-run with -Force."
    }
}

# Publish from an invocation-owned directory and undo only completed moves.
function Invoke-Install {
    param(
        [string]$Root,
        [string]$RequestedVersion,
        [string]$Repository,
        [string]$BaseUrl,
        [bool]$Force,
        [bool]$NoPath
    )
    $bin = Join-Path $Root 'bin'
    $markerPath = Join-Path $bin 'installed.json'

    $marker = Read-Marker $markerPath
    Assert-ManagedBin $bin $marker $Force 'replace'

    $version = Resolve-Version $RequestedVersion $Repository $BaseUrl
    if ($null -ne $marker) {
        $installedVersion = [string]$marker.version
        $exe = Join-Path $bin 'dokan.exe'
        $shim = Join-Path $bin 'dokan-shim.exe'
        if ($installedVersion -eq $version -and
            (Test-Path -LiteralPath $exe -PathType Leaf) -and
            (Test-Path -LiteralPath $shim -PathType Leaf) -and
            -not $Force) {
            Write-Step "dokan $version is already installed in $bin"
            return
        }
        if ((Compare-Version $version $installedVersion) -lt 0 -and -not $Force) {
            Fail 1 "dokan $installedVersion is installed. Re-run with -Force to downgrade to $version."
        }
    }

    $temporary = Join-Path ([IO.Path]::GetTempPath()) ('dokan-install-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $temporary | Out-Null
    try {
        $zipName = "dokan-$version-$($script:Target).zip"
        $zipPath = Join-Path $temporary $zipName
        $sumsPath = Join-Path $temporary 'SHA256SUMS'
        $base = Get-ReleaseBase $BaseUrl $Repository $version

        Write-Step "Installing dokan $version to $bin"
        try {
            Get-Asset $base $zipName $zipPath
            Get-Asset $base 'SHA256SUMS' $sumsPath
        }
        catch {
            Fail 3 $_.Exception.Message
        }
        $size = [math]::Round((Get-Item -LiteralPath $zipPath).Length / 1MB, 1)
        Write-Step "Downloaded $zipName ($size MiB)"

        Assert-Checksum $zipPath $sumsPath $zipName
        Write-Step 'Verified SHA-256'

        $staging = Join-Path $temporary 'staging'
        Expand-ReleaseArchive $zipPath $staging
        foreach ($name in $script:Executables) {
            $path = Join-Path $staging $name
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
                Fail 3 "the archive is missing $name"
            }
            if (-not (Test-PeFile $path)) {
                Fail 3 "$name is not a Windows executable"
            }
        }
        $buildPath = Join-Path $staging 'build.json'
        if (-not (Test-Path -LiteralPath $buildPath -PathType Leaf)) {
            Fail 3 'the archive is missing build.json'
        }
        $build = Get-Content -LiteralPath $buildPath -Raw | ConvertFrom-Json
        if ([string]$build.version -ne $version) {
            Fail 3 "the archive build version '$($build.version)' does not match $version"
        }
        if (-not (Test-Path -LiteralPath (Join-Path $staging 'LICENSE') -PathType Leaf)) {
            Fail 3 'the archive is missing LICENSE'
        }

        New-Item -ItemType Directory -Path $bin -Force | Out-Null
        $nonce = [guid]::NewGuid().ToString('N')
        $stage = Join-Path $bin ".install-$nonce"
        $old = Join-Path $stage 'backup'
        $backedUp = @()
        $published = @()
        $retain = $false
        New-Item -ItemType Directory -Path $stage | Out-Null
        try {
            New-Item -ItemType Directory -Path $old | Out-Null
            foreach ($name in $script:Executables) {
                Move-Item -LiteralPath (Join-Path $staging $name) -Destination (Join-Path $stage $name)
            }
            foreach ($name in $script:Executables) {
                $target = Join-Path $bin $name
                if (Test-Path -LiteralPath $target) {
                    [IO.File]::Move($target, (Join-Path $old $name))
                    $backedUp += $name
                }
            }
            foreach ($name in $script:Executables) {
                [IO.File]::Move((Join-Path $stage $name), (Join-Path $bin $name))
                $published += $name
            }

            $files = [ordered]@{}
            foreach ($name in $script:Executables) {
                $files[$name] = Get-FileSha256 (Join-Path $bin $name)
            }
            $record = [ordered]@{
                schema_version = 1
                source         = 'github-release'
                repository     = $Repository
                version        = $version
                tag            = "v$version"
                target         = $script:Target
                commit         = [string]$build.commit
                installed_at   = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
                root           = $Root
                files          = $files
            }
            $markerTemporary = Join-Path $stage 'installed.json'
            Write-Marker $markerTemporary ($record | ConvertTo-Json -Depth 4)
            if ([IO.File]::Exists($markerPath)) {
                [IO.File]::Replace($markerTemporary, $markerPath, (Join-Path $old 'installed.json'))
            } else {
                [IO.File]::Move($markerTemporary, $markerPath)
            }
        }
        catch {
            $reason = $_.Exception.Message
            $retain = $true
            if ([IO.File]::Exists((Join-Path $old 'installed.json'))) {
                $backedUp += 'installed.json'
            }
            $incomplete = $false
            foreach ($name in @($script:Executables + 'installed.json')) {
                $target = Join-Path $bin $name
                try {
                    if ($published -contains $name) { [IO.File]::Delete($target) }
                    if ($backedUp -contains $name) { [IO.File]::Move((Join-Path $old $name), $target) }
                }
                catch {
                    $incomplete = $true
                    Write-Warning $_.Exception.Message
                }
            }
            if ($incomplete) { Fail 1 "installation failed: $reason. Rollback incomplete. Check $old for backups." }
            $retain = $false
            if ($reason -match 'being used by another process|Access is denied') {
                Fail 5 "dokan or one of its shims is running. Close it and retry."
            }
            Fail 1 "installation failed: $reason"
        }

        finally {
            if (-not $retain) {
                Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
    finally {
        Remove-Item -LiteralPath $temporary -Recurse -Force -ErrorAction SilentlyContinue
    }

    if ($NoPath) {
        Write-Step "Add $bin to PATH to run dokan"
        return
    }
    if (Use-DokanPathVariable $Root) {
        if (Add-UserDokanPath $bin) {
            Write-Step "Added $bin to DOKAN_PATH and ensured %DOKAN_PATH% is on your user PATH"
            Write-Step 'Open a new shell to use dokan'
        }
        else {
            Write-Step "$bin is already on DOKAN_PATH and %DOKAN_PATH% is on your user PATH"
        }
    }
    elseif (Add-UserPath $bin) {
        Write-Step "Added $bin to your user PATH"
        Write-Step 'Open a new shell to use dokan'
    }
    else {
        Write-Step "$bin is already on your user PATH"
    }
}

function Invoke-Uninstall {
    param([string]$Root, [bool]$Force)
    $bin = Join-Path $Root 'bin'
    if (-not (Test-Path -LiteralPath $bin -PathType Container)) {
        Write-Step "dokan is not installed in $Root"
        return
    }

    $markerPath = Join-Path $bin 'installed.json'
    $marker = Read-Marker $markerPath
    Assert-ManagedBin $bin $marker $Force 'remove'

    foreach ($name in @($script:Executables + 'installed.json')) {
        $path = Join-Path $bin $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
        try {
            Remove-Item -LiteralPath $path -Force
        }
        catch {
            if ($_.Exception.Message -match 'being used by another process|Access is denied') {
                Fail 5 "dokan is running. Close it and retry."
            }
            Fail 1 "could not remove ${path}: $($_.Exception.Message)"
        }
    }

    if (Remove-UserDokanPath $bin) {
        Write-Step "Removed $bin from your user PATH configuration"
    }
    if (@(Get-ChildItem -LiteralPath $bin -Force | Where-Object Name -ne $script:UpdateLock).Count) {
        Write-Step "Left other files in $bin"
    }

    $apps = Join-Path $Root 'apps'
    if (Test-Path -LiteralPath $apps -PathType Container) {
        $count = @(Get-ChildItem -LiteralPath $apps -Directory -Force).Count
        if ($count -gt 0) {
            Write-Step "warning: $count installed packages remain and their command shims will stop working"
        }
    }
    Write-Step "Package data remains in $Root"
}

try {
    $architecture = if (-not [string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITEW6432)) {
        $env:PROCESSOR_ARCHITEW6432
    }
    else {
        $env:PROCESSOR_ARCHITECTURE
    }
    if ($architecture -ne 'AMD64') {
        Fail 2 "unsupported architecture '$architecture': releases currently ship $($script:Target)"
    }

    $resolvedRoot = Resolve-Root $Root
    # Serialize repairs and removal with the native self-updater on existing installs.
    $bin = Join-Path $resolvedRoot 'bin'
    $lease = $null
    try {
        if (Test-Path -LiteralPath $bin -PathType Container) {
            try {
                $lease = [IO.FileStream]::new((Join-Path $bin $script:UpdateLock),
                    [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None,
                    4096, [IO.FileOptions]::DeleteOnClose)
            }
            catch {
                Fail 5 "cannot lock $bin for installation: $($_.Exception.Message)"
            }
            if (Test-Path -LiteralPath (Join-Path $bin '.dokan-self-update.json')) {
                Fail 5 "run 'dokan self-update --recover' in $bin before changing this installation"
            }
        }
        if ($Uninstall) {
            Invoke-Uninstall $resolvedRoot ([bool]$Force)
        }
        else {
            Invoke-Install $resolvedRoot $Version $Repository $BaseUrl ([bool]$Force) ([bool]$NoPath)
        }
    }
    finally {
        if ($null -ne $lease) { $lease.Dispose() }
    }
    if ($Uninstall -and $null -ne $lease -and @(Get-ChildItem -LiteralPath $bin -Force).Count -eq 0) {
        [IO.Directory]::Delete($bin)
    }
}
catch {
    $message = $_.Exception.Message
    [Console]::Error.WriteLine("error: $message")
    if ($script:AsScript) { exit $script:ExitCode }
    throw "error: $message"
}
