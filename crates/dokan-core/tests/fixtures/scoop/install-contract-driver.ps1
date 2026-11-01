param([string] $Root)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'reference.ps1')
. (Join-Path $PSScriptRoot 'install-reference.ps1')
$script:events = @()
$script:wrappers = @()
$globaldir = $Root
$scoopdir = $Root
$scoopConfig = @{}
function url($manifest, $architecture) { $manifest.url }
function extract_dir($manifest, $architecture) { $manifest.extract_dir }
function extract_to($manifest, $architecture) { $manifest.extract_to }
function url_remote_filename($url) { Split-Path $url -Leaf }
function Test-HelperInstalled { $false }
function Test-CommandAvailable { $false }
function Test-7zipRequirement($Uri) { $Uri -match '\.(7z|tar|gz)$' }
function Save-Extraction($kind, $path, $destination, $wrapper) {
    $script:events += @{ kind = $kind; file = Split-Path $path -Leaf; to = Split-Path $destination -Leaf; wrapper = $wrapper }
}
function Expand-ZipArchive($Path, $DestinationPath, $ExtractDir, [switch] $Removal) { Save-Extraction 'zip' $Path $DestinationPath $ExtractDir }
function Expand-7zipArchive($Path, $DestinationPath, $ExtractDir, [switch] $Removal) { Save-Extraction '7z' $Path $DestinationPath $ExtractDir }
function Expand-MsiArchive($Path, $DestinationPath, $ExtractDir, [switch] $Removal) { Save-Extraction 'msi' $Path $DestinationPath $ExtractDir }
function Expand-InnoArchive($Path, $DestinationPath, $ExtractDir, [switch] $Removal) { Save-Extraction 'inno' $Path $DestinationPath $ExtractDir }
$manifest = [pscustomobject]@{
    url = @('https://example.test/plain.txt', 'https://example.test/a.zip', 'https://example.test/b.7z', 'https://example.test/c.msi', 'https://example.test/d.exe')
    extract_dir = @('', 'wrapped', '', '{app}')
    extract_to = @('zip-out', '7z-out', 'msi-out', 'inno-out')
    innosetup = $true
}
Invoke-Extraction -Path $Root -Name @('plain.txt', 'a.zip', 'b.7z', 'c.msi', 'd.exe') -Manifest $manifest -ProcessorArchitecture '64bit'
$extraction = $script:events
$script:events = @()
function is_in_dir($parent, $path) { [IO.Path]::GetFullPath($path).StartsWith([IO.Path]::GetFullPath($parent) + '\', [StringComparison]::OrdinalIgnoreCase) }
function Invoke-ExternalCommand($Path, $ArgumentList, $Activity) { $script:events += @{ kind = 'file'; args = @($ArgumentList) }; $true }
[IO.File]::WriteAllText((Join-Path $Root 'setup.exe'), 'inert fixture')
$manifest = [pscustomobject]@{ version = 'opaque-version'; installer = @{ args = @('/D=$dir', '$version', '$global'); keep = $true; script = '$script:events += @{ kind = "script" }' } }
Invoke-Installer -Path $Root -Name @('setup.exe') -Manifest $manifest -ProcessorArchitecture '64bit' -AppName 'fixture' -Global
$installation = $script:events
function Get-Dependency { process { "dependency-of-$_"; $_ } }
$modes = @()
foreach ($independent in @($false, $true)) {
    $apps = @('requested')
    $architecture = '64bit'
    . (Join-Path $PSScriptRoot 'independent.ps1')
    $modes += ,@($apps)
}
function ensure($path) { New-Item -ItemType Directory -Force $path | Out-Null; $path }
function Add-Path($Path, [switch] $Global) {}
function warn_on_overwrite($shim, $path) {}
function fname($path) { Split-Path $path -Leaf }
function strip_ext($name) { $name -replace '\.[^.]*$', '' }
function Out-UTF8File {
    param([Parameter(Position = 0)] $FilePath, [Parameter(ValueFromPipeline = $true)] $InputObject, [switch] $NoNewLine, [switch] $Append)
    process { $script:wrappers += @{ name = Split-Path $FilePath -Leaf; text = [string]$InputObject } }
}
foreach ($extension in @('cmd', 'ps1')) {
    $path = Join-Path $Root "target.$extension"
    [IO.File]::WriteAllText($path, '')
    shim $path $false "alias-$extension" '--fixed'
}
@{ extraction = $extraction; installation = $installation; modes = $modes; wrappers = $script:wrappers } | ConvertTo-Json -Depth 12 -Compress
