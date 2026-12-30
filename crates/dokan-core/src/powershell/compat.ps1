# Scoop-compatible helpers, adapted from Scoop e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f.
# Distributed under the MIT option of the accompanying SCOOP-LICENSE.
$script:DokanShowHookStatus = $true
$script:DokanGlobal = $false

# Reject helper calls whose requested scope does not match the active operation.
function Test-DokanScopeMatch([bool] $RequestedGlobal, [string] $HelperName) {
    if ($RequestedGlobal -ne [bool] $script:DokanGlobal) {
        if ($RequestedGlobal) {
            throw "$HelperName -Global is not supported during a user installation"
        }
        throw "user-scope $HelperName is not supported during a global installation"
    }
}

# Match Scoop's normalization for mutable JSON object properties.
function ConvertTo-DokanNormalizedValues($json) {
    if ($json -isnot [System.Management.Automation.PSCustomObject]) { return ,$json }
    foreach ($property in $json.PSObject.Properties) {
        $value = $property.Value
        if ($value -is [System.Management.Automation.PSCustomObject]) {
            $value = ConvertTo-DokanNormalizedValues $value
        }
        if ($value -is [string]) {
            $parts = @((($value -split '\r?\n') | ForEach-Object { $_.Trim() }))
            if ($parts.Count -gt 1) { $value = $parts }
        }
        if ($value -is [array]) {
            if ($value.Count -eq 1) {
                if ($value[0] -isnot [array]) { $value = $value[0] }
            } else {
                $normalized = [System.Collections.Generic.List[object]]::new()
                foreach ($element in $value) {
                    if ($element -is [array] -and $element.Count -eq 1) {
                        $normalized.Add($element[0])
                    } else {
                        $normalized.Add($element)
                    }
                }
                $value = $normalized.ToArray()
            }
        }
        if ($property.IsSettable -and -not [object]::ReferenceEquals($property.Value, $value)) {
            $property.Value = $value
        }
    }
    return ,$json
}

# Format compact JSON without changing any quoted JSON escape sequence.
function ConvertToPrettyJson {
    [CmdletBinding()]
    param([Parameter(Mandatory = $true, ValueFromPipeline = $true)] $data)
    process {
        $data = ConvertTo-DokanNormalizedValues $data
        $json = [string] (ConvertTo-Json -InputObject $data -Depth 8 -Compress)
        $output = [System.Text.StringBuilder]::new()
        $depth = 0
        $inString = $false
        $escaped = $false
        for ($i = 0; $i -lt $json.Length; $i++) {
            $character = $json[$i]
            if ($inString) {
                [void] $output.Append($character)
                if ($escaped) { $escaped = $false }
                elseif ($character -eq '\') { $escaped = $true }
                elseif ($character -eq '"') { $inString = $false }
                continue
            }
            switch ($character) {
                '"' {
                    $inString = $true
                    [void] $output.Append($character)
                }
                '{' {
                    if ($i + 1 -lt $json.Length -and $json[$i + 1] -eq '}') {
                        [void] $output.Append('{}')
                        $i++
                    } else {
                        $depth++
                        [void] $output.Append("{`r`n").Append((' ' * (4 * $depth)))
                    }
                }
                '[' {
                    if ($i + 1 -lt $json.Length -and $json[$i + 1] -eq ']') {
                        [void] $output.Append('[]')
                        $i++
                    } else {
                        $depth++
                        [void] $output.Append("[`r`n").Append((' ' * (4 * $depth)))
                    }
                }
                '}' {
                    $depth--
                    [void] $output.Append("`r`n").Append((' ' * (4 * $depth)))
                    [void] $output.Append('}')
                }
                ']' {
                    $depth--
                    [void] $output.Append("`r`n").Append((' ' * (4 * $depth)))
                    [void] $output.Append(']')
                }
                ':' { [void] $output.Append(': ') }
                ',' { [void] $output.Append(",`r`n").Append((' ' * (4 * $depth))) }
                default { [void] $output.Append($character) }
            }
        }
        return $output.ToString()
    }
}

function arch_specific($prop, $manifest, $architecture) {
    if ($manifest.architecture) {
        $val = $manifest.architecture.$architecture.$prop
        if ($val) { return $val }
    }
    if ($manifest.$prop) { return $manifest.$prop }
}

function Invoke-HookScript {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [ValidateSet('installer', 'pre_install', 'post_install', 'uninstaller', 'pre_uninstall', 'post_uninstall')]
        [String] $HookType,
        [Parameter(Mandatory = $true)]
        [ValidateNotNullOrEmpty()]
        [PSCustomObject] $Manifest,
        [Parameter(Mandatory = $true)]
        [Alias('Arch', 'Architecture')]
        [ValidateSet('32bit', '64bit', 'arm64')]
        [string] $ProcessorArchitecture
    )
    $script = arch_specific $HookType $Manifest $ProcessorArchitecture
    if ($HookType -in @('installer', 'uninstaller')) {
        $script = $script.script
    }
    if ($script) {
        $DokanHasStatus = -not $script:DokanInstallerStatus -and $null -ne (Get-Command Write-DokanHookStatus -ErrorAction SilentlyContinue)
        if ($DokanHasStatus) { Write-DokanHookStatus $true }
        if ($script:DokanShowHookStatus) { Write-Host "Running $HookType script... " -NoNewline }
        if ($script:DokanCaptureHookOutput) {
            Invoke-Command ([scriptblock]::Create($script -join "`r`n")) 6>&1 | ForEach-Object {
                if ($script:DokanHookOutputUnits -ge 65536 -or $script:DokanHookOutputFrames -ge 4096) {
                    if (-not $script:DokanHookOutputTruncated) {
                        $script:DokanHookOutputTruncated = $true
                        Write-DokanFrame @{
                            type = 'hook_output'
                            id = $script:DokanActiveId
                            text = ''
                            truncated = $true
                        }
                    }
                    return
                }
                $script:DokanTextTruncated = $false
                $DokanLimit = [Math]::Min(8192, 65536 - $script:DokanHookOutputUnits)
                $DokanText = Limit-DokanText ([string] $_) $DokanLimit
                $script:DokanHookOutputUnits += $DokanText.Length
                $script:DokanHookOutputFrames++
                if ($script:DokanTextTruncated -and $script:DokanHookOutputUnits -ge 65536) {
                    $script:DokanHookOutputTruncated = $true
                }
                Write-DokanFrame @{
                    type = 'hook_output'
                    id = $script:DokanActiveId
                    text = $DokanText
                    truncated = $script:DokanTextTruncated
                }
            }
        } else {
            Invoke-Command ([scriptblock]::Create($script -join "`r`n"))
        }
        if ($script:DokanShowHookStatus) { Write-Host 'Done.' -ForegroundColor Green }
        if ($DokanHasStatus) { Write-DokanHookStatus $false }
    }
}

