# Run only in the disposable Windows smoke image. Never target a host installation.
param([switch]$Machine)
$ErrorActionPreference = 'Stop'
$expectedUser = if ($Machine) { 'ContainerAdministrator' } else { 'ContainerUser' }
if ($env:DOKAN_CONTAINER_SMOKE -ne '1' -or $PSScriptRoot -ne 'C:\smoke' -or
    $env:USERNAME -ne $expectedUser -or $env:DOKAN_GLOBAL_ROOT -or $env:DOKAN_ROOT) {
    throw 'Run this test through the local-smoke or global-smoke Compose service'
}
$globalRoot = Join-Path $env:ProgramData 'dokan'
$userRoot = Join-Path $env:LOCALAPPDATA 'dokan'
$root = if ($Machine) { $globalRoot } else { $userRoot }
$scope = if ($Machine) { 'Machine' } else { 'User' }
$flags = @()
if ($Machine) { $flags += '--global' }
$shims = Join-Path $root 'shims'
$dokanPathVar = if ($Machine) { 'DOKAN_GLOBAL_PATH' } else { 'DOKAN_PATH' }
$originalPath = [Environment]::GetEnvironmentVariable('Path', $scope)
$originalDokanPath = [Environment]::GetEnvironmentVariable($dokanPathVar, $scope)
$programs = if ($Machine) { $env:ProgramData } else { $env:APPDATA }
$shortcut = Join-Path $programs 'Microsoft\Windows\Start Menu\Programs\dokan Apps\Notepad++.lnk'
$redirected = [Console]::IsInputRedirected
Write-Host "Scope: $scope, account: $env:USERNAME, redirected input: $redirected"
if ((Test-Path $globalRoot) -or (Test-Path $userRoot)) {
    throw 'Expected fresh user and global roots'
}

# Check every command exit code, including failures inside package hooks.
function Invoke-Dokan {
    Write-Host "> dokan $args"
    $output = & C:\smoke\dokan.exe @args
    $code = $LASTEXITCODE
    $output | Out-Host
    if ($code -ne 0) { throw "dokan $args failed with exit code $code" }
    return ($output -join "`n")
}

# Interactive installs publish PATH via DOKAN_PATH / DOKAN_GLOBAL_PATH. Redirected installs leave them unchanged.
function Test-PackageCommand([string]$Name, [string]$Argument, [string]$Pattern) {
    $savedPath = [Environment]::GetEnvironmentVariable('Path', $scope)
    $savedDokanPath = [Environment]::GetEnvironmentVariable($dokanPathVar, $scope)
    $exe = Join-Path $shims "$Name.exe"
    if ($redirected) {
        if ($savedPath -ne $originalPath -or $savedDokanPath -ne $originalDokanPath) {
            throw "Redirected install changed $scope PATH or $dokanPathVar"
        }
    } else {
        $env:DOKAN_GLOBAL_PATH = [Environment]::GetEnvironmentVariable('DOKAN_GLOBAL_PATH', 'Machine')
        $env:DOKAN_PATH = [Environment]::GetEnvironmentVariable('DOKAN_PATH', 'User')
        $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' +
            [Environment]::GetEnvironmentVariable('Path', 'User')
        if ((Get-Command "$Name.exe" -CommandType Application).Source -ne $exe) {
            throw "Unexpected command for $Name"
        }
    }
    $text = & $exe $Argument
    if ($LASTEXITCODE -ne 0 -or ($text -join "`n") -notmatch $Pattern) {
        throw "$Name failed its version check"
    }
    $text | Select-String $Pattern | Select-Object -First 1 | Out-Host
}

# Check GUI integration and bounded startup without relying on a visible desktop.
function Test-Editor([string]$Prefix) {
    if (!(Test-Path -LiteralPath $shortcut -PathType Leaf)) { throw "Missing shortcut: $shortcut" }
    $target = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath
    if ($target -ne "$Prefix\notepad++.exe") { throw "Unexpected shortcut target: $target" }
    $editor = Start-Process -FilePath $target -ArgumentList '-multiInst -nosession -noPlugin' -PassThru
    try {
        if ($editor.WaitForExit(3000)) { throw "Editor exited early: $($editor.ExitCode)" }
        if ($editor.ProcessName -ne 'notepad++') { throw 'Unexpected GUI process' }
        Write-Host "Editor process running: $($editor.Id)"
    } finally {
        if (!$editor.HasExited) {
            $editor.Kill()
            if (!$editor.WaitForExit(5000)) { throw 'Could not stop editor' }
        }
        $editor.Dispose()
    }
}

