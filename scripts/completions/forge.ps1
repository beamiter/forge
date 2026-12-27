# PowerShell argument completion for forge

Register-ArgumentCompleter -Native -CommandName forge -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)

    $start = $cursorPosition - $wordToComplete.Length
    $words = @($commandAst.CommandElements |
        Where-Object { $_.Extent.EndOffset -le $start } |
        ForEach-Object {
            if ($_ -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
                $_.Value
            } else {
                $_.Extent.Text
            }
        })
    $previous = if ($words.Count -ge 2) { $words[-1] } else { '' }

    $prefix = ''
    if ($wordToComplete -cmatch '^(--(?:inspect|restore)-window=)') {
        $prefix = $Matches[1]
    }
    if ($prefix -or $previous -cin '--restore-window', '--inspect-window') {
        if ($words -ccontains '--' -or $words -ccontains '-e' -or $words -ccontains '--execute') {
            return
        }
        $exe = Get-Command forge -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($exe) {
            & $exe.Source --list-windows --ids 2>$null |
                Where-Object { $_ -cmatch '^[0-9]+-[0-9]+(-[0-9]+)?$' } |
                ForEach-Object {
                    $id = "$prefix$_"
                    if ($id.StartsWith($wordToComplete, [StringComparison]::Ordinal)) {
                        [System.Management.Automation.CompletionResult]::new($id, $id, 'ParameterValue', $id)
                    }
                }
        }
        return
    }

    $values = switch ($previous) {
        '--mode' { @('shell', 'block', 'unified', 'chat'); break }
        '--shell-integration' { @('bash', 'zsh', 'fish', 'pwsh'); break }
        '--generate-completion' { @('bash', 'zsh', 'fish', 'pwsh'); break }
        '--completion' { @('bash', 'zsh', 'fish', 'pwsh'); break }
        default {
            @(
                '-h', '--help', '-V', '--version',
                '-c', '--config', '-d', '--working-directory',
                '-e', '--execute', '--mode', '--no-restore', '--safe-mode', '--ide', '--terminal',
                '--list-windows', '--inspect-window', '--restore-window', '--doctor', '--check-config'
                if ($words -cnotcontains '--json' -and $words -cnotcontains '--ids') { '--ids', '--json' }
                '--restore-config-backup', '--config-path', '--init-config',
                '--print-default-config', '--shell-integration',
                '--generate-completion', '--completion'
            )
        }
    }

    $values |
        Where-Object { $_ -like "$wordToComplete*" } |
        ForEach-Object {
            [System.Management.Automation.CompletionResult]::new(
                $_, $_, 'ParameterValue', $_
            )
        }
}
