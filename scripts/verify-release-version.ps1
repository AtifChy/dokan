[CmdletBinding()]
param([string]$Tag)

# Verify that the annotated release tag, workspace version, and git state agree.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

function Fail {
    param([string]$Message)
    [Console]::Error.WriteLine("error: $Message")
    exit 1
}

Push-Location $repo
try {
    if ([string]::IsNullOrWhiteSpace($Tag)) {
        $Tag = $env:GITHUB_REF_NAME
    }
    if ([string]::IsNullOrWhiteSpace($Tag)) {
        $Tag = (& git describe --tags --exact-match 2>$null)
    }
    if ([string]::IsNullOrWhiteSpace($Tag)) {
        Fail 'no release tag was supplied and HEAD is not tagged'
    }
    . "$PSScriptRoot/release-files.ps1"
    if (!$Tag.StartsWith('v') -or !(Test-ReleaseVersion $Tag.Substring(1))) {
        Fail "tag '$Tag' must look like vX.Y.Z or vX.Y.Z-rcN"
    }
    $version = $Tag.Substring(1)

    $ref = "refs/tags/$Tag"
    $kind = (& git cat-file -t $ref 2>$null)
    if ($kind -ne 'tag') {
        Fail "tag '$Tag' must be annotated"
    }
    if ((git rev-parse "$ref^{commit}") -ne (git rev-parse HEAD)) {
        Fail "tag '$Tag' does not point at the checked out commit"
    }

    $dirty = (& git status --porcelain)
    if (-not [string]::IsNullOrWhiteSpace(($dirty -join ''))) {
        Fail 'the working tree is not clean'
    }

    $metadata = (& cargo metadata --locked --no-deps --format-version 1) | ConvertFrom-Json
    $workspace = @($metadata.packages | Where-Object { $_.name -eq 'dokan-cli' })
    if ($workspace.Count -ne 1) {
        Fail 'could not read the dokan-cli workspace package'
    }
    if ([string]$workspace[0].version -ne $version) {
        Fail "tag $Tag does not match workspace version $($workspace[0].version)"
    }

    [Console]::Out.WriteLine("Releasing dokan $version from $Tag")
}
finally {
    Pop-Location
}