# Validate the owned payload before executing an installer or uninstaller file.
function Resolve-DokanInstallerFile([string] $Root, [string] $File) {
    if ([IO.Path]::IsPathRooted($File) -or $File -match '[:*?]') { throw 'Installer file must be a relative payload path' }
    $DokanBase = [IO.Path]::GetFullPath($Root).TrimEnd('\', '/')
    $DokanFile = [IO.Path]::GetFullPath((Join-Path $DokanBase $File))
    if (-not $DokanFile.StartsWith($DokanBase + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw 'Installer file is outside the app directory' }
    $DokanItem = Get-Item -LiteralPath $DokanFile -Force -ErrorAction Stop
    if ($DokanItem.PSIsContainer) { throw 'Installer file is not a regular file' }
    $DokanCheck = $DokanItem.FullName
    while ($DokanCheck.Length -ge $DokanBase.Length) {
        $DokanEntry = Get-Item -LiteralPath $DokanCheck -Force -ErrorAction Stop
        if ($DokanEntry.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Installer file traverses a reparse point' }
        if ($DokanCheck -eq $DokanBase) { break }
        $DokanCheck = [IO.Path]::GetDirectoryName($DokanCheck)
    }
    return $DokanFile
}

# Preserve Scoop's file-before-script order and installer helper scope.
function Invoke-Installer {
    [CmdletBinding()]
    param(
        [string] $Path,
        [string[]] $Name,
        [psobject] $Manifest,
        [Alias('Arch', 'Architecture')]
        [ValidateSet('32bit', '64bit', 'arm64')]
        [string] $ProcessorArchitecture,
        [string] $AppName,
        [switch] $Global,
        [switch] $Uninstall
    )
    $type = if ($Uninstall) { 'uninstaller' } else { 'installer' }
    $installer = arch_specific $type $Manifest $ProcessorArchitecture
    $DokanHasFile = $installer.file -or $installer.args
    $DokanHasStatus = $DokanHasFile -and $null -ne (Get-Command Write-DokanHookStatus -ErrorAction SilentlyContinue)
    if ($DokanHasStatus) { Write-DokanHookStatus $true }
    $script:DokanInstallerStatus = [bool] $DokanHasStatus
    try {
        if ($DokanHasFile) {
            if ($installer.file) { $DokanFilename = $installer.file }
            elseif ($Name.Count -gt 0) { $DokanFilename = $Name[0] }
            else { throw 'Installer filename is missing' }
            $progName = Resolve-DokanInstallerFile $Path $DokanFilename
            $substitutions = @{ '$dir' = $Path; '$global' = $Global; '$version' = $Manifest.version }
            $fnArgs = @(substitute $installer.args $substitutions)
            if ($progName.EndsWith('.ps1', [StringComparison]::OrdinalIgnoreCase)) {
                & $progName @fnArgs
            } else {
                $status = Invoke-ExternalCommand $progName -ArgumentList $fnArgs -Activity "Running $type ..."
                if (-not $status) { throw "$type failed" }
                if (-not $installer.keep) {
                    $DokanChecked = Resolve-DokanInstallerFile $Path $DokanFilename
                    Remove-Item -LiteralPath $DokanChecked -ErrorAction Stop
                }
            }
        }
        Invoke-HookScript -HookType $type -Manifest $Manifest -ProcessorArchitecture $ProcessorArchitecture
    } finally {
        $script:DokanInstallerStatus = $false
    }
    if ($DokanHasStatus) { Write-DokanHookStatus $false }
}

function get_config($name, $default) {
    $name = $name.ToLowerInvariant()
    if ($null -eq $scoopConfig.$name -and $null -ne $default) { return $default }
    return $scoopConfig.$name
}

# Create only inside this package's payload or persist directory and return its resolved path.
function ensure($dir) {
    $DokanDirectory = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath([string] $dir)
    return [string] (Invoke-DokanHelper @{ kind = 'ensure_directory'; path = $DokanDirectory })
}

# Move one directory within the provisional payload through bounded native merging.
function movedir($from, $to) {
    $DokanFrom = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath([string] $from)
    $DokanTo = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath([string] $to)
    [void] (Invoke-DokanHelper @{ kind = 'move_directory'; from = $DokanFrom; to = $DokanTo })
}

# Add persistence requested by an installer to the effective recipe. Native
# lifecycle validation owns path checks and link publication.
function persist_data {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [Alias('Manifest')]
        [object] $Recipe,
        [Parameter(Mandatory = $true, Position = 1)]
        [Alias('OriginalDir', 'Original_Dir')]
        [string] $RequestedOriginalDir,
        [Parameter(Mandatory = $true, Position = 2)]
        [Alias('PersistDir', 'Persist_Dir')]
        [string] $RequestedPersistDir
    )
    if (-not $script:DokanLifecycle) {
        throw 'persist_data is only supported during installation'
    }
    if ($script:DokanActivePhase -notin @('pre_install', 'installer')) {
        throw 'persist_data is only supported during pre_install and installer hooks'
    }
    # Compare normalized paths only; this helper never creates either directory.
    $DokanExpectedOriginalDir = [IO.Path]::GetFullPath([string] $original_dir).TrimEnd('\', '/')
    $DokanExpectedPersistDir = [IO.Path]::GetFullPath([string] $persist_dir).TrimEnd('\', '/')
    $DokanActualOriginalDir = [IO.Path]::GetFullPath($RequestedOriginalDir).TrimEnd('\', '/')
    $DokanActualPersistDir = [IO.Path]::GetFullPath($RequestedPersistDir).TrimEnd('\', '/')
    if (-not [string]::Equals($DokanActualOriginalDir, $DokanExpectedOriginalDir, [StringComparison]::OrdinalIgnoreCase) -or
        -not [string]::Equals($DokanActualPersistDir, $DokanExpectedPersistDir, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'persist_data paths do not match the active lifecycle paths'
    }

    if ([object]::ReferenceEquals($Recipe, $manifest) -or $null -eq $Recipe.persist) { return }
    $DokanEntries = @($Recipe.persist)
    if ($null -ne $manifest.persist) {
        $DokanEntries = @($manifest.persist) + $DokanEntries
    }
    if ($DokanEntries.Count -gt 0) {
        Add-Member -InputObject $manifest -NotePropertyName persist -NotePropertyValue $DokanEntries -Force
    }
}

# Validate persist_permission against the active operation scope. Native code applies global ACLs.
function persist_permission {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [Alias('Manifest')]
        [object] $Recipe,
        [Parameter(Mandatory = $true, Position = 1)]
        [Alias('Global')]
        [bool] $IsGlobal
    )
    if (-not $script:DokanLifecycle) {
        throw 'persist_permission is only supported during installation'
    }
    if ($script:DokanActivePhase -notin @('pre_install', 'installer', 'post_install')) {
        throw 'persist_permission is only supported during pre_install, installer, and post_install hooks'
    }
    Test-DokanScopeMatch $IsGlobal 'persist_permission'
}

# Resolve an archive source path and its default sibling destination for helper calls.
function Resolve-DokanArchivePaths([string] $Path, [string] $DestinationPath) {
    $DokanArchivePath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    $DokanEffectiveDestination = $DestinationPath
    if ([string]::IsNullOrWhiteSpace($DokanEffectiveDestination)) {
        $DokanEffectiveDestination = Split-Path -Path $DokanArchivePath -Parent
    }
    $DokanDestinationPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($DokanEffectiveDestination)
    return @{ path = $DokanArchivePath; destination = $DokanDestinationPath }
}

# Extract one 7z archive into the provisional package payload through bounded native staging.
function Expand-7zipArchive {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [string] $Path,
        [Parameter(Position = 1)]
        [string] $DestinationPath,
        [string] $ExtractDir,
        [switch] $Removal
    )
    process {
        $DokanPaths = Resolve-DokanArchivePaths $Path $DestinationPath
        [void] (Invoke-DokanHelper @{
            kind = 'expand_7zip_archive'
            path = $DokanPaths.path
            destination = $DokanPaths.destination
            extract_dir = $ExtractDir
            removal = [bool] $Removal
        })
    }
}

# Extract one ZIP-family archive into the provisional package payload.
function Expand-ZipArchive {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [string] $Path,
        [Parameter(Position = 1)]
        [string] $DestinationPath,
        [string] $ExtractDir,
        [switch] $Removal
    )
    process {
        $DokanPaths = Resolve-DokanArchivePaths $Path $DestinationPath
        [void] (Invoke-DokanHelper @{
            kind = 'expand_zip_archive'
            path = $DokanPaths.path
            destination = $DokanPaths.destination
            extract_dir = $ExtractDir
            removal = [bool] $Removal
        })
    }
}

# Reconstruct an MSI's embedded payload without running installer actions.
function Expand-MsiArchive {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [string] $Path,
        [Parameter(Position = 1)]
        [string] $DestinationPath,
        [string] $ExtractDir,
        [switch] $Removal,
        [Parameter(ValueFromRemainingArguments = $true)]
        [string[]] $Switches
    )
    process {
        if ($Switches -and $Switches.Count -gt 0) {
            throw 'Expand-MsiArchive does not support -Switches'
        }
        $DokanPaths = Resolve-DokanArchivePaths $Path $DestinationPath
        [void] (Invoke-DokanHelper @{
            kind = 'expand_msi_archive'
            path = $DokanPaths.path
            destination = $DokanPaths.destination
            extract_dir = $ExtractDir
            removal = [bool] $Removal
        })
    }
}

# Extract embedded Inno user files without running setup logic.
function Expand-InnoArchive {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [string] $Path,
        [Parameter(Position = 1)]
        [string] $DestinationPath,
        [string] $ExtractDir,
        [switch] $Removal,
        [Parameter(ValueFromRemainingArguments = $true)]
        [string[]] $Switches
    )
    process {
        if ($Switches -and $Switches.Count -gt 0) {
            throw 'Expand-InnoArchive does not support -Switches'
        }
        $DokanPaths = Resolve-DokanArchivePaths $Path $DestinationPath
        [void] (Invoke-DokanHelper @{
            kind = 'expand_inno_archive'
            path = $DokanPaths.path
            destination = $DokanPaths.destination
            extract_dir = $ExtractDir
            removal = [bool] $Removal
        })
    }
}

# Extract a supported WiX Burn v2 UX cabinet without launching the bundle.
function Expand-DarkArchive {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [string] $Path,
        [Parameter(Position = 1)]
        [string] $DestinationPath,
        [switch] $Removal,
        [Parameter(ValueFromRemainingArguments = $true)]
        [string[]] $Switches
    )
    process {
        if ($Switches -and $Switches.Count -gt 0) {
            throw 'Expand-DarkArchive does not support -Switches'
        }
        $DokanPaths = Resolve-DokanArchivePaths $Path $DestinationPath
        [void] (Invoke-DokanHelper @{
            kind = 'expand_dark_archive'
            path = $DokanPaths.path
            destination = $DokanPaths.destination
            removal = [bool] $Removal
        })
    }
}

# Record Scoop Add-Path changes in the effective recipe so Rust can journal ownership.
function Add-Path {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [string[]] $Path,
        [string] $TargetEnvVar = 'PATH',
        [switch] $Global,
        [switch] $Force,
        [switch] $Quiet
    )
    Test-DokanScopeMatch ([bool] $Global) 'Add-Path'
    if (-not $TargetEnvVar.Equals('PATH', [StringComparison]::OrdinalIgnoreCase)) {
        throw "Add-Path target '$TargetEnvVar' is not supported"
    }
    $DokanInvalidPaths = @($Path | Where-Object {
        [string]::IsNullOrWhiteSpace($_) -or $_.Contains(';')
    })
    if ($Path.Count -eq 0 -or $DokanInvalidPaths.Count -gt 0) {
        throw 'Add-Path requires valid path entries'
    }

    $DokanPathOwner = $manifest
    if ($manifest.architecture -and $manifest.architecture.$architecture -and
        $null -ne $manifest.architecture.$architecture.env_add_path) {
        $DokanPathOwner = $manifest.architecture.$architecture
    }
    $DokanExistingPaths = @()
    if ($null -ne $DokanPathOwner.env_add_path) { $DokanExistingPaths = @($DokanPathOwner.env_add_path) }
    foreach ($DokanEntry in $Path) {
        if (-not ($DokanExistingPaths | Where-Object { $_.Equals($DokanEntry, [StringComparison]::OrdinalIgnoreCase) })) {
            $DokanExistingPaths += $DokanEntry
        }
        $DokanExpandedPath = [Environment]::ExpandEnvironmentVariables($DokanEntry)
        $DokanSessionPaths = @($env:PATH -split ';' | Where-Object { $_ })
        $DokanSessionPaths = @($DokanSessionPaths | Where-Object {
            -not $_.Equals($DokanExpandedPath, [StringComparison]::OrdinalIgnoreCase)
        })
        $env:PATH = (@($DokanExpandedPath) + $DokanSessionPaths) -join ';'
        if (-not $Quiet) { Write-Host "Adding $DokanEntry to your path." }
    }
    $DokanPathOwner | Add-Member -NotePropertyName env_add_path -NotePropertyValue $DokanExistingPaths -Force
}

