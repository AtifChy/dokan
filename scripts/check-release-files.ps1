# Reject incomplete release PRs before they can pass the required checks.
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
