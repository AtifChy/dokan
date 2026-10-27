param([string]$Pairs)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/versions.ps1"
. "$PSScriptRoot/update.ps1"
function get_config { return $false }
$comparisons = @((Get-Content -Raw -LiteralPath $Pairs | ConvertFrom-Json) | ForEach-Object {
    [int](Compare-Version -ReferenceVersion $_[0] -DifferenceVersion $_[1])
})
$script:phases = [System.Collections.Generic.List[string]]::new()
function Select-CurrentVersion { return '1' }
function installed_manifest { return @{ version = '1' } }
function install_info { return @{ architecture = '64bit'; bucket = 'main' } }
function Format-ArchitectureString($value) { return $value }
function manifest { return @{ version = '2' } }
function test_running_process { return $false }
function Test-Aria2Enabled { return $false }
function url { return @() }
function versiondir { return $PSScriptRoot }
function persistdir { return $PSScriptRoot }
function Invoke-HookScript($HookType) {
    $script:phases.Add($HookType)
}
function Invoke-Installer { param($Path, $Manifest, $ProcessorArchitecture, [switch]$Global, [switch]$Uninstall)
    if ($Uninstall) { $script:phases.Add('uninstaller') }
    else { $script:phases.Add('installer') }
}
function rm_shims { $script:phases.Add('deactivate') }
function unlink_current { return $PSScriptRoot }
function uninstall_psmodule { }
function env_rm_path { }
function env_rm { }
function install_app {
    Invoke-HookScript 'pre_install'
    Invoke-Installer
    Invoke-HookScript 'post_install'
}
update 'app' $false $false $true $true
[Console]::WriteLine((@{ comparisons = $comparisons; phases = @($script:phases) } | ConvertTo-Json -Compress))
