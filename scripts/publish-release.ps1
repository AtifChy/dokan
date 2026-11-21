[CmdletBinding()]
param([string]$Version)

# Publish the packaged assets and notes generated from Conventional Commits.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

function Fail {
    param([string]$Message)
    [Console]::Error.WriteLine("error: $Message")
    exit 1
}

Push-Location $repo
try {
    $tag = $env:GITHUB_REF_NAME
    if ([string]::IsNullOrWhiteSpace($tag)) {
        $tag = (& git describe --tags --exact-match 2>$null)
    }
    if ([string]::IsNullOrWhiteSpace($tag)) {
        Fail 'no release tag was supplied'
    }
    if ([string]::IsNullOrWhiteSpace($Version)) {
        $Version = $tag.TrimStart('v', 'V')
    }
    if ([string]::IsNullOrWhiteSpace($env:GH_TOKEN)) {
        Fail 'GH_TOKEN is required to publish a release'
    }

    $archive = Join-Path $repo "dist/dokan-$Version-x86_64-pc-windows-msvc.zip"
    $sums = Join-Path $repo 'dist/SHA256SUMS'
    foreach ($asset in @($archive, $sums)) {
        if (-not (Test-Path -LiteralPath $asset -PathType Leaf)) {
            Fail "missing release asset: $asset"
        }
    }

    $previous = (& git describe --tags --abbrev=0 "$tag^" 2>$null)
    if ([string]::IsNullOrWhiteSpace($previous)) {
        $range = $tag
    }
    else {
        $range = "$previous..$tag"
    }
    $subjects = @(& git log $range --no-merges --pretty=format:'%s')

    $added = @()
    $fixed = @()
    $performance = @()
    $other = @()
    foreach ($subject in $subjects) {
        if ([string]::IsNullOrWhiteSpace($subject)) { continue }
        if ($subject -match '^(?<type>[A-Za-z]+)(\([^)]*\))?!?:\s*(?<text>.+)$') {
            $text = $matches['text']
            switch ($matches['type'].ToLowerInvariant()) {
                'feat' { $added += $text }
                'fix' { $fixed += $text }
                'perf' { $performance += $text }
                'chore' { }
                'ci' { }
                'test' { }
                'style' { }
                'build' { }
                default { $other += $text }
            }
        }
        else {
            $other += $subject
        }
    }

    $notes = New-Object System.Collections.Generic.List[string]
    $notes.Add("dokan $Version")
    $notes.Add('')
    $notes.Add('## Install')
    $notes.Add('')
    $notes.Add('```powershell')
    $notes.Add('irm https://raw.githubusercontent.com/AtifChy/dokan/main/install.ps1 | iex')
    $notes.Add('```')
    $notes.Add('')
    $notes.Add('Or pin this version with the release asset:')
    $notes.Add('')
    $notes.Add('```powershell')
    $notes.Add(".\install.ps1 -Version $Version")
    $notes.Add('```')
    $notes.Add('')
    $anySection = $false
    foreach ($section in @(
        @{ Title = 'Added'; Items = $added },
        @{ Title = 'Fixed'; Items = $fixed },
        @{ Title = 'Performance'; Items = $performance },
        @{ Title = 'Other changes'; Items = $other }
    )) {
        if ($section.Items.Count -eq 0) { continue }
        $anySection = $true
        $notes.Add("## $($section.Title)")
        $notes.Add('')
        foreach ($item in $section.Items) {
            $notes.Add("- $item")
        }
        $notes.Add('')
    }
    if (-not $anySection) {
        $notes.Add('No user-facing changes.')
        $notes.Add('')
    }

    $notesPath = Join-Path $repo 'dist/release-notes.md'
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [IO.File]::WriteAllText($notesPath, (($notes -join "`n") + "`n"), $encoding)

    $arguments = @(
        'release', 'create', $tag,
        '--title', "dokan $Version",
        '--notes-file', $notesPath,
        '--verify-tag',
        $archive,
        $sums,
        (Join-Path $repo 'install.ps1')
    )
    & gh @arguments
    if ($LASTEXITCODE -ne 0) {
        Fail "gh release create failed with exit code $LASTEXITCODE"
    }
    [Console]::Out.WriteLine("Published dokan $Version")
}
finally {
    Pop-Location
}
