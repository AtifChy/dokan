# Reject incomplete release PRs before they can pass the required checks.
param([string]$Base)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$version = (Get-Content .release-please-manifest.json -Raw | ConvertFrom-Json).'.'
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Invalid Release Please manifest version' }
$metadata = cargo +1.93.0 metadata --no-deps --format-version 1 --locked | ConvertFrom-Json
foreach ($package in $metadata.packages) {
    if ($package.version -ne $version) { throw "Expected $($package.name) version $version" }
}
$heading = Get-Content CHANGELOG.md | Where-Object { $_ -like '## v*' } | Select-Object -First 1
if ($heading -ne "## v$version") { throw "Changelog must start with v$version" }
foreach ($example in @(
    @{ File = 'README.md'; Text = "-Version $version" },
    @{ File = 'install.ps1'; Text = "Release version such as $version" }
)) {
    if (!(Select-String -LiteralPath $example.File -SimpleMatch $example.Text -Quiet)) {
        throw "Update the version example in $($example.File)"
    }
}

if (!$Base) { return }

# Only generated version changes may reuse the base commit's tested binaries.
. "$PSScriptRoot/release-files.ps1"
$changes = @(git diff --name-only --no-renames $Base HEAD)
$delta = Compare-Object $ReleaseFiles $changes -CaseSensitive
if ($delta) { throw "Unexpected or missing release files: $($delta.InputObject)" }

# Check the full file contents so changed dependencies or installer logic cannot slip through.
$previous = (git show "${Base}:.release-please-manifest.json" | ConvertFrom-Json).'.'
foreach ($edit in Get-VersionEdits $Base $previous $version) {
    $actual = (git show "HEAD:$($edit.File)") -join "`n"
    if ($actual -cne $edit.Text) { throw "Expected only generated version changes in $($edit.File)" }
}