# The installed record owns these entries and removes them during native uninstall.
function Remove-Path {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [string[]] $Path,
        [string] $TargetEnvVar = 'PATH',
        [switch] $Global,
        [switch] $Quiet,
        [switch] $PassThru
    )
    Test-DokanScopeMatch ([bool] $Global) 'Remove-Path'
    if (-not $TargetEnvVar.Equals('PATH', [StringComparison]::OrdinalIgnoreCase)) {
        throw "Remove-Path target '$TargetEnvVar' is not supported"
    }
    $DokanOwnedPaths = @()
    foreach ($DokanOwner in @($manifest, $manifest.architecture.$architecture)) {
        if ($null -ne $DokanOwner -and $null -ne $DokanOwner.env_add_path) {
            $DokanOwnedPaths += @($DokanOwner.env_add_path)
        }
    }
    foreach ($DokanEntry in $Path) {
        if (-not ($DokanOwnedPaths | Where-Object { $_.Equals($DokanEntry, [StringComparison]::OrdinalIgnoreCase) })) {
            throw "Remove-Path entry '$DokanEntry' is not owned by this package"
        }
        $DokanExpandedPath = [Environment]::ExpandEnvironmentVariables($DokanEntry)
        $DokanBefore = @($env:PATH -split ';' | Where-Object { $_ })
        $DokanMatched = @($DokanBefore | Where-Object {
            $_.Equals($DokanExpandedPath, [StringComparison]::OrdinalIgnoreCase)
        })
        $env:PATH = (@($DokanBefore | Where-Object {
            -not $_.Equals($DokanExpandedPath, [StringComparison]::OrdinalIgnoreCase)
        })) -join ';'
        if (-not $Quiet -and $DokanMatched.Count -gt 0) { Write-Host "Removing $DokanEntry from your path." }
        if ($PassThru -and $DokanMatched.Count -gt 0) { return $DokanMatched }
    }
}

