# fish completion for forge

function __forge_window_ids
    for arg in (commandline -opc)
        if contains -- "$arg" -- -e --execute
            return
        end
    end
    command forge --list-windows --ids 2>/dev/null | string match -r '^[0-9]+-[0-9]+(?:-[0-9]+)?$'
end

complete -c forge -s h -l help -d 'Show command help'
complete -c forge -s V -l version -d 'Show version'
complete -c forge -s c -l config -r -F -d 'Use an alternate config file'
complete -c forge -s d -l working-directory -r -a '(__fish_complete_directories)' -d 'Start in a directory'
complete -c forge -s e -l execute -r -a '(__fish_complete_command)' -d 'Run a command instead of the configured shell'
complete -c forge -l mode -r -a 'shell block unified chat' -d 'Override terminal presentation'
complete -c forge -l no-restore -d 'Start a fresh persistable workspace'
complete -c forge -l safe-mode -d 'Use isolated VTE defaults without persistence'
complete -c forge -l list-windows -d 'List saved windows by ID'
complete -c forge -l ids -n 'not contains -- --json (commandline -opc)' -d 'Print one saved window ID per line with --list-windows'
complete -c forge -l inspect-window -x -k -a '(__forge_window_ids)' -d 'Inspect saved tabs and panes without restoring'
complete -c forge -l layouts -n 'contains -- --json (commandline -opc); and string match -qr "^--inspect-window(=|\$)" -- (commandline -opc)' -d 'Include anonymous pane trees in JSON'
complete -c forge -l restore-window -x -k -a '(__forge_window_ids)' -d 'Restore a saved window by ID'
complete -c forge -l restore-tab -x -d 'Start on a tab of the restored window (1-based)'
complete -c forge -l doctor -d 'Run headless environment diagnostics'
complete -c forge -l json -n 'not contains -- --ids (commandline -opc)' -d 'Format diagnostics or saved windows as JSON'
complete -c forge -l check-config -F -d 'Validate configuration'
complete -c forge -l restore-config-backup -d 'Restore the newest valid config backup'
complete -c forge -l config-path -d 'Print the effective config path'
complete -c forge -l init-config -d 'Create a documented config if absent'
complete -c forge -l print-default-config -d 'Print the bundled example config'
complete -c forge -l shell-integration -r -a 'bash zsh fish pwsh' -d 'Print shell integration'
complete -c forge -l generate-completion -r -a 'bash zsh fish pwsh' -d 'Print command completion'
complete -c forge -l completion -r -a 'bash zsh fish pwsh' -d 'Alias for --generate-completion'
complete -c forge -l ide -d 'Open the native Vim9 IDE for a project directory or file'
complete -c forge -l terminal -r -a '(__fish_complete_directories)' -d 'Start a fresh Shell with Vim in the terminal'
