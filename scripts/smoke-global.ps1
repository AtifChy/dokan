# Run only in the disposable Windows smoke image. Never target a host installation.
$ErrorActionPreference = 'Stop'
if ($env:DOKAN_CONTAINER_SMOKE -ne '1' -or $PSScriptRoot -ne 'C:\smoke' -or
    $env:USERNAME -ne 'ContainerAdministrator' -or $env:DOKAN_GLOBAL_ROOT) {
    throw 'Run this test with docker compose run --rm --build global-smoke'
}
$globalRoot = Join-Path $env:ProgramData 'dokan'
$shims = Join-Path $globalRoot 'shims'
$originalPath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$redirected = [Console]::IsInputRedirected
Write-Host "Redirected input: $redirected"
if ((Test-Path $globalRoot) -or (Test-Path $env:DOKAN_ROOT)) {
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

# Interactive installs publish PATH. Redirected installs leave it unchanged.
function Test-GlobalCommand([string]$Name, [string]$Argument, [string]$Pattern) {
    $machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $exe = Join-Path $shims "$Name.exe"
    if ($redirected) {
        if ($machinePath -ne $originalPath) { throw 'Redirected install changed machine PATH' }
    } else {
        $env:Path = $machinePath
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

if ((Invoke-Dokan list) -ne 'No apps installed') { throw 'Expected empty inventory' }
$null = Invoke-Dokan bucket add main
if (Test-Path $globalRoot) { throw 'Bucket registration initialized the global store' }
$failed = @()
foreach ($app in '7zip', 'git', 'ripgrep') {
    try {
        $null = Invoke-Dokan install --global "main/$app"
        if (!(Get-Acl $globalRoot).AreAccessRulesProtected) { throw 'Unprotected global root' }
        if ((Invoke-Dokan list) -notmatch "(?im)^\|\s+$app\s+\|.*Global install") {
            throw "Missing global listing for $app"
        }
        $prefix = Invoke-Dokan prefix $app
        if (!$prefix.StartsWith("$globalRoot\apps\$app\", [StringComparison]::OrdinalIgnoreCase)) {
            throw "Unexpected prefix: $prefix"
        }
        if (Test-Path "$env:DOKAN_ROOT\apps\$app") { throw "Found local install of $app" }
        if ($app -in '7zip', 'git') {
            $reg = Join-Path $prefix 'install-context.reg'
            if (!(Select-String -LiteralPath $reg -Pattern 'HKEY_LOCAL_MACHINE' -Quiet)) {
                throw "Missing machine context menu data: $reg"
            }
        }
        switch ($app) {
            '7zip' { Test-GlobalCommand 7z i '7-Zip \d' }
            'git' {
                Test-GlobalCommand git --version 'git version \d'
                if (![Environment]::GetEnvironmentVariable('GIT_INSTALL_ROOT', 'Machine')) {
                    throw 'Missing machine GIT_INSTALL_ROOT'
                }
            }
            'ripgrep' { Test-GlobalCommand rg --version 'ripgrep \d' }
        }
        $null = Invoke-Dokan uninstall --global --purge $app
        if ((Invoke-Dokan list) -match "(?im)^\|\s+$app\s+\|") { throw "$app remained listed" }
        $alias = @{ '7zip' = '7z'; git = 'git'; ripgrep = 'rg' }[$app]
        if (Test-Path "$shims\$alias.exe") { throw "Shim remained for $app" }
        if ($app -eq 'git' -and [Environment]::GetEnvironmentVariable('GIT_INSTALL_ROOT', 'Machine')) {
            throw 'GIT_INSTALL_ROOT remained after removal'
        }
        Write-Host "PASS: $app"
    } catch {
        Write-Warning "${app}: $_"
        $failed += $app
    }
}
if ($failed.Count) { throw "Global smoke failures: $failed" }
if ((Invoke-Dokan list) -ne 'No apps installed') { throw 'Inventory was not cleared' }
