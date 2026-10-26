# Scoop-compatible helpers, adapted from Scoop e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f.
# Distributed under the MIT option of the accompanying SCOOP-LICENSE.
$script:DokanShowHookStatus = $true

function arch_specific($prop, $manifest, $architecture) {
    if ($manifest.architecture) {
        $val = $manifest.architecture.$architecture.$prop
        if ($val) { return $val }
    }
    if ($manifest.$prop) { return $manifest.$prop }
}

function Invoke-HookScript {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [ValidateSet('installer', 'pre_install', 'post_install', 'uninstaller', 'pre_uninstall', 'post_uninstall')]
        [String] $HookType,
        [Parameter(Mandatory = $true)]
        [ValidateNotNullOrEmpty()]
        [PSCustomObject] $Manifest,
        [Parameter(Mandatory = $true)]
        [Alias('Arch', 'Architecture')]
        [ValidateSet('32bit', '64bit', 'arm64')]
        [string] $ProcessorArchitecture
    )
    $script = arch_specific $HookType $Manifest $ProcessorArchitecture
    if ($HookType -in @('installer', 'uninstaller')) {
        $script = $script.script
    }
    if ($script) {
        $DokanHasStatus = $null -ne (Get-Command Write-DokanHookStatus -ErrorAction SilentlyContinue)
        if ($DokanHasStatus) { Write-DokanHookStatus $true }
        if ($script:DokanShowHookStatus) { Write-Host "Running $HookType script... " -NoNewline }
        Invoke-Command ([scriptblock]::Create($script -join "`r`n"))
        if ($script:DokanShowHookStatus) { Write-Host 'Done.' -ForegroundColor Green }
        if ($DokanHasStatus) { Write-DokanHookStatus $false }
    }
}

# Match the upstream installer scope for script-only recipes. Native installer
# files need the lifecycle driver and must never be silently skipped here.
function Invoke-Installer {
    [CmdletBinding()]
    param(
        [string] $Path,
        [string[]] $Name,
        [psobject] $Manifest,
        [Alias('Arch', 'Architecture')]
        [ValidateSet('32bit', '64bit', 'arm64')]
        [string] $ProcessorArchitecture,
        [string] $AppName,
        [switch] $Global,
        [switch] $Uninstall
    )
    $type = if ($Uninstall) { 'uninstaller' } else { 'installer' }
    $installer = arch_specific $type $Manifest $ProcessorArchitecture
    if ($installer.file -or $installer.args) {
        throw 'Native installer files and arguments are not implemented'
    }
    Invoke-HookScript -HookType $type -Manifest $Manifest -ProcessorArchitecture $ProcessorArchitecture
}

function get_config($name, $default) {
    $name = $name.ToLowerInvariant()
    if ($null -eq $scoopConfig.$name -and $null -ne $default) { return $default }
    return $scoopConfig.$name
}
function coalesce($a, $b) {
    if ($a) { return $a }
    $b
}
# Preserve Scoop host output and redirection. Pipe events supply Rust metadata.
function abort($msg, [int] $exit_code = 1) {
    Write-DokanMessage 'error' "$msg"
    Write-Host $msg -ForegroundColor Red
    exit $exit_code
}
function error($msg) {
    Write-DokanMessage 'error' "$msg"
    Write-Host "ERROR $msg" -ForegroundColor DarkRed
}
function warn($msg) {
    Write-DokanMessage 'warn' "$msg"
    Write-Host "WARN  $msg" -ForegroundColor DarkYellow
}
function info($msg) {
    Write-DokanMessage 'info' "$msg"
    Write-Host "INFO  $msg" -ForegroundColor DarkGray
}
function success($msg) {
    Write-DokanMessage 'success' "$msg"
    Write-Host $msg -ForegroundColor DarkGreen
}
function basedir($global) {
    if ($global) { return $globaldir }
    $scoopdir
}
function appsdir($global) { "$(basedir $global)\apps" }
function shimdir($global) { "$(basedir $global)\shims" }
function modulesdir($global) { "$(basedir $global)\modules" }
function appdir($app, $global) { "$(appsdir $global)\$app" }
function versiondir($app, $version, $global) { "$(appdir $app $global)\$version" }
function persistdir($app, $global) { "$(basedir $global)\persist\$app" }
