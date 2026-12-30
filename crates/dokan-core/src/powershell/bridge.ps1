param([string] $BootstrapPath)

# Transport errors terminate the worker. Recipe error handling uses Continue.
$ErrorActionPreference = 'Stop'
$DokanUtf8 = New-Object System.Text.UTF8Encoding($false, $true)
# Legacy console formatting can split surrogate pairs. Keep control UTF-8 strict
# while console encoding replaces invalid display fragments instead of throwing.
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$DokanRoot = Split-Path -Parent $BootstrapPath
$DokanBootstrap = [IO.File]::ReadAllText($BootstrapPath, $DokanUtf8) | ConvertFrom-Json
. (Join-Path $PSScriptRoot 'compat.ps1')
$script:DokanShowHookStatus = [bool] $DokanBootstrap.show_hook_status
$script:DokanCaptureHookOutput = $false
$script:DokanHookOutputUnits = 0
$script:DokanHookOutputFrames = 0
$script:DokanHookOutputTruncated = $false

# Hook status stays on the control pipe, separate from captured recipe output.
function Write-DokanHookStatus([bool] $Running) {
    Write-DokanFrame @{ type = 'hook'; id = $script:DokanActiveId; running = $Running }
}

function Read-DokanFrame {
    $ErrorActionPreference = 'Stop'
    $DokanLength = $script:DokanReader.ReadUInt32()
    if ($DokanLength -eq 0 -or $DokanLength -gt 65536) { throw 'Invalid control frame length' }
    $DokanBytes = $script:DokanReader.ReadBytes([int] $DokanLength)
    if ($DokanBytes.Length -ne $DokanLength) { throw 'Incomplete control frame' }
    return ($script:DokanUtf8.GetString($DokanBytes) | ConvertFrom-Json -ErrorAction Stop)
}

function Write-DokanFrame($DokanFrame) {
    $ErrorActionPreference = 'Stop'
    $DokanBytes = $script:DokanUtf8.GetBytes(($DokanFrame | ConvertTo-Json -Compress -Depth 10 -ErrorAction Stop))
    if ($DokanBytes.Length -eq 0 -or $DokanBytes.Length -gt 65536) { throw 'Invalid control frame length' }
    $script:DokanWriter.Write([uint32] $DokanBytes.Length)
    $script:DokanWriter.Write($DokanBytes)
    $script:DokanWriter.Flush()
}

# Native helper replies are correlated with the active phase and serviced one at a time.
function Invoke-DokanHelper($Action) {
    $script:DokanHelperId++
    if ($script:DokanHelperId -gt 256) { throw 'Too many helper requests' }
    Write-DokanFrame @{ type = 'helper'; id = $script:DokanActiveId; call_id = $script:DokanHelperId; action = $Action }
    $DokanReply = Read-DokanFrame
    if ($DokanReply.type -ne 'helper_reply' -or $DokanReply.id -ne $script:DokanActiveId -or $DokanReply.call_id -ne $script:DokanHelperId) { throw 'Invalid helper reply' }
    if ($null -ne $DokanReply.error) { throw [string] $DokanReply.error }
    return $DokanReply.value
}

# Limits leave room for worst-case JSON escaping inside a 64 KiB frame.
# Keep complete UTF-16 pairs and latch truncation across fields of one frame.
function Limit-DokanText([string] $DokanText, [int] $DokanLimit) {
    if ($DokanText.Length -le $DokanLimit) { return $DokanText }
    $script:DokanTextTruncated = $true
    if ($DokanLimit -le 0) { return '' }
    $DokanEnd = $DokanLimit
    if ([char]::IsHighSurrogate($DokanText[$DokanEnd - 1])) { $DokanEnd-- }
    return $DokanText.Substring(0, $DokanEnd)
}

function Write-DokanMessage([string] $DokanLevel, [string] $DokanText) {
    $ErrorActionPreference = 'Stop'
    $script:DokanTextTruncated = $false
    $DokanBoundedText = Limit-DokanText $DokanText 8192
    Write-DokanFrame @{ type = 'message'
        id = $script:DokanActiveId
        level = $DokanLevel
        text = $DokanBoundedText
        truncated = $script:DokanTextTruncated }
}

