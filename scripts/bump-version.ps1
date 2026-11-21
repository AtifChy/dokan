[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Version,
    [switch]$Force
)

# Bump the workspace version, refresh Cargo.lock and update version examples.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$encoding = New-Object System.Text.UTF8Encoding($false)

function Fail {
    param([string]$Message)
    [Console]::Error.WriteLine("error: $Message")
    exit 1
}

function Compare-Version {
    param([string]$Left, [string]$Right)
    $leftParts = $Left.Split('.') | ForEach-Object { [long]$_ }
    $rightParts = $Right.Split('.') | ForEach-Object { [long]$_ }
    for ($index = 0; $index -lt 3; $index++) {
        if ($leftParts[$index] -lt $rightParts[$index]) { return -1 }
        if ($leftParts[$index] -gt $rightParts[$index]) { return 1 }
    }
    return 0
}

Push-Location $repo
try {
    if ($Version -notmatch '^\d+\.\d+\.\d+$') {
        Fail "version '$Version' must look like X.Y.Z"
    }

    $tracked = (& git status --porcelain --untracked-files=no)
    if (-not [string]::IsNullOrWhiteSpace(($tracked -join '')) -and -not $Force) {
        Fail 'the working tree has tracked changes. Commit or stash them, or pass -Force.'
    }

    $manifest = Join-Path $repo 'Cargo.toml'
    $original = [IO.File]::ReadAllText($manifest)
    $header = $original.IndexOf('[workspace.package]', [StringComparison]::Ordinal)
    if ($header -lt 0) {
        Fail 'could not find [workspace.package] in Cargo.toml'
    }
    $key = $original.IndexOf('version = "', $header, [StringComparison]::Ordinal)
    if ($key -lt 0) {
        Fail 'could not find a version entry in [workspace.package]'
    }
    $start = $key + 'version = "'.Length
    $end = $original.IndexOf('"', $start)
    if ($end -lt 0) {
        Fail 'could not read the workspace version'
    }
    $current = $original.Substring($start, $end - $start)
    $changed = @()

    if ($current -ne $Version) {
        $updated = $original.Substring(0, $start) + $Version + $original.Substring($end)
        [IO.File]::WriteAllText($manifest, $updated, $encoding)

        try {
            & cargo metadata --format-version 1 > $null
            if ($LASTEXITCODE -ne 0) { throw "cargo metadata exited $LASTEXITCODE" }
            & cargo metadata --locked --format-version 1 > $null
            if ($LASTEXITCODE -ne 0) { throw 'Cargo.lock was not refreshed' }
        }
        catch {
            [IO.File]::WriteAllText($manifest, $original, $encoding)
            Fail "version bump failed, Cargo.toml restored: $($_.Exception.Message)"
        }

        $changed += 'Cargo.toml'
        $changed += 'Cargo.lock'
    }
    $readme = Join-Path $repo 'README.md'
    if (Test-Path -LiteralPath $readme -PathType Leaf) {
        $text = [IO.File]::ReadAllText($readme)
        $next = [regex]::Replace($text, 'install\.ps1 -Version \d+\.\d+\.\d+', "install.ps1 -Version $Version")
        if ($next -ne $text) {
            [IO.File]::WriteAllText($readme, $next, $encoding)
            $changed += 'README.md'
        }
    }
    $installer = Join-Path $repo 'install.ps1'
    if (Test-Path -LiteralPath $installer -PathType Leaf) {
        $text = [IO.File]::ReadAllText($installer)
        $next = [regex]::Replace($text, 'Release version such as \d+\.\d+\.\d+', "Release version such as $Version")
        if ($next -ne $text) {
            [IO.File]::WriteAllText($installer, $next, $encoding)
            $changed += 'install.ps1'
        }
    }

    if ($changed.Count -eq 0) {
        Write-Host "dokan is already at $Version, nothing to change"
        return
    }

    if ($current -eq $Version) {
        Write-Host "dokan is already at $Version, updated the version examples"
    }
    else {
        Write-Host "Bumped dokan $current -> $Version"
        if ((Compare-Version $Version $current) -lt 0) {
            Write-Host "warning: $Version is lower than $current"
        }
    }
    Write-Host ''
    Write-Host 'Changed:'
    foreach ($file in $changed) {
        Write-Host "  $file"
    }
    Write-Host ''
    Write-Host 'Next steps:'
    Write-Host "  git add $($changed -join ' ')"
    Write-Host "  git commit -m `"chore(release): $Version`""
    Write-Host '  cargo fmt --all --check'
    Write-Host '  cargo +1.93.0 clippy --workspace --all-targets --locked -- -D warnings'
    Write-Host '  cargo +1.93.0 test --workspace --locked'
    Write-Host '  pwsh -NoProfile -File scripts/test-install.ps1'
    Write-Host "  git tag -a v$Version -m `"dokan $Version`""
    Write-Host "  pwsh -NoProfile -File scripts/verify-release-version.ps1 -Tag v$Version"
    Write-Host "  git push origin main v$Version"
}
finally {
    Pop-Location
}
