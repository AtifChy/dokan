# Exercise promotion and downgrade checks without creating tags or releases.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/release-files.ps1"

$versions = '0.0.20', '0.1.0-rc1', '0.1.0-rc2', '0.1.0-rc10', '0.1.0', '0.1.1'
for ($i = 0; $i -lt $versions.Count; $i++) {
    for ($j = 0; $j -lt $versions.Count; $j++) {
        try {
            Assert-ReleaseTransition $versions[$i] $versions[$j]
        } catch {
            if ($j -gt $i -or $_.Exception.Message -notlike 'Invalid release transition:*') { throw }
            continue
        }
        if ($j -le $i) { throw "Accepted $($versions[$i]) to $($versions[$j])" }
    }
}

foreach ($invalid in '0.1', '0.01.0', '0.1.0-rc0', '0.1.0-rc01', '0.1.0-RC1', '0.1.0-rc1+build') {
    if (Test-ReleaseVersion $invalid) { throw "Accepted invalid version $invalid" }
}