function ConvertTo-DokanErrorRecord([System.Management.Automation.ErrorRecord] $DokanError) {
    $ErrorActionPreference = 'Stop'
    $script:DokanTextTruncated = $false
    $DokanPosition = $null
    if ($null -ne $DokanError.InvocationInfo) {
        $DokanInvocation = $DokanError.InvocationInfo
        $DokanPosition = @{
            script = if ($DokanInvocation.ScriptName) { Limit-DokanText $DokanInvocation.ScriptName 1024 } else { $null }
            line = if ($DokanInvocation.ScriptLineNumber -gt 0) { $DokanInvocation.ScriptLineNumber } else { $null }
            column = if ($DokanInvocation.OffsetInLine -gt 0) { $DokanInvocation.OffsetInLine } else { $null }
        }
    }
    $DokanProjection = @{
        message = Limit-DokanText $DokanError.ToString() 4096
        exception_type = Limit-DokanText $DokanError.Exception.GetType().FullName 256
        error_id = Limit-DokanText $DokanError.FullyQualifiedErrorId 512
        category = Limit-DokanText ([string] $DokanError.CategoryInfo.Category) 128
        position = $DokanPosition
        stack_trace = if ($DokanError.ScriptStackTrace) { Limit-DokanText $DokanError.ScriptStackTrace 2048 } else { $null }
    }
    $DokanProjection.truncated = $script:DokanTextTruncated
    return $DokanProjection
}

function Write-DokanErrorRecord([System.Management.Automation.ErrorRecord] $DokanError) {
    $ErrorActionPreference = 'Stop'
    Write-DokanFrame @{ type = 'error'
        id = $script:DokanActiveId
        error = ConvertTo-DokanErrorRecord $DokanError }
}