# Preserve the pinned native argument rules while delegating process ownership to Rust.
function Invoke-ExternalCommand {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)] [Alias('Path')] [string] $FilePath,
        [Parameter(Position = 1)] [Alias('Args')] [string[]] $ArgumentList,
        [switch] $RunAs,
        [switch] $Quiet,
        [Alias('Msg')] [string] $Activity,
        [Alias('cec')] [hashtable] $ContinueExitCodes,
        [Alias('Log')] [string] $LogPath
    )
    if ($RunAs) {
        $DokanPrincipal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
        if (-not $DokanPrincipal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run this operation from an elevated terminal' }
    }
    if ($Activity) { Write-Host "$Activity " -NoNewline }
    $DokanRedirectToLog = $false
    if ($LogPath) {
        if ($FilePath -match '^msiexec(.exe)?$') { $ArgumentList += "/lwe `"$LogPath`"" }
        else { $DokanRedirectToLog = $true }
    }
    $DokanArguments = @()
    $DokanRawArguments = $null
    if ($ArgumentList.Length -gt 0) {
        $ArgumentList = $ArgumentList.ForEach({ $_ -replace '"' -split '(?<=(?<![:\w])[/-]\w+) | (?=[/-])' })
        $DokanLegacy = $FilePath -match '^((cmd|cscript|find|sqlcmd|wscript|msiexec)(\.exe)?|.*\.(bat|cmd|js|vbs|wsf))$' -or ($ArgumentList -match '^/S$|^/D=[A-Z]:[\\/].*$').Length -eq 2
        if (-not $DokanLegacy -and $PSVersionTable.PSVersion.Major -ge 6) { $DokanArguments = @($ArgumentList) }
        else {
            $DokanEscaped = switch -regex ($ArgumentList) {
                '(?<!/D=)[A-Z]:[\\/].*' { $_ -replace '([A-Z]:[\\/].*)', '"$1"'; continue }
                '/D=[A-Z]:[\\/].*' { $_; continue }
                ' ' { "`"$_`""; continue }
                default { $_; continue }
            }
            $DokanRawArguments = $DokanEscaped -join ' '
        }
    }
    $DokanExecutable = if (Test-Path -LiteralPath $FilePath -PathType Leaf) { (Get-Item -LiteralPath $FilePath).FullName } else { (Get-Command -Name $FilePath -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source }
    $DokanEnvironment = @{}
    foreach ($DokanEntry in [Environment]::GetEnvironmentVariables('Process').GetEnumerator()) { $DokanEnvironment[[string] $DokanEntry.Key] = [string] $DokanEntry.Value }
    $DokanCodes = @(0)
    if ($ContinueExitCodes) { $DokanCodes += @($ContinueExitCodes.Keys | ForEach-Object { [int] $_ }) }
    $DokanResult = Invoke-DokanHelper @{ kind = 'process'; executable = $DokanExecutable; directory = (Get-Location).ProviderPath; arguments = @($DokanArguments); raw_arguments = $DokanRawArguments; environment = $DokanEnvironment; success_codes = @($DokanCodes) }
    $DokanStdout = [IO.File]::ReadAllBytes((Join-Path $script:DokanRoot $DokanResult.stdout_file))
    $DokanStderr = [IO.File]::ReadAllBytes((Join-Path $script:DokanRoot $DokanResult.stderr_file))
    if ($DokanRedirectToLog) {
        $DokanLog = [IO.File]::Open($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($LogPath), [IO.FileMode]::Append, [IO.FileAccess]::Write)
        try { $DokanLog.Write($DokanStdout, 0, $DokanStdout.Length); $DokanLog.Write($DokanStderr, 0, $DokanStderr.Length) } finally { $DokanLog.Dispose() }
    } else {
        [Console]::OpenStandardOutput().Write($DokanStdout, 0, $DokanStdout.Length)
        [Console]::OpenStandardError().Write($DokanStderr, 0, $DokanStderr.Length)
    }
    if ($DokanResult.stdout_truncated -or $DokanResult.stderr_truncated) { warn 'Native process output was truncated' }
    if ($DokanResult.exit_code -ne 0) {
        if ($ContinueExitCodes -and $ContinueExitCodes.ContainsKey([int] $DokanResult.exit_code)) {
            if ($Activity) { Write-Host 'Done.' -ForegroundColor DarkYellow }
            warn $ContinueExitCodes[[int] $DokanResult.exit_code]
            return $true
        }
        if ($Activity) { Write-Host 'Error.' -ForegroundColor DarkRed }
        error "Exit code was $($DokanResult.exit_code)!"
        return $false
    }
    if ($Activity) { Write-Host 'Done.' -ForegroundColor Green }
    return $true
}
function coalesce($a, $b) {
    if ($a) { return $a }
    $b
}

