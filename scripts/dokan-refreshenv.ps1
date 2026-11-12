function Refresh-DokanEnvironment {
    <#
    .SYNOPSIS
        Refresh persistent Windows environment values in this PowerShell process.
    .DESCRIPTION
        Import this file into the current shell with dot-sourcing. Registry values
        are overlaid without deleting session-only variables. PATH is rebuilt from
        machine and user values, retaining process-only entries.
    #>
    $machineKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
    $userKey = 'HKCU:\Environment'

    $machine = if (Test-Path -LiteralPath $machineKey) {
        Get-ItemProperty -LiteralPath $machineKey
    }
    $user = if (Test-Path -LiteralPath $userKey) {
        Get-ItemProperty -LiteralPath $userKey
    }

    $processOnlyPath = @($env:PATH -split ';' | Where-Object { $_ })
    $persistentPath = @()
    foreach ($entry in @($machine.PATH -split ';') + @($user.PATH -split ';')) {
        if ($entry) {
            $expanded = [Environment]::ExpandEnvironmentVariables($entry)
            if (-not ($persistentPath | Where-Object { $_ -ieq $expanded })) {
                $persistentPath += $expanded
            }
        }
    }

    $sessionPath = @($processOnlyPath | Where-Object {
        $candidate = $_
        -not ($persistentPath | Where-Object { $_ -ieq $candidate })
    })
    $env:PATH = (@($persistentPath) + @($sessionPath)) -join ';'

    foreach ($source in @($machine, $user)) {
        if ($null -eq $source) {
            continue
        }
        foreach ($property in $source.PSObject.Properties) {
            if ($property.Name -notin @('PSPath', 'PSParentPath', 'PSChildName', 'PSDrive', 'PSProvider', 'PATH')) {
                Set-Item -Path "Env:$($property.Name)" -Value ([Environment]::ExpandEnvironmentVariables([string]$property.Value))
            }
        }
    }
}