function Invoke-DokanOperation($DokanContext, $DokanSource) {
    $script:DokanShortcutFolder = $DokanBootstrap.shortcut_folder
    $script:DokanLifecycle = [bool] $DokanBootstrap.lifecycle
    $app = $DokanContext.app
    $version = $DokanSource.version
    $architecture = $DokanContext.architecture
    $global = [bool] $DokanContext.global
    $script:DokanGlobal = $global
    $cmd = $DokanContext.cmd
    $manifest = $DokanSource
    $dir = $DokanContext.dir
    $original_dir = $DokanContext.original_dir
    $persist_dir = $DokanContext.persist_dir
    $appDir = $DokanContext.app_dir
    $bucket = $DokanContext.bucket
    $url = $DokanContext.url
    $fname = $DokanContext.filenames
    $install = $DokanContext.install_info
    $scoopdir = $DokanContext.scoop_dir
    $globaldir = $DokanContext.global_dir
    $cachedir = $DokanContext.cache_dir
    $bucketsdir = Join-Path $scoopdir 'buckets'
    $configFile = $DokanContext.config_file
    $scoopConfig = $DokanContext.config
    $script:DokanInstalledVersions = @{}
    foreach ($DokanInstalled in $DokanContext.installed_versions.PSObject.Properties) {
        $script:DokanInstalledVersions[$DokanInstalled.Name] = [string] $DokanInstalled.Value
    }
    $ErrorActionPreference = 'Continue'
    $DokanLastId = 0
    while ($true) {
        $DokanRequest = Read-DokanFrame
        if ($DokanRequest.id -ne ($DokanLastId + 1)) { throw 'Invalid request ID' }
        $DokanLastId = $DokanRequest.id
        if ($DokanRequest.type -eq 'shutdown') {
            Write-DokanFrame @{ type = 'bye'
                id = $DokanRequest.id }
            return
        }
        if ($DokanRequest.type -notin @('run', 'environment', 'notes')) { throw 'Unexpected control request' }
        $DokanPhase = [IO.File]::ReadAllText((Join-Path $script:DokanRoot 'phase.json'), $script:DokanUtf8) | ConvertFrom-Json -ErrorAction Stop
        $dir = $DokanPhase.dir
        $script:DokanAppFilePayloads = @{}
        foreach ($DokanPayload in $DokanPhase.app_file_payloads.PSObject.Properties) {
            $script:DokanAppFilePayloads[$DokanPayload.Name] = [string] $DokanPayload.Value
        }
        foreach ($DokanProperty in $DokanPhase.environment.PSObject.Properties) {
            [Environment]::SetEnvironmentVariable($DokanProperty.Name, $DokanProperty.Value, 'Process')
        }
        $script:DokanActiveId = $DokanRequest.id
        $script:DokanHelperId = 0
        try {
            if ($DokanRequest.type -eq 'notes') {
                $DokanNotes = ''
                if ($manifest.notes) {
                    $DokanNotes = $ExecutionContext.InvokeCommand.ExpandString(($manifest.notes -join "`r`n"))
                }
                $script:DokanTextTruncated = $false
                $DokanNotes = Limit-DokanText $DokanNotes 8192
                Write-DokanFrame @{
                    type = 'notes'
                    id = $DokanRequest.id
                    text = $DokanNotes
                    truncated = $script:DokanTextTruncated
                }
                continue
            }
            if ($DokanRequest.type -eq 'environment') {
                $DokanPaths = @(arch_specific 'env_add_path' $manifest $architecture)
                foreach ($DokanPath in @($DokanPaths | Where-Object { $null -ne $_ })) {
                    $env:PATH = [IO.Path]::Combine($dir, [string] $DokanPath) + ';' + $env:PATH
                }
                $DokanEnvironment = @{}
                $DokanValues = arch_specific 'env_set' $manifest $architecture
                if ($null -ne $DokanValues) {
                    foreach ($DokanProperty in ($DokanValues.PSObject.Properties | Sort-Object Name)) {
                        $DokanName = $DokanProperty.Name
                        $DokanValue = $ExecutionContext.InvokeCommand.ExpandString([string] $DokanProperty.Value)
                        $DokanEnvironment[$DokanName] = $DokanValue
                        [Environment]::SetEnvironmentVariable($DokanName, $DokanValue, 'Process')
                    }
                }
                $DokanBytes = $script:DokanUtf8.GetBytes((ConvertTo-Json -InputObject $DokanEnvironment -Compress -Depth 10 -ErrorAction Stop))
                if ($DokanBytes.Length -gt 1048576) { throw 'Environment exceeds 1 MiB' }
                [IO.File]::WriteAllBytes((Join-Path $script:DokanRoot 'environment.json'), $DokanBytes)
                Write-DokanFrame @{ type = 'complete'
                    id = $DokanRequest.id }
                continue
            }
            $DokanHookErrors = @()
            $DokanTerminatingError = $null
            $script:DokanCaptureHookOutput = [bool] $DokanRequest.capture_output
            $script:DokanActivePhase = [string] $DokanRequest.phase
            try {
                if ($DokanRequest.phase -in @('installer', 'uninstaller')) {
                    Invoke-Installer -Path $dir -Name $fname -Manifest $manifest -ProcessorArchitecture $architecture -AppName $app -Global:$global -Uninstall:($DokanRequest.phase -eq 'uninstaller') -ErrorVariable DokanHookErrors
                } else {
                    Invoke-HookScript -HookType $DokanRequest.phase -Manifest $manifest -ProcessorArchitecture $architecture -ErrorVariable DokanHookErrors
                }
            } catch {
                $DokanTerminatingError = $_
            } finally {
                $script:DokanActivePhase = $null
            }
            foreach ($DokanHookError in $DokanHookErrors) {
                if ($DokanHookError -is [System.Management.Automation.ErrorRecord] -and
                    ($null -eq $DokanTerminatingError -or
                        ![object]::ReferenceEquals($DokanHookError.Exception, $DokanTerminatingError.Exception))) {
                    Write-DokanErrorRecord $DokanHookError
                }
            }
            if ($null -ne $DokanTerminatingError) { throw $DokanTerminatingError }
            $DokanUnavailable = @($DokanHookErrors | Where-Object { $_.CategoryInfo.Reason -eq 'CommandNotFoundException' })
            if ($DokanUnavailable.Count -gt 0) {
                throw $DokanUnavailable[0]
            }
            $DokanSnapshot = ConvertTo-Json -InputObject $manifest -Depth 100 -Compress -WarningAction Stop -ErrorAction Stop
            $DokanBytes = $script:DokanUtf8.GetBytes($DokanSnapshot)
            if ($DokanBytes.Length -gt 1048576) { throw 'Effective manifest exceeds 1 MiB' }
            [IO.File]::WriteAllBytes((Join-Path $script:DokanRoot 'effective.json'), $DokanBytes)
            Write-DokanFrame @{ type = 'complete'
                id = $DokanRequest.id }
        } catch {
            $DokanFailure = ConvertTo-DokanErrorRecord $_
            Write-DokanFrame @{ type = 'failed'
                id = $DokanRequest.id
                error = $DokanFailure }
            Write-Error -ErrorRecord $_ -ErrorAction Continue
            return
        }
    }
}

$DokanPipe = New-Object IO.Pipes.NamedPipeClientStream('.', $DokanBootstrap.pipe, [IO.Pipes.PipeDirection]::InOut)
try {
    $DokanPipe.Connect(15000)
    $DokanReader = New-Object IO.BinaryReader($DokanPipe, $DokanUtf8, $true)
    $DokanWriter = New-Object IO.BinaryWriter($DokanPipe, $DokanUtf8, $true)
    Write-DokanFrame @{ type = 'hello'
        protocol = 1
        nonce = $DokanBootstrap.nonce
        edition = $PSVersionTable.PSEdition
        version = $PSVersionTable.PSVersion.ToString()
        pointer_bits = [IntPtr]::Size * 8 }
    $DokanManifest = [IO.File]::ReadAllText((Join-Path $DokanRoot 'manifest.json'), $DokanUtf8) | ConvertFrom-Json -ErrorAction Stop
    Invoke-DokanOperation $DokanBootstrap.context $DokanManifest
} finally {
    $DokanPipe.Dispose()
}
