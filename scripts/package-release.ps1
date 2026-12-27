[CmdletBinding()]
param([string]$Version)

# Assemble the release archive consumed by install.ps1 and its SHA256SUMS.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'

function Fail {
    param([string]$Message)
    [Console]::Error.WriteLine("error: $Message")
    exit 1
}

Push-Location $repo
try {
    if ([string]::IsNullOrWhiteSpace($Version)) {
        $tag = $env:GITHUB_REF_NAME
        if ([string]::IsNullOrWhiteSpace($tag)) {
            $tag = (& git describe --tags --exact-match 2>$null)
        }
        if ([string]::IsNullOrWhiteSpace($tag)) {
            Fail 'no release tag was supplied'
        }
        $Version = $tag.TrimStart('v', 'V')
    }
    . "$PSScriptRoot/release-files.ps1"
    if (!(Test-ReleaseVersion $Version)) {
        Fail "version '$Version' must look like X.Y.Z or X.Y.Z-rcN"
    }

    $name = "dokan-$Version-$target"
    $content = Join-Path $repo "dist/$name"
    $archive = Join-Path $repo "dist/$name.zip"
    $sums = Join-Path $repo 'dist/SHA256SUMS'
    if (Test-Path -LiteralPath $content) {
        Remove-Item -LiteralPath $content -Recurse -Force
    }
    New-Item -ItemType Directory -Path $content -Force | Out-Null

    $files = @{
        'target/release/dokan.exe'      = 'dokan.exe'
        'target/release/dokan-shim.exe' = 'dokan-shim.exe'
        'LICENSE'                       = 'LICENSE'
        'README.md'                     = 'README.md'
    }
    foreach ($source in $files.Keys) {
        $path = Join-Path $repo $source
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            Fail "missing release input: $source"
        }
        $size = (Get-Item -LiteralPath $path).Length
        if ($size -eq 0) {
            Fail "empty release input: $source"
        }
        if ($files[$source] -eq 'dokan-shim.exe' -and $size -gt 25KB) {
            Fail "shim launcher exceeds its 25 KiB size budget: $size bytes"
        }
        Copy-Item -LiteralPath $path -Destination (Join-Path $content $files[$source])
    }

    $build = [ordered]@{
        version  = $Version
        tag      = "v$Version"
        target   = $target
        commit   = [string]$env:GITHUB_SHA
        built_at = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    }
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [IO.File]::WriteAllText((Join-Path $content 'build.json'), ($build | ConvertTo-Json), $encoding)

    if (Test-Path -LiteralPath $archive) {
        Remove-Item -LiteralPath $archive -Force
    }
    Compress-Archive -Path (Join-Path $content '*') -DestinationPath $archive

    $hash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText($sums, "$hash  $name.zip`n", $encoding)

    [Console]::Out.WriteLine("Packaged dist/$name.zip")
}
finally {
    Pop-Location
}
