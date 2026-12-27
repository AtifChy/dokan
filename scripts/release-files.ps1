# Preparation and lightweight PR validation must agree on every generated edit.
$ReleaseFiles = @('.release-please-manifest.json', 'Cargo.toml', 'Cargo.lock', 'README.md', 'install.ps1', 'CHANGELOG.md')

# Render only version substitutions from the base commit, preserving dependency versions.
function Get-VersionEdits([string]$Base, [string]$Previous, [string]$Version) {
    if ($previous -notmatch '^\d+\.\d+\.\d+$' -or $Version -notmatch '^\d+\.\d+\.\d+$' -or
        [version]$Version -le [version]$previous) {
        throw "Invalid release transition: $previous to $Version"
    }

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
