# Preparation and lightweight PR validation must agree on every generated edit.
$ReleaseEditFiles = @('Cargo.toml', 'Cargo.lock', 'README.md', 'install.ps1')
$ReleaseFiles = @('.release-please-manifest.json') + $ReleaseEditFiles + @('CHANGELOG.md')

# Accept stable releases and numbered candidates only.
function Test-ReleaseVersion([string]$Version) {
    return $Version -cmatch '\A(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-rc[1-9][0-9]*)?\z'
}

# Compare candidate numbers numerically, then promote the final build above every candidate.
function Assert-ReleaseTransition([string]$Previous, [string]$Version) {
    if ((Test-ReleaseVersion $Previous) -and (Test-ReleaseVersion $Version)) {
        $old = $Previous -split '-rc'
        $new = $Version -split '-rc'
        $order = ([version]$new[0]).CompareTo([version]$old[0])
        if ($order -gt 0 -or ($order -eq 0 -and $old.Count -eq 2 -and
            ($new.Count -eq 1 -or [bigint]$new[1] -gt [bigint]$old[1]))) { return }
    }
    throw "Invalid release transition: $Previous to $Version"
}

# Render only version substitutions from the base commit, preserving dependency versions.
function Get-VersionEdits([string]$Base, [string]$Previous, [string]$Version) {
    Assert-ReleaseTransition $Previous $Version

    $old = [regex]::Escape($previous)
    $patterns = @{
        'Cargo.toml' = '(?m)(^\[workspace\.package\]\nversion = ")' + $old + '(?="$)'
        'Cargo.lock' = '(?m)(^name = "dokan-[a-z-]+"\nversion = ")' + $old + '(?="$)'
        'README.md' = '(-Version )' + $old + '\b'
        'install.ps1' = '(Release version such as )' + $old + '\b'
    }
    foreach ($file in $patterns.Keys) {
        $before = (git show "${Base}:$file") -join "`n"
        $after = [regex]::Replace($before, $patterns[$file], '${1}' + $Version)
        if ($before -ceq $after) { throw "Missing version $previous in $file" }
        [pscustomobject]@{ File = $file; Text = $after }
    }
}
