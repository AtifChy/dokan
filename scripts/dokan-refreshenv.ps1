function Refresh-DokanEnvironment {
    <#
    .SYNOPSIS
        Refresh persistent Windows environment values in this PowerShell process.
    .DESCRIPTION
        Import this file into the current shell with dot-sourcing. Registry values
        are overlaid without deleting session-only variables. Non-PATH values are
        applied first so variables such as DOKAN_PATH expand cleanly inside PATH.
    #>
    $sources = @(
        @{ Hive = [Microsoft.Win32.Registry]::LocalMachine; SubKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment' }
        @{ Hive = [Microsoft.Win32.Registry]::CurrentUser; SubKey = 'Environment' }
    )

    $rawPaths = [System.Collections.Generic.List[string]]::new()
    $expandEntries = [System.Collections.Generic.List[object]]::new()

    foreach ($source in $sources) {
        $key = $source.Hive.OpenSubKey($source.SubKey, $false)
        if ($null -eq $key) { continue }
        try {
            $names = $key.GetValueNames()
            foreach ($name in $names) {
                $raw = $key.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                if ($null -eq $raw) { continue }
                $kind = $key.GetValueKind($name)
                if ([string]::Equals($name, 'PATH', [StringComparison]::OrdinalIgnoreCase)) {
                    $rawPaths.Add([string]$raw)
                }
                elseif ($kind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) {
                    $expandEntries.Add([pscustomobject]@{ Name = $name; Value = [string]$raw })
                }
                else {
                    Set-Item -Path "Env:$name" -Value ([string]$raw)
                }
            }
        }
        finally {
            $key.Close()
        }
    }

    foreach ($entry in $expandEntries) {
        Set-Item -Path "Env:$($entry.Name)" -Value ([Environment]::ExpandEnvironmentVariables($entry.Value))
    }

    $seen = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $combined = [System.Collections.Generic.List[string]]::new()
    foreach ($rawPath in $rawPaths) {
        foreach ($entry in ($rawPath -split ';')) {
            if (-not $entry) { continue }
            $expanded = [Environment]::ExpandEnvironmentVariables($entry)
            foreach ($part in ($expanded -split ';')) {
                if ($part -and $seen.Add($part)) {
                    $combined.Add($part)
                }
            }
        }
    }
    foreach ($entry in @($env:PATH -split ';')) {
        if ($entry -and $seen.Add($entry)) {
            $combined.Add($entry)
        }
    }
    $env:PATH = $combined -join ';'
}
