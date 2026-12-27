[CmdletBinding()]
param([Parameter(Mandatory)][string]$Base)

# Rebuild the release PR from its base so repeated runs never duplicate notes.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $baseSha = git rev-parse --verify --end-of-options "$Base^{commit}"
    $previous = (git show "${baseSha}:.release-please-manifest.json" | ConvertFrom-Json).'.'
    $version = (Get-Content .release-please-manifest.json -Raw | ConvertFrom-Json).'.'
    if ($previous -notmatch '^\d+\.\d+\.\d+$' -or $version -notmatch '^\d+\.\d+\.\d+$' -or
        [version]$version -le [version]$previous) {
        throw "Invalid release transition: $previous to $version"
    }
    git merge-base --is-ancestor "v$previous" $baseSha
    $body = (git-cliff --config cliff.toml --strip all "v$previous..$baseSha" | Out-String).Trim()
    if (!$body) { throw 'No user-facing changes found since the previous release' }
    $history = (git show "${baseSha}:CHANGELOG.md" | Out-String).Trim()
    if (!$history.StartsWith("# Changelog")) { throw 'Missing changelog header' }
    $older = $history.Substring('# Changelog'.Length).Trim()
    $text = "# Changelog`n`n## v$version`n`n$body`n`n$older`n"
    ./scripts/bump-version.ps1 -Version $version -Force
    [IO.File]::WriteAllText((Join-Path $PWD 'CHANGELOG.md'), $text.Replace("`r`n", "`n"))
    cargo metadata --no-deps --format-version 1 --locked | Out-Null
} finally {
    Pop-Location
}
