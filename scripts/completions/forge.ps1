# PowerShell argument completion for forge

Register-ArgumentCompleter -Native -CommandName forge -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)

    $words = @($commandAst.CommandElements | ForEach-Object { $_.Extent.Text })
    $previous = if ($words.Count -ge 2) { $words[-2] } else { '' }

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
                '--list-windows', '--inspect-window', '--restore-window', '--doctor', '--json', '--check-config',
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
