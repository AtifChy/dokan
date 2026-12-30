[CmdletBinding()]
param([switch]$DryRun)

# Publish only the archive built from this merged PR. A retry may resume a draft.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $version = (Get-Content .release-please-manifest.json -Raw | ConvertFrom-Json).'.'
    . "$PSScriptRoot/release-files.ps1"
    $tag = "v$version"
    $sha = git rev-parse HEAD
    if ($sha -ne $env:GITHUB_SHA) { throw 'Release checkout does not match the workflow commit' }
    $base = if ($env:RELEASE_BASE) { $env:RELEASE_BASE } else { 'HEAD^' }
    $previous = (git show "${base}:.release-please-manifest.json" | ConvertFrom-Json).'.'
    Assert-ReleaseTransition $previous $version

    $name = "dokan-$version-x86_64-pc-windows-msvc.zip"
    $archive = Join-Path $PWD "dist/$name"
    $sums = Join-Path $PWD 'dist/SHA256SUMS'
    $digest = (Get-FileHash $archive -Algorithm SHA256).Hash
    if ((Get-Content $sums -Raw).Trim() -ne "$digest  $name") { throw 'Archive checksum mismatch' }
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $reader = [IO.StreamReader]::new($zip.GetEntry('build.json').Open())
        try { $build = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
        if ($build.version -ne $version -or $build.tag -ne $tag -or $build.commit -ne $sha) {
            throw 'Archive metadata does not match the release commit'
        }
    } finally { $zip.Dispose() }

    $sections = (Get-Content CHANGELOG.md -Raw).Replace("`r`n", "`n") -split '(?m)^## v'
    if ($sections.Count -lt 2 -or !$sections[1].StartsWith("$version`n")) {
        throw "Missing notes for $tag"
    }
    $notes = $sections[1].Substring($version.Length).Trim()
    if (!$notes) { throw 'Empty release notes' }
    $notes += @'


## Install

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/AtifChy/dokan/TAG/install.ps1))) -Version VERSION
```
'@.Replace('TAG', $tag).Replace('VERSION', $version)
    $notesPath = Join-Path $PWD 'dist/release-notes.md'
    [IO.File]::WriteAllText($notesPath, $notes)
    if ($DryRun) {
        Write-Host "Verified $tag at $sha. Draft notes: $notesPath"
        return
    }
    if (!$env:GH_TOKEN) { throw 'GH_TOKEN is required to publish' }
    if (!(git tag --list $tag)) {
        git tag -a $tag $sha -m "dokan $version"
    }
    ./scripts/verify-release-version.ps1 -Tag $tag
    git push origin "refs/tags/$tag"

    $existing = $null
    $PSNativeCommandUseErrorActionPreference = $false
    $lookup = gh release view $tag --json isDraft 2>&1
    $lookupCode = $LASTEXITCODE
    $PSNativeCommandUseErrorActionPreference = $true
    if ($lookupCode -eq 0) {
        $existing = $lookup | ConvertFrom-Json
    } elseif (($lookup -join "`n") -notmatch 'release not found') {
        throw "Failed to inspect release $tag`: $($lookup -join "`n")"
    }
    if ($existing -and !$existing.isDraft) {
        Write-Host "$tag is already published"
        return
    }
    if ($existing) {
        gh release edit $tag --notes-file $notesPath
        gh release upload $tag $archive $sums --clobber
    } else {
        gh release create $tag --verify-tag --draft --title "dokan $version" --notes-file $notesPath $archive $sums
    }
    $flags = @()
    if ($version.Contains('-rc')) { $flags = @('--prerelease', '--latest=false') }
    gh release edit $tag --verify-tag --draft=false @flags
} finally {
    Pop-Location
}
