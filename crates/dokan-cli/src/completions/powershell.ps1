
# Delegate package suggestions to Dokan and keep Clap's completions for other arguments.
$dokanCompleter = {
    param($wordToComplete, $commandAst, $cursorPosition)

    $arguments = [System.Collections.Generic.List[string]]::new()
    $activeIndex = -1
    $literal = $true
    foreach ($element in $commandAst.CommandElements | Select-Object -Skip 1) {
        if ($activeIndex -eq -1 -and $element.Extent.StartOffset -ge $cursorPosition) {
            $activeIndex = $arguments.Count
            $arguments.Add('')
        }
        if ($element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
            $value = $element.Value
        } elseif ($element -is [System.Management.Automation.Language.ExpandableStringExpressionAst] -and
                  $element.NestedExpressions.Count -eq 0) {
            $value = $element.Value
        } elseif ($element -is [System.Management.Automation.Language.CommandParameterAst] -and
                  $null -eq $element.Argument) {
            $value = $element.Extent.Text
        } else {
            $literal = $false
            break
        }
        if ($activeIndex -eq -1 -and $element.Extent.EndOffset -ge $cursorPosition) {
            $activeIndex = $arguments.Count
            if ($element.Extent.EndOffset -gt $cursorPosition) {
                $value = $element.Extent.Text.Substring(0, $cursorPosition - $element.Extent.StartOffset).TrimStart([char]39, [char]34)
            }
        }
        $arguments.Add($value)
    }

    if ($literal) {
        if ($activeIndex -eq -1) {
            $activeIndex = $arguments.Count
            $arguments.Add('')
        }
        # Leave argument classification to Clap. Skip unrelated commands and flags.
        if ($arguments[$activeIndex].StartsWith('-') -or
            -not ($arguments -cmatch '^(bucket|cache|cat|cleanup|config|depends|download|hold|home|info|install|list|prefix|reset|search|shim|unhold|uninstall|update|which)$')) {
            & $dokanStaticCompleter $wordToComplete $commandAst $cursorPosition
            return
        }
        try {
            $executable = Get-Command dokan -CommandType Application -ErrorAction Stop | Select-Object -First 1
            $start = [System.Diagnostics.ProcessStartInfo]::new()
            $start.FileName = $executable.Source
            $start.WorkingDirectory = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
            $start.UseShellExecute = $false
            $start.CreateNoWindow = $true
            $start.RedirectStandardOutput = $true
            $start.RedirectStandardError = $true

            # Quote Windows process arguments without evaluating any shell text.
            # Explicit quoting also preserves empty arguments in Windows PowerShell.
            $nativeArguments = @('__complete', '--subcommands', [string]$activeIndex) + $arguments.ToArray()
            $start.Arguments = ($nativeArguments | ForEach-Object {
                '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
            }) -join ' '
            $process = [System.Diagnostics.Process]::Start($start)
            try {
                $errors = $process.StandardError.ReadToEndAsync()
                $output = $process.StandardOutput.ReadToEnd()
                $process.WaitForExit()
                $null = $errors.GetAwaiter().GetResult()
                if ($process.ExitCode -eq 0 -and $output.Trim() -ne '__dokan_fallback') {
                    foreach ($name in $output -split '\r?\n') {
                        if ($name.Length -eq 0) { continue }
                        $insert = $name
                        if ($name -match '[\s''"`$;&|(){}<>]') {
                            $insert = "'" + $name.Replace("'", "''") + "'"
                        }
                        [System.Management.Automation.CompletionResult]::new(
                            $insert, $name, [System.Management.Automation.CompletionResultType]::ParameterValue, $name)
                    }
                    return
                }
            } finally {
                $process.Dispose()
            }
        } catch {
            # Static completions remain available when the executable cannot be queried.
        }
    }
    & $dokanStaticCompleter $wordToComplete $commandAst $cursorPosition
}.GetNewClosure()

Register-ArgumentCompleter -Native -CommandName 'dokan' -ScriptBlock $dokanCompleter