function is_admin {
    $DokanAdminRole = [Security.Principal.WindowsBuiltInRole]::Administrator
    $DokanIdentity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return ([Security.Principal.WindowsPrincipal] $DokanIdentity).IsInRole($DokanAdminRole)
}

function friendly_path($path) {
    $DokanHome = (Get-PSProvider 'FileSystem').Home
    if (-not $DokanHome.EndsWith('\')) { $DokanHome += '\' }
    if ($DokanHome -eq '\') { return $path }
    return $path -replace [Regex]::Escape($DokanHome), '~\'
}

function Get-EnvVar {
    [CmdletBinding()]
    param(
        [string] $Name,
        [switch] $Global
    )
    Test-DokanScopeMatch ([bool] $Global) 'Get-EnvVar'
    if ($script:DokanLifecycle) {
        return Invoke-DokanHelper @{ kind = 'read_user_environment'; name = $Name; global = [bool] $Global }
    }
    $DokanEnvironmentKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
    if ($null -eq $DokanEnvironmentKey) { return $null }
    try {
        return $DokanEnvironmentKey.GetValue(
            $Name,
            $null,
            [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames
        )
    } finally {
        $DokanEnvironmentKey.Dispose()
    }
}

# Queue a user environment change for native lifecycle publication.
function Set-EnvVar {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string] $Name,
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string] $Value,
        [switch] $Global
    )
    if (-not $script:DokanLifecycle) { throw 'Set-EnvVar is only supported during installation' }
    Test-DokanScopeMatch ([bool] $Global) 'Set-EnvVar'
    [void] (Invoke-DokanHelper @{
        kind = 'set_user_environment'
        name = $Name
        value = $Value
        global = [bool] $Global
    })
}

function Get-AbsolutePath {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, ValueFromPipeline = $true)]
        [string] $Path
    )
    process {
        $DokanResolvedPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
        if ($DokanResolvedPath -match '[\\/]$') {
            $DokanRoot = [System.IO.Path]::GetPathRoot($DokanResolvedPath)
            if ($DokanResolvedPath -ine $DokanRoot) {
                $DokanResolvedPath = $DokanResolvedPath.TrimEnd([char[]]@('\', '/'))
            }
        }
        return $DokanResolvedPath
    }
}

function fullpath($path) {
    return Get-AbsolutePath -Path $path
}

function is_in_dir($dir, $check) {
    $dir = Get-AbsolutePath $dir
    $check = Get-AbsolutePath $check
    if ($check -ieq $dir) { return $true }
    if (-not ($dir.EndsWith('\') -or $dir.EndsWith('/'))) {
        $dir += [System.IO.Path]::DirectorySeparatorChar
    }
    return $check.StartsWith($dir, [System.StringComparison]::OrdinalIgnoreCase)
}

function Get-RelativePath($from, $to) {
    if (-not (is_in_dir $from $to)) { return $to }
    if ($PSVersionTable.PSVersion.Major -ge 6) {
        try { return [System.IO.Path]::GetRelativePath($from, $to) } catch {}
    }
    return ($to.Substring($from.Length).TrimStart('\', '/') -replace '/', '\')
}

# Resolve commands without consulting Scoop's installation or changing host state.
function Get-CommandPath {
    [CmdletBinding()]
    [OutputType([String])]
    param(
        [Parameter(Mandatory = $true, ValueFromPipeline = $true)]
        [String] $Command
    )
    process {
        try { $DokanCommand = Get-Command -Name $Command -ErrorAction Stop | Select-Object -First 1 }
        catch { return $null }

        $DokanSeenAliases = @{}
        while ($DokanCommand.CommandType -eq 'Alias') {
            $DokanAliasKey = "$($DokanCommand.Name)|$($DokanCommand.CommandType)|$($DokanCommand.Definition)"
            if ($DokanSeenAliases.ContainsKey($DokanAliasKey)) { return $null }
            $DokanSeenAliases[$DokanAliasKey] = $true
            $DokanCommand = $DokanCommand.ResolvedCommand
            if ($null -eq $DokanCommand) { return $null }
        }
        if ($DokanCommand.CommandType -ne 'Application') {
            return $null
        }

        return $DokanCommand.Source
    }
}

# Split a semicolon-delimited value by ordered PowerShell wildcard patterns.
function Split-PathLikeEnvVar {
    param(
        [string[]]$Pattern,
        [string]$Path
    )
    $DokanPatterns = ($Pattern -join ';').Split(';', [System.StringSplitOptions]::RemoveEmptyEntries)
    $DokanPaths = $Path.Split(';', [System.StringSplitOptions]::RemoveEmptyEntries)
    $DokanMatched = @()
    foreach ($DokanPattern in $DokanPatterns) {
        $DokanMatched += @($DokanPaths | Where-Object { $_ -like $DokanPattern })
        $DokanPaths = @($DokanPaths | Where-Object { $_ -notlike $DokanPattern })
    }
    return ($DokanMatched -join ';'), ($DokanPaths -join ';')
}

# Preserve Scoop host output and redirection. Pipe events supply Rust metadata.
function abort($msg, [int] $exit_code = 1) {
    Write-DokanMessage 'error' "$msg"
    Write-Host $msg -ForegroundColor Red
    exit $exit_code
}
function error($msg) {
    Write-DokanMessage 'error' "$msg"
    Write-Host "ERROR $msg" -ForegroundColor DarkRed
}
function warn($msg) {
    Write-DokanMessage 'warn' "$msg"
    Write-Host "WARN  $msg" -ForegroundColor DarkYellow
}
function info($msg) {
    Write-DokanMessage 'info' "$msg"
    Write-Host "INFO  $msg" -ForegroundColor DarkGray
}
function success($msg) {
    Write-DokanMessage 'success' "$msg"
    Write-Host $msg -ForegroundColor DarkGreen
}
function basedir($global) {
    if ($global) { return $globaldir }
    $scoopdir
}
function appsdir($global) { "$(basedir $global)\apps" }
function shimdir($global) { "$(basedir $global)\shims" }
function modulesdir($global) { "$(basedir $global)\modules" }
function appdir($app, $global) { "$(appsdir $global)\$app" }
function versiondir($app, $version, $global) { "$(appdir $app $global)\$version" }
function Select-CurrentVersion {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [Alias('App')]
        [string] $AppName,
        [Parameter(Position = 1)]
        [switch] $Global
    )
    process {
        $DokanPackageName = ($AppName -split '/|\\')[-1]
        return $script:DokanInstalledVersions[$DokanPackageName]
    }
}
# Build the selected Dokan current path without inferring installed state.
function currentdir($app, [bool] $global = $false) {
    return "$(appdir $app $global)\current"
}
# Return only the shortcut destination recorded by the active Dokan lifecycle.
function shortcut_folder($global) {
    Test-DokanScopeMatch ([bool] $global) 'shortcut_folder'
    if ([string]::IsNullOrWhiteSpace([string] $script:DokanShortcutFolder)) {
        throw 'Shortcut destination is unavailable'
    }
    return [string] $script:DokanShortcutFolder
}
# Queue a user shortcut for native generation staging and journaled publication.
function startmenu_shortcut {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [string] $File,
        [Parameter(Mandatory = $true, Position = 1)]
        [string] $Name,
        [Parameter(Position = 2)]
        [AllowNull()]
        [AllowEmptyString()]
        [string] $Arguments,
        [Parameter(Position = 3)]
        [AllowNull()]
        [string] $Icon,
        [Parameter(Position = 4)]
        [switch] $Global
    )
    if (-not $script:DokanLifecycle) { throw 'startmenu_shortcut is only supported during installation' }
    Test-DokanScopeMatch ([bool] $Global) 'startmenu_shortcut'
    # Hook $dir can be the current junction; links must point at this candidate generation.
    $DokanCurrentDirectory = [string] $dir
    $DokanCandidateDirectory = [string] $original_dir
    if (-not [string]::IsNullOrWhiteSpace($DokanCurrentDirectory) -and
        -not [string]::IsNullOrWhiteSpace($DokanCandidateDirectory)) {
        $File = $File.Replace($DokanCurrentDirectory, $DokanCandidateDirectory)
        if ($null -ne $Icon) {
            $Icon = $Icon.Replace($DokanCurrentDirectory, $DokanCandidateDirectory)
        }
    }
    [void] (Invoke-DokanHelper @{
        kind = 'start_menu_shortcut'
        target = $File
        name = $Name
        arguments = $Arguments
        icon = $Icon
        global = [bool] $Global
    })
}
# Queue a shim request for native lifecycle staging without creating files here.
function shim {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [string] $Path,
        [Parameter(Position = 1)]
        [bool] $Global = $false,
        [Parameter(Position = 2)]
        [AllowNull()]
        [AllowEmptyString()]
        [string] $Name,
        [Parameter(Position = 3)]
        [AllowNull()]
        [AllowEmptyString()]
        [string] $Arg
    )
    if (-not $script:DokanLifecycle) { throw 'shim is only supported during installation' }
    Test-DokanScopeMatch ([bool] $Global) 'shim'
    $DokanCurrentDirectory = [string] $dir
    $DokanCandidateDirectory = [string] $original_dir
    if (-not [string]::IsNullOrWhiteSpace($DokanCurrentDirectory) -and
        -not [string]::IsNullOrWhiteSpace($DokanCandidateDirectory)) {
        foreach ($DokanSeparator in '\', '/') {
            $DokanPrefix = $DokanCurrentDirectory.TrimEnd('\', '/') + $DokanSeparator
            if ($Path.StartsWith($DokanPrefix, [StringComparison]::OrdinalIgnoreCase)) {
                $Path = Join-Path $DokanCandidateDirectory $Path.Substring($DokanPrefix.Length)
                break
            }
        }
    }
    [void] (Invoke-DokanHelper @{
        kind = 'shim'
        path = $Path
        name = $Name
        arguments = $Arg
        global = [bool] $Global
    })
}
# Acknowledge an owned alias removal request; native lifecycle code performs it.
function rm_shim {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [string] $Name,
        [Parameter(Mandatory = $true, Position = 1)]
        [string] $ShimDir,
        [Parameter(Position = 2)]
        [AllowNull()]
        [AllowEmptyString()]
        [string] $App
    )
    [void] (Invoke-DokanHelper @{
        kind = 'remove_owned_shim'
        root = $ShimDir
        app = $App
        name = $Name
    })
}
# Acknowledge a request to unlink recorded mappings from the old package payload.
# Native removal owns the actual journaled unlink boundary.
function unlink_persist_data {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [Alias('Manifest')]
        [object] $Recipe,
        [Parameter(Mandatory = $true, Position = 1)]
        [Alias('Dir')]
        [string] $RequestedDir
    )
    [void] (Invoke-DokanHelper @{
        kind = 'unlink_persist_data'
        persist = $Recipe.persist
        dir = $RequestedDir
    })
}
# Report portable installation state from the validated per-hook snapshot.
function installed {
    param(
        [Parameter(Position = 0)]
        [string] $app,
        [Parameter(Position = 1)]
        [switch] $global
    )
    $DokanPackageName = ($app -split '/|\\')[-1]
    if ([bool] $global -ne [bool] $script:DokanGlobal) { return $false }
    return $null -ne $script:DokanInstalledVersions[$DokanPackageName]
}
# Resolve an installed package file only beneath its portable current payload.
function Get-AppFilePath {
    param(
        [Parameter(Position = 0)]
        [string] $App,
        [Parameter(Position = 1)]
        [string] $File
    )
    $DokanPackageName = ($App -split '/|\\')[-1]
    if ([string]::IsNullOrWhiteSpace($DokanPackageName) -or
        $null -eq $script:DokanInstalledVersions[$DokanPackageName] -or
        [string]::IsNullOrWhiteSpace($File) -or
        [System.IO.Path]::IsPathRooted($File) -or
        $File -match '[\x00-\x1f\x7f*?:"<>|]' -or
        $File -match '(^|[\\/])\.\.?([\\/]|$)' -or
        $File -match '(^|[\\/])([^\\/]*[ .])([\\/]|$)' -or
        $File -match '(^|[\\/])(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|COM[1-9\u00b9\u00b2\u00b3]|LPT[1-9\u00b9\u00b2\u00b3]) *(\.|[\\/]|$)') {
        return $null
    }

    $DokanPayloads = $script:DokanAppFilePayloads
    if ($null -eq $DokanPayloads -or -not $DokanPayloads.ContainsKey($DokanPackageName)) {
        return $null
    }
    try {
        $DokanCandidate = [System.IO.Path]::GetFullPath($DokanPayloads[$DokanPackageName])
        $DokanParts = $File -split '[\\/]'
        foreach ($DokanPart in $DokanParts) {
            if ([string]::IsNullOrEmpty($DokanPart)) { return $null }
            $DokanCandidate = Join-Path $DokanCandidate $DokanPart
            $DokanItem = Get-Item -LiteralPath $DokanCandidate -ErrorAction Stop
            if (($DokanItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                return $null
            }
        }
        if (-not (Test-Path -LiteralPath $DokanCandidate -PathType Leaf)) { return $null }
        return $DokanCandidate
    } catch {
        return $null
    }
}
# Resolve assets only from an explicitly registered bucket checkout during lifecycle hooks.
function Find-BucketDirectory {
    [CmdletBinding()]
    param(
        [Parameter(Position = 0)]
        [AllowNull()]
        [AllowEmptyString()]
        [string] $Name,
        [switch] $Root
    )
    if ([string]::IsNullOrWhiteSpace($Name)) { $Name = 'main' }
    $DokanFound = Invoke-DokanHelper @{
        kind = 'find_bucket_directory'
        name = $Name
        root = [bool] $Root
    }
    if ($null -eq $DokanFound -or [string]::IsNullOrWhiteSpace([string] $DokanFound)) { return $null }
    return [string] $DokanFound
}
# Resolve optional tools only from validated installed payloads, except PATH Git.
function Get-HelperPath {
    [CmdletBinding()]
    [OutputType([String])]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [ValidateSet('Git', '7zip', 'Lessmsi', 'Innounp', 'Dark', 'Aria2')]
        [String] $Helper
    )
    process {
        switch ($Helper) {
            'Git' {
                $DokanHelperPath = Get-AppFilePath 'git' 'cmd/git.exe'
                if ($null -eq $DokanHelperPath) {
                    try {
                        $DokanHelperCommand = Get-Command git.exe -CommandType Application -ErrorAction Stop |
                            Select-Object -First 1
                        $DokanHelperPath = $DokanHelperCommand.Source
                    } catch {
                        $DokanHelperPath = $null
                    }
                }
            }
            '7zip' { $DokanHelperPath = Get-AppFilePath '7zip' '7z.exe' }
            'Lessmsi' { $DokanHelperPath = Get-AppFilePath 'lessmsi' 'lessmsi.exe' }
            'Innounp' {
                $DokanHelperPath = Get-AppFilePath 'innounp-unicode' 'innounp.exe'
                if ([String]::IsNullOrEmpty($DokanHelperPath)) {
                    $DokanHelperPath = Get-AppFilePath 'innounp' 'innounp.exe'
                }
            }
            'Dark' {
                $DokanHelperPath = Get-AppFilePath 'dark' 'dark.exe'
                if ([String]::IsNullOrEmpty($DokanHelperPath)) {
                    $DokanHelperPath = Get-AppFilePath 'wixtoolset' 'wix.exe'
                }
            }
            'Aria2' { $DokanHelperPath = Get-AppFilePath 'aria2' 'aria2c.exe' }
        }
        if ($null -ne $DokanHelperPath) { $DokanHelperPath }
    }
}
function persistdir($app, $global) { "$(basedir $global)\persist\$app" }
# Replace literal placeholders without evaluating manifest argument text.
function substitute($entity, [Hashtable] $params, [Bool]$regexEscape = $false) {
    if ($null -ne $entity) {
        $newentity = $entity.PSObject.Copy()
        switch ($entity.GetType().Name) {
            'String' {
                $params.Keys | Sort-Object Length -Descending | ForEach-Object {
                    $value = $params[$_]
                    if ($regexEscape -eq $false -or $null -eq $value) {
                        $newentity = $newentity.Replace($_, $value)
                    } else {
                        $newentity = $newentity.Replace($_, [Regex]::Escape($value))
                    }
                }
            }
            'Object[]' {
                $newentity = $entity | ForEach-Object { , (substitute $_ $params $regexEscape) }
            }
            'PSCustomObject' {
                $newentity.PSObject.Properties | ForEach-Object { $_.Value = substitute $_.Value $params $regexEscape }
            }
        }
    }
    return $newentity
}
# Path, string, availability, and architecture utilities adapted from pinned Scoop core.ps1.
function fname($path) { Split-Path $path -Leaf }
function strip_ext($fname) { $fname -replace '\.[^\.]*$', '' }
function strip_filename($path) { $path -replace [regex]::escape((fname $path)) }
function strip_fragment($url) {
    $DokanFragment = (New-Object uri $url).fragment
    if ([string]::IsNullOrEmpty($DokanFragment)) { return $url }
    return $url -replace [regex]::escape($DokanFragment), ''
}
function sanitary_path($path) { return [regex]::replace($path, '[/\\?:*<>|]', '') }
function is_directory([String] $path) {
    return (Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path) -is [System.IO.DirectoryInfo])
}
function Test-CommandAvailable {
    param([String] $Name)
    return [Boolean](Get-Command $Name -ErrorAction Ignore)
}
function Test-GitAvailable {
    return [Boolean](Get-HelperPath -Helper Git)
}
function Test-HelperInstalled {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true, Position = 0, ValueFromPipeline = $true)]
        [ValidateSet('7zip', 'Lessmsi', 'Innounp', 'Dark', 'Aria2')]
        [String] $Helper
    )
    return ![String]::IsNullOrWhiteSpace((Get-HelperPath -Helper $Helper))
}
function file_path($app, $file) {
    return Get-AppFilePath -App $app -File $file
}
function debug($obj) {
    if ((get_config DEBUG $false) -ine 'true' -and $env:SCOOP_DEBUG -ine 'true') {
        return
    }
    Write-Host "DEBUG[$(Get-Date -UFormat %s)] $obj" -ForegroundColor DarkCyan
}
function run($exe, $arg, $msg, $continue_exit_codes) {
    Invoke-ExternalCommand -FilePath $exe -ArgumentList $arg -Activity $msg -ContinueExitCodes $continue_exit_codes
}
function Get-DefaultArchitecture {
    $DokanArch = get_config DEFAULT_ARCHITECTURE
    $DokanSystem = if (${env:ProgramFiles(Arm)}) {
        'arm64'
    } elseif ([System.Environment]::Is64BitOperatingSystem) {
        '64bit'
    } else {
        '32bit'
    }
    if ($null -eq $DokanArch) { return $DokanSystem }
    try { return Format-ArchitectureString $DokanArch } catch { return $DokanSystem }
}
function Format-ArchitectureString($Architecture) {
    if (!$Architecture) { return Get-DefaultArchitecture }
    switch ($Architecture.ToString().ToLowerInvariant()) {
        { @('64bit', '64', 'x64', 'amd64', 'x86_64', 'x86-64') -contains $_ } { return '64bit' }
        { @('32bit', '32', 'x86', 'i386', '386', 'i686') -contains $_ } { return '32bit' }
        { @('arm64', 'arm', 'aarch64') -contains $_ } { return 'arm64' }
        default { throw [System.ArgumentException] "Invalid architecture: '$Architecture'" }
    }
}
# Write UTF-8 without BOM consistently across Windows PowerShell 5.1 and PowerShell 7.
function Out-UTF8File {
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [Alias('Path')]
        [String] $FilePath,
        [Switch] $Append,
        [Switch] $NoNewLine,
        [Parameter(ValueFromPipeline = $true)]
        [AllowNull()]
        [PSObject] $InputObject
    )
    begin {
        $DokanUtf8NoBom = [System.Text.UTF8Encoding]::new($false)
        $DokanTarget = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($FilePath)
        $DokanLines = [System.Collections.Generic.List[string]]::new()
    }
    process {
        if ($null -eq $InputObject) { return }
        if ($InputObject -is [array]) {
            foreach ($DokanItem in $InputObject) {
                $DokanLines.Add([string] $DokanItem)
            }
        } else {
            $DokanLines.Add([string] $InputObject)
        }
    }
    end {
        if ($Append) {
            [System.IO.File]::AppendAllText($DokanTarget, ($DokanLines -join ''), $DokanUtf8NoBom)
        } elseif ($NoNewLine) {
            [System.IO.File]::WriteAllText($DokanTarget, ($DokanLines -join ''), $DokanUtf8NoBom)
        } else {
            [System.IO.File]::WriteAllLines($DokanTarget, $DokanLines.ToArray(), $DokanUtf8NoBom)
        }
    }
}
# Acknowledge owned shortcut removals; native lifecycle code owns actual deletion.
function rm_startmenu_shortcuts {
    param(
        [Parameter(Mandatory = $true, Position = 0)]
        [object] $Manifest,
        [Parameter(Position = 1)]
        [bool] $Global = $false,
        [Parameter(Position = 2)]
        [string] $Arch = $architecture
    )
    Test-DokanScopeMatch ([bool] $Global) 'rm_startmenu_shortcuts'
    $DokanShortcuts = @(arch_specific 'shortcuts' $Manifest $Arch)
    $DokanNames = @()
    foreach ($DokanEntry in $DokanShortcuts) {
        if ($null -ne $DokanEntry -and $DokanEntry.Count -ge 2 -and -not [string]::IsNullOrWhiteSpace([string] $DokanEntry[1])) {
            $DokanNames += [string] $DokanEntry[1]
        }
    }
    [void] (Invoke-DokanHelper @{
        kind = 'remove_owned_shortcuts'
        names = $DokanNames
        global = [bool] $Global
    })
}
