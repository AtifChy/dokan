function Refresh-DokanEnvironment {
    <#
    .SYNOPSIS
        Refresh persistent Windows environment values in this PowerShell process.
    .DESCRIPTION
        Import this file into the current shell with dot-sourcing. Registry values
        are overlaid without deleting session-only variables. Each scope is applied
        in full (Machine before User) with ordinary strings before expandable strings
        so User values always take precedence over Machine values.
    #>
    [CmdletBinding()]
    param(
        [Microsoft.Win32.RegistryKey]$MachineHive = [Microsoft.Win32.Registry]::LocalMachine,
        [string]$MachineKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment',
        [Microsoft.Win32.RegistryKey]$UserHive = [Microsoft.Win32.Registry]::CurrentUser,
        [string]$UserKey = 'Environment'
    )

    $sources = @(
        @{ Hive = $MachineHive; SubKey = $MachineKey }
        @{ Hive = $UserHive; SubKey = $UserKey }
    )

    $seen = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $combined = [System.Collections.Generic.List[string]]::new()

    foreach ($source in $sources) {
        $key = $source.Hive.OpenSubKey($source.SubKey, $false)
        if ($null -eq $key) { continue }
        $rawPath = $null
        $expandEntries = [System.Collections.Generic.List[object]]::new()
        try {
            $names = $key.GetValueNames()
            foreach ($name in $names) {
                $raw = $key.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                if ($null -eq $raw) { continue }
                $kind = $key.GetValueKind($name)
                if ([string]::Equals($name, 'PATH', [StringComparison]::OrdinalIgnoreCase)) {
                    $rawPath = [string]$raw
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

        foreach ($entry in $expandEntries) {
            Set-Item -Path "Env:$($entry.Name)" -Value ([Environment]::ExpandEnvironmentVariables($entry.Value))
        }

        if ($rawPath) {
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
    }

    foreach ($entry in @($env:PATH -split ';')) {
        if ($entry -and $seen.Add($entry)) {
            $combined.Add($entry)
        }
    }
    $env:PATH = $combined -join ';'
}
