# bash completion for forge

_forge()
{
    local current previous
    current="${COMP_WORDS[COMP_CWORD]}"
    previous="${COMP_WORDS[COMP_CWORD-1]}"

    if [[ "${COMP_WORDS[1]}" == --terminal && COMP_CWORD -gt 1 ]]; then
        mapfile -t COMPREPLY < <(compgen -d -- "${current}")
        compopt -o filenames
        return
    fi

    local formats="--ids --json" child=0 inspect=0 json=0 layouts="" i word
    for (( i=1; i<COMP_CWORD; ++i )); do
        # Readline can retain quotes in COMP_WORDS. Never evaluate them.
        word="${COMP_WORDS[i]//[\"\'\\]/}"
        case "$word" in
            --|-e|--execute) child=1; break ;;
            --inspect-window|--inspect-window=*) inspect=1 ;;
            --json) formats=""; json=1 ;;
            --ids) formats="" ;;
        esac
    done

    # Bash normally splits '=' into a separate word. Some completion
    # frameworks keep --option=value together. Return only the missing part.
    local option="$previous" prefix="" value="$current" id
    if [[ "$current" == --inspect-window=* || "$current" == --restore-window=* || "$current" == --restore-tab=* ]]; then
        option="${current%%=*}"
        prefix="$option="
        value="${current#*=}"
    elif [[ "$previous" == = && COMP_CWORD -ge 3 ]]; then
        option="${COMP_WORDS[COMP_CWORD-2]}"
    elif [[ "$current" == = ]]; then
        value=""
    fi

    if [[ "$option" == --restore-tab ]]; then
        # Tab numbers depend on the inspected layout. Tab completion must
        # never decode a snapshot or offer names from the working directory.
        COMPREPLY=()
        compopt +o default +o bashdefault 2>/dev/null || :
        return
    fi

    if [[ "$option" == --inspect-window || "$option" == --restore-window ]]; then
        COMPREPLY=()
        compopt +o default +o bashdefault 2>/dev/null || :
        compopt -o nosort 2>/dev/null || :
        (( child )) && return
        while IFS= read -r id; do
            if [[ $id =~ ^[0-9]+-[0-9]+(-[0-9]+)?$ && $id == "$value"* ]]; then
                COMPREPLY+=("$prefix$id")
            fi
        done < <(command forge --list-windows --ids 2>/dev/null)
        return
    fi

    case "${previous}" in
        -c|--config|--check-config)
            COMPREPLY=($(compgen -f -- "${current}"))
            return
            ;;
        -d|--working-directory)
            COMPREPLY=($(compgen -d -- "${current}"))
            return
            ;;
        --mode)
            COMPREPLY=($(compgen -W "shell block unified chat" -- "${current}"))
            return
            ;;
        --shell-integration|--generate-completion|--completion)
            COMPREPLY=($(compgen -W "bash zsh fish pwsh" -- "${current}"))
            return
            ;;
        -e|--execute)
            COMPREPLY=($(compgen -c -- "${current}"))
            return
            ;;
    esac

    case "${current}" in
        --mode=*)
            local value="${current#*=}"
            COMPREPLY=($(compgen -W "shell block unified chat" -- "${value}"))
            COMPREPLY=("${COMPREPLY[@]/#/--mode=}")
            return
            ;;
        --shell-integration=*|--generate-completion=*|--completion=*)
            local prefix="${current%%=*}="
            local value="${current#*=}"
            COMPREPLY=($(compgen -W "bash zsh fish pwsh" -- "${value}"))
            COMPREPLY=("${COMPREPLY[@]/#/${prefix}}")
            return
            ;;
        --config=*|--check-config=*|--working-directory=*)
            local prefix="${current%%=*}="
            local value="${current#*=}"
            COMPREPLY=($(compgen -f -- "${value}"))
            COMPREPLY=("${COMPREPLY[@]/#/${prefix}}")
            return
            ;;
    esac

    if (( inspect && json && !child )); then
        layouts="--layouts"
    fi
    local options="
        -h --help -V --version
        -c --config -d --working-directory -e --execute
        --mode --no-restore --safe-mode --ide --terminal
        --list-windows $formats --inspect-window $layouts --restore-window --restore-tab --doctor --check-config --restore-config-backup
        --config-path --init-config --print-default-config
        --shell-integration --generate-completion --completion
    "
    COMPREPLY=($(compgen -W "${options}" -- "${current}"))
}

complete -o bashdefault -o default -F _forge forge
