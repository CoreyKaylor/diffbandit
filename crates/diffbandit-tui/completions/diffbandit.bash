# Bash shell completions for diffbandit
# Install:
#   diffbandit completions bash > ~/.local/share/bash-completion/completions/diffbandit
#
# Or with usage (https://usage.jdx.dev/):
#   usage generate completion bash diffbandit --usage-cmd "diffbandit completions usage" > ~/.local/share/bash-completion/completions/diffbandit

_diffbandit_vcs_revs() {
    if git rev-parse --git-dir >/dev/null 2>&1; then
        git for-each-ref --format='%(refname:short)' refs/heads refs/remotes refs/tags 2>/dev/null
        printf 'HEAD\n'
    elif [ -d .jj ] && command -v jj >/dev/null 2>&1; then
        jj bookmark list -T 'name ++ "\n"' 2>/dev/null
    elif [ -d .hg ] && command -v hg >/dev/null 2>&1; then
        hg bookmarks -q 2>/dev/null
        hg branches -q 2>/dev/null
        hg tags -q 2>/dev/null
    fi
}

_diffbandit_complete_revs() {
    local cur="$1"
    local revs prefix rhs
    revs="$(_diffbandit_vcs_revs)"
    if [[ "$cur" == *"..."* ]]; then
        prefix="${cur%%...*}..."
        rhs="${cur#*...}"
        COMPREPLY=( $(compgen -W "$revs" -P "$prefix" -- "$rhs") )
    elif [[ "$cur" == *".."* ]]; then
        prefix="${cur%%..*}.."
        rhs="${cur#*..}"
        COMPREPLY=( $(compgen -W "$revs" -P "$prefix" -- "$rhs") )
    else
        COMPREPLY=( $(compgen -W "$revs" -- "$cur") )
    fi
}

_diffbandit() {
    local cur prev words cword
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"

    local subcommands="review compare show log pr reflog ops diff folder edit merge pager ext-diff completions"
    local themes="dark light terminal nvim catppuccin-mocha catppuccin-latte tokyo-night gruvbox-dark gruvbox-light nord rose-pine kanagawa dracula one-dark"
    local tui_opts="--renderer --cells --kitty --cell-wedges --p3 --srgb --cell-px --theme --transparent --no-transparent --fold --condensed --fold-context -U -b --ignore-whitespace --review-stdout --review-out --review-format -h --help"
    local top_opts="--staged --cached --direct --list-themes -V --version $tui_opts"
    local pager_opts="--dark --light --theme --transparent --no-transparent -w --width --renderer --kitty --cells -U --context --full --smart --no-smart --moves --no-moves --syntax --no-syntax --color --no-color --tab-width --tabs -b --ignore-whitespace --paging --side-by-side --compact -h --help"

    # Find active subcommand (ignoring leading flags and their values)
    local subcmd=""
    local i=1 skip=0
    while [ "$i" -lt "$COMP_CWORD" ]; do
        if [ "$skip" -eq 1 ]; then
            skip=0
            i=$((i + 1))
            continue
        fi
        case "${COMP_WORDS[i]}" in
            --renderer|--cell-px|--theme|--fold-context|-U|--review-out|--review-format|-w|--width|--context|--tab-width|--tabs|--color|--paging)
                skip=1
                ;;
            --)
                break
                ;;
            -*)
                ;;
            review|compare|show|log|pr|reflog|ops|diff|folder|edit|merge|pager|ext-diff|completions)
                subcmd="${COMP_WORDS[i]}"
                break
                ;;
            *)
                break
                ;;
        esac
        i=$((i + 1))
    done

    # Handle --flag=value forms
    case "$cur" in
        --renderer=*)
            COMPREPLY=( $(compgen -W "auto kitty cells" -P "--renderer=" -- "${cur#--renderer=}") )
            return 0
            ;;
        --color=*)
            COMPREPLY=( $(compgen -W "always auto never" -P "--color=" -- "${cur#--color=}") )
            return 0
            ;;
        --paging=*)
            COMPREPLY=( $(compgen -W "never" -P "--paging=" -- "${cur#--paging=}") )
            return 0
            ;;
        --theme=*)
            COMPREPLY=( $(compgen -W "$themes" -P "--theme=" -- "${cur#--theme=}") )
            return 0
            ;;
        --review-format=*)
            COMPREPLY=( $(compgen -W "markdown compact json" -P "--review-format=" -- "${cur#--review-format=}") )
            return 0
            ;;
    esac

    # Handle value-taking flags
    case "$prev" in
        --renderer)
            COMPREPLY=( $(compgen -W "auto kitty cells" -- "$cur") )
            return 0
            ;;
        --theme)
            COMPREPLY=( $(compgen -W "$themes" -- "$cur") $(compgen -f -- "$cur") )
            return 0
            ;;
        --review-format)
            COMPREPLY=( $(compgen -W "markdown compact json" -- "$cur") )
            return 0
            ;;
        --review-out)
            COMPREPLY=( $(compgen -f -- "$cur") )
            return 0
            ;;
        --color)
            COMPREPLY=( $(compgen -W "always auto never" -- "$cur") )
            return 0
            ;;
        --paging)
            COMPREPLY=( $(compgen -W "never" -- "$cur") )
            return 0
            ;;
        --cell-px|--fold-context|-U|-w|--width|--context|--tab-width|--tabs)
            return 0
            ;;
    esac

    case "$subcmd" in
        "")
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$top_opts" -- "$cur") )
            else
                local revs
                revs="$(_diffbandit_vcs_revs)"
                if [[ "$cur" == *".."* ]]; then
                    _diffbandit_complete_revs "$cur"
                else
                    COMPREPLY=( $(compgen -W "$subcommands $revs" -- "$cur") )
                fi
            fi
            ;;
        review|compare)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "--direct $tui_opts" -- "$cur") )
            else
                _diffbandit_complete_revs "$cur"
            fi
            ;;
        show)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$tui_opts" -- "$cur") )
            else
                _diffbandit_complete_revs "$cur"
            fi
            ;;
        log|pr|reflog|ops)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$tui_opts" -- "$cur") )
            fi
            ;;
        diff|edit)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$tui_opts" -- "$cur") )
            else
                COMPREPLY=( $(compgen -f -- "$cur") )
            fi
            ;;
        folder)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$tui_opts" -- "$cur") )
            else
                COMPREPLY=( $(compgen -d -- "$cur") )
            fi
            ;;
        merge)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$tui_opts" -- "$cur") )
            else
                local conflicts=""
                if git rev-parse --git-dir >/dev/null 2>&1; then
                    conflicts="$(git diff --name-only --diff-filter=U 2>/dev/null)"
                fi
                COMPREPLY=( $(compgen -W "$conflicts" -- "$cur") $(compgen -f -- "$cur") )
            fi
            ;;
        pager)
            COMPREPLY=( $(compgen -W "$pager_opts" -- "$cur") )
            ;;
        ext-diff)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$pager_opts" -- "$cur") )
            else
                COMPREPLY=( $(compgen -f -- "$cur") )
            fi
            ;;
        completions)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "-h --help" -- "$cur") )
            else
                COMPREPLY=( $(compgen -W "fish bash zsh usage" -- "$cur") )
            fi
            ;;
    esac
    return 0
}

complete -F _diffbandit diffbandit
