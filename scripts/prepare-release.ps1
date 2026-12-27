[CmdletBinding()]
param([Parameter(Mandatory)][string]$Base)

# Rebuild the release PR from its base so repeated runs never duplicate notes.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/release-files.ps1"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $baseSha = git rev-parse --verify --end-of-options "$Base^{commit}"
    $previous = (git show "${baseSha}:.release-please-manifest.json" | ConvertFrom-Json).'.'
    $version = (Get-Content .release-please-manifest.json -Raw | ConvertFrom-Json).'.'
    $edits = Get-VersionEdits $baseSha $previous $version
    $changed = git diff --name-only $baseSha -- $edits.File
    foreach ($edit in $edits) {
        if ($edit.File -in $changed -and ((Get-Content $edit.File) -join "`n") -cne $edit.Text) {
            throw "Unexpected changes in $($edit.File)"
        }
    }
    git merge-base --is-ancestor "v$previous" $baseSha
    $body = (git-cliff --config cliff.toml --strip all "v$previous..$baseSha" | Out-String).Trim()
    if (!$body) { throw 'No user-facing changes found since the previous release' }
    $history = (git show "${baseSha}:CHANGELOG.md" | Out-String).Trim()
    if (!$history.StartsWith("# Changelog")) { throw 'Missing changelog header' }
    $older = $history.Substring('# Changelog'.Length).Trim()
    $text = "# Changelog`n`n## v$version`n`n$body`n`n$older`n"
    foreach ($edit in $edits) {
        [IO.File]::WriteAllText((Join-Path $PWD $edit.File), "$($edit.Text)`n")
    }
    [IO.File]::WriteAllText((Join-Path $PWD 'CHANGELOG.md'), $text.Replace("`r`n", "`n"))
    cargo metadata --format-version 1 --locked | Out-Null
} finally {
    Pop-Location
}
