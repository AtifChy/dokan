param([string] $InputRoot)
$ErrorActionPreference = 'Continue'
$utf8 = New-Object Text.UTF8Encoding($false, $true)
[Console]::OutputEncoding = $utf8
. (Join-Path $PSScriptRoot 'reference.ps1')
$context = [IO.File]::ReadAllText((Join-Path $InputRoot 'context.json'), $utf8) | ConvertFrom-Json
$source = [IO.File]::ReadAllText((Join-Path $InputRoot 'source.json'), $utf8) | ConvertFrom-Json
$phases = [IO.File]::ReadAllText((Join-Path $InputRoot 'phases.json'), $utf8) | ConvertFrom-Json

# Reproduce the operation scope around the pinned upstream hook function.
function Invoke-ReferenceOperation($Context, $Source, $Phases) {
    $app = $Context.app
    $version = $Source.version
    $architecture = $Context.architecture
    $global = [bool] $Context.global
    $cmd = $Context.cmd
    $manifest = $Source
    $dir = $Context.dir
    $original_dir = $Context.original_dir
    $persist_dir = $Context.persist_dir
    $appDir = $Context.app_dir
    $bucket = $Context.bucket
    $url = $Context.url
    $fname = $Context.filenames
    $install = $Context.install_info
    $scoopdir = $Context.scoop_dir
    $globaldir = $Context.global_dir
    $cachedir = $Context.cache_dir
    $bucketsdir = Join-Path $scoopdir 'buckets'
    $configFile = $Context.config_file
    $scoopConfig = $Context.config
    $snapshots = @()
    foreach ($phase in $Phases) {
        $dir = $phase.context.dir
        foreach ($property in $phase.context.environment.PSObject.Properties) {
            [Environment]::SetEnvironmentVariable($property.Name, $property.Value, 'Process')
        }
        if ($phase.name -in @('installer', 'uninstaller')) {
            Invoke-Installer -Path $dir -Name $fname -Manifest $manifest -ProcessorArchitecture $architecture -AppName $app -Global:$global -Uninstall:($phase.name -eq 'uninstaller')
        } else {
            Invoke-HookScript -HookType $phase.name -Manifest $manifest -ProcessorArchitecture $architecture
        }
        $snapshots += ConvertTo-Json -InputObject $manifest -Depth 100 -Compress
    }
    [IO.File]::WriteAllText((Join-Path $InputRoot 'snapshots.json'), (ConvertTo-Json -InputObject $snapshots -Depth 100 -Compress), $utf8)
}
Invoke-ReferenceOperation $context $source $phases