if ((Invoke-Dokan list) -ne 'No apps installed') { throw 'Expected empty inventory' }
$null = Invoke-Dokan bucket add main
if (Test-Path $globalRoot) { throw 'Bucket registration initialized the global store' }
$apps = @(
    @{ Name = '7zip'; Bucket = 'main'; Alias = '7z' }
    @{ Name = 'git'; Bucket = 'main'; Alias = 'git' }
    @{ Name = 'ripgrep'; Bucket = 'main'; Alias = 'rg' }
    @{ Name = 'notepadplusplus'; Bucket = 'extras'; Alias = 'notepad++' }
)
$addedBuckets = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
$null = $addedBuckets.Add('main')
$failed = @()
foreach ($spec in $apps) {
    $app = $spec.Name
    $bucket = $spec.Bucket
    $alias = $spec.Alias
    try {
        if ($addedBuckets.Add($bucket)) {
            $null = Invoke-Dokan bucket add $bucket
        }
        $null = Invoke-Dokan install @flags "$bucket/$app"
        if ($Machine -and !(Get-Acl $globalRoot).AreAccessRulesProtected) { throw 'Unprotected global root' }
        $listed = Invoke-Dokan list
        if ($listed -notmatch "(?im)^\|\s+$app\s+\|" -or
            ($listed -match "(?im)^\|\s+$app\s+\|.*Global install") -ne $Machine.IsPresent) {
            throw "Wrong $scope listing for $app"
        }
        $prefix = Invoke-Dokan prefix $app
        if (!$prefix.StartsWith("$root\apps\$app\", [StringComparison]::OrdinalIgnoreCase)) {
            throw "Unexpected prefix: $prefix"
        }
        if ($Machine -and (Test-Path "$userRoot\apps")) { throw 'Unexpected user install' }
        if (!$Machine -and (Test-Path $globalRoot)) { throw 'Unexpected machine install' }
        if ($app -in '7zip', 'git', 'notepadplusplus') {
            $reg = Join-Path $prefix 'install-context.reg'
            $hive = if ($Machine) { 'HKEY_LOCAL_MACHINE' } else { 'HKEY_CURRENT_USER' }
            if (!(Select-String -LiteralPath $reg -Pattern $hive -Quiet)) {
                throw "Missing $scope context menu data: $reg"
            }
        }
        switch ($app) {
            '7zip' { Test-PackageCommand 7z i '7-Zip \d' }
            'git' {
                Test-PackageCommand git --version 'git version \d'
                if (![Environment]::GetEnvironmentVariable('GIT_INSTALL_ROOT', $scope)) {
                    throw "Missing $scope GIT_INSTALL_ROOT"
                }
            }
            'ripgrep' { Test-PackageCommand rg --version 'ripgrep \d' }
            'notepadplusplus' { Test-Editor $prefix }
        }
        $null = Invoke-Dokan uninstall @flags --purge $app
        if ((Invoke-Dokan list) -match "(?im)^\|\s+$app\s+\|") { throw "$app remained listed" }
        if (Test-Path "$shims\$alias.exe") { throw "Shim remained for $app" }
        if ($app -eq 'notepadplusplus' -and (Test-Path $shortcut)) { throw 'Shortcut remained after removal' }
        if ($app -eq 'git' -and [Environment]::GetEnvironmentVariable('GIT_INSTALL_ROOT', $scope)) {
            throw 'GIT_INSTALL_ROOT remained after removal'
        }
        Write-Host "PASS: $app"
    } catch {
        Write-Warning "${app}: $_"
        $failed += $app
    }
}
if ($failed.Count) { throw "$scope smoke failures: $failed" }
if ((Invoke-Dokan list) -ne 'No apps installed') { throw 'Inventory was not cleared' }
