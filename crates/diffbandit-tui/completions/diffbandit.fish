# Fish shell completions for diffbandit
# Install:
#   diffbandit completions fish > ~/.config/fish/completions/diffbandit.fish
#
# Or with usage (https://usage.jdx.dev/):
#   usage generate completion fish diffbandit --usage-cmd "diffbandit completions usage" > ~/.config/fish/completions/diffbandit.fish

function __diffbandit_subcommand
    set -l tokens (commandline -opc)
    set -e tokens[1]
    set -l skip_next 0
    for tok in $tokens
        if test $skip_next -eq 1
            set skip_next 0
            continue
        end
        switch $tok
            case --renderer --cell-px --theme --fold-context -U --review-out --review-format -w --width --context --tab-width --tabs --color --paging
                set skip_next 1
            case --
                return
            case '-*'
                continue
            case review compare show log pr reflog ops diff folder edit merge pager ext-diff completions
                echo $tok
                return
            case '*'
                return
        end
    end
end

function __diffbandit_needs_command
    test -z (__diffbandit_subcommand)
end

function __diffbandit_using_command
    set -l cmd (__diffbandit_subcommand)
    contains -- $cmd $argv
end

function __diffbandit_vcs_revs
    if git rev-parse --git-dir >/dev/null 2>&1
        git for-each-ref --format='%(refname:short)%09Branch' refs/heads 2>/dev/null
        git for-each-ref --format='%(refname:short)%09Remote branch' refs/remotes 2>/dev/null
        git for-each-ref --format='%(refname:short)%09Tag' refs/tags 2>/dev/null
        git log -n 20 --format='%h%09%s' 2>/dev/null
        printf 'HEAD\tCurrent commit\n'
    else if test -d .jj; and command -q jj
        jj bookmark list -T 'name ++ "\tBookmark\n"' 2>/dev/null
        jj log --no-graph -r 'ancestors(@, 20)' -T 'change_id.shortest(8) ++ "\t" ++ description.first_line() ++ "\n"' 2>/dev/null
    else if test -d .hg; and command -q hg
        hg bookmarks -q 2>/dev/null | while read -l item
            printf '%s\tBookmark\n' $item
        end
        hg branches -q 2>/dev/null | while read -l item
            printf '%s\tBranch\n' $item
        end
        hg tags -q 2>/dev/null | while read -l item
            printf '%s\tTag\n' $item
        end
    end
end

function __diffbandit_vcs_range_revs
    set -l cur (commandline -ct)
    if set -l m (string match -r '^(.*?\.\.\.?)(.*)$' -- $cur)
        set -l prefix $m[2]
        for line in (__diffbandit_vcs_revs)
            printf '%s%s\n' $prefix $line
        end
    else
        __diffbandit_vcs_revs
    end
end

function __diffbandit_conflicted_files
    if git rev-parse --git-dir >/dev/null 2>&1
        git diff --name-only --diff-filter=U 2>/dev/null | while read -l item
            printf '%s\tConflicted file\n' $item
        end
    else if test -d .jj; and command -q jj
        jj resolve --list 2>/dev/null | while read -l item _rest
            printf '%s\tConflicted file\n' $item
        end
    end
end

function __diffbandit_renderer_modes
    printf 'auto\tAuto-detect Kitty Graphics or cells\n'
    printf 'kitty\tForce Kitty Graphics bezier ribbons\n'
    printf 'cells\tForce Unicode cell connectors\n'
end

function __diffbandit_color_modes
    printf 'always\tAlways emit ANSI colors\n'
    printf 'auto\tAuto-detect ANSI color support\n'
    printf 'never\tDisable ANSI colors\n'
end

function __diffbandit_review_formats
    printf 'markdown\tRich Markdown with quoted code snippets\n'
    printf 'compact\tConcise one-line-per-comment Markdown\n'
    printf 'json\tStructured JSON payload\n'
end

function __diffbandit_themes
    printf 'dark\tCatppuccin Mocha-inspired dark theme (default)\n'
    printf 'light\tGitHub-inspired light theme\n'
    printf 'terminal\tDerive colors live from your terminal palette (OSC 10/11/4)\n'
    printf 'nvim\tReuse diffbandit.nvim cached Neovim colorscheme\n'
    printf 'catppuccin-mocha\tCatppuccin Mocha\n'
    printf 'catppuccin-latte\tCatppuccin Latte (light)\n'
    printf 'tokyo-night\tTokyo Night\n'
    printf 'gruvbox-dark\tGruvbox Dark\n'
    printf 'gruvbox-light\tGruvbox Light\n'
    printf 'nord\tNord\n'
    printf 'rose-pine\tRosé Pine\n'
    printf 'kanagawa\tKanagawa Wave\n'
    printf 'dracula\tDracula\n'
    printf 'one-dark\tAtom One Dark\n'
end

# Disable file completions by default; subcommands re-enable as appropriate
complete -c diffbandit -f

# Subcommands
complete -c diffbandit -n __diffbandit_needs_command -a review -d "Review local changes & export comments for agents"
complete -c diffbandit -n __diffbandit_needs_command -a compare -d "Compare working tree against merge-base (or BASE)"
complete -c diffbandit -n __diffbandit_needs_command -a show -d "Review a single commit"
complete -c diffbandit -n __diffbandit_needs_command -a log -d "Open commit/change graph browser"
complete -c diffbandit -n __diffbandit_needs_command -a pr -d "Open GitHub PR browser or review PR #NUMBER (via gh)"
complete -c diffbandit -n __diffbandit_needs_command -a reflog -d "Open Git reflog time machine"
complete -c diffbandit -n __diffbandit_needs_command -a ops -d "Open Jujutsu operation log (time machine)"
complete -c diffbandit -n __diffbandit_needs_command -a diff -d "Compare two files or folders directly (no repo needed)"
complete -c diffbandit -n __diffbandit_needs_command -a folder -d "Compare two folders recursively"
complete -c diffbandit -n __diffbandit_needs_command -a edit -d "Editable file/folder diff (right side editable; jj split)"
complete -c diffbandit -n __diffbandit_needs_command -a merge -d "Open 3-way merge for a conflicted file or explicit files"
complete -c diffbandit -n __diffbandit_needs_command -a pager -d "ANSI + Kitty ribbon pager for Lazygit / git diff (stdin)"
complete -c diffbandit -n __diffbandit_needs_command -a ext-diff -d "GIT_EXTERNAL_DIFF renderer for Lazygit / git diff"
complete -c diffbandit -n __diffbandit_needs_command -a completions -d "Print shell completion script or usage.jdx.dev KDL spec"

# Top-level flags and revision/range arguments
complete -c diffbandit -n __diffbandit_needs_command -l staged -d "Staged changes only"
complete -c diffbandit -n __diffbandit_needs_command -l cached -d "Staged changes only (alias for --staged)"
complete -c diffbandit -n __diffbandit_needs_command -s V -l version -d "Show version"
complete -c diffbandit -n __diffbandit_needs_command -a "(__diffbandit_vcs_range_revs)"

# TUI options (top-level and TUI subcommands)
set -l __diffbandit_tui_cond "__diffbandit_needs_command; or __diffbandit_using_command review compare show log pr reflog ops diff folder edit merge"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l renderer -x -a "(__diffbandit_renderer_modes)" -d "Connector renderer mode"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l cells -d "Force Unicode cell connectors, rails, wedges & half-block minimaps"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l kitty -d "Force Kitty Graphics protocol bezier ribbons & pixel minimaps"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l cell-wedges -d "Use Powerline cell-fill diagonal wedges in cell mode"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l p3 -d "Force Display P3 Kitty image colorspace"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l srgb -d "Force sRGB Kitty image colorspace"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l cell-px -x -d "Override measured terminal cell pixel size (e.g. 18x36)"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l theme -x -a "(__diffbandit_themes)" -d "Color theme preset, terminal, nvim, or custom theme path"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l transparent -d "Use terminal's native background color (toggle live with gzt)"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l no-transparent -d "Force opaque theme background"
complete -c diffbandit -n __diffbandit_needs_command -l list-themes -d "Print available built-in and custom themes and exit"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l fold -d "Start in condensed view (fold unchanged lines outside hunks)"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l condensed -d "Start in condensed view (alias for --fold)"
complete -c diffbandit -n "$__diffbandit_tui_cond" -s U -l fold-context -x -d "Start folded with N context lines around each hunk (default 3)"
complete -c diffbandit -n "$__diffbandit_tui_cond" -s b -l ignore-whitespace -d "Ignore whitespace-only differences"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l review-stdout -d "Print exported local review comments to stdout on exit"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l review-out -r -F -d "Default output file for local review comment export"
complete -c diffbandit -n "$__diffbandit_tui_cond" -l review-format -x -a "(__diffbandit_review_formats)" -d "Export format for local review comments"
complete -c diffbandit -n "$__diffbandit_tui_cond" -s h -l help -d "Show help message"

# Subcommand-specific options and arguments
complete -c diffbandit -n "__diffbandit_using_command review" -l direct -d "Compare directly with BASE instead of merge-base"
complete -c diffbandit -n "__diffbandit_using_command review" -a "(__diffbandit_vcs_revs)"
complete -c diffbandit -n "__diffbandit_using_command compare" -l direct -d "Compare directly with BASE instead of merge-base"
complete -c diffbandit -n "__diffbandit_using_command compare" -a "(__diffbandit_vcs_revs)"

complete -c diffbandit -n "__diffbandit_using_command show" -a "(__diffbandit_vcs_revs)"

complete -c diffbandit -n "__diffbandit_using_command diff edit" -F

complete -c diffbandit -n "__diffbandit_using_command folder" -a "(__fish_complete_directories)"

complete -c diffbandit -n "__diffbandit_using_command merge" -a "(__diffbandit_conflicted_files)" -F

# Pager & ext-diff options
set -l __diffbandit_pager_cond "__diffbandit_using_command pager ext-diff"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l dark -d "Use dark color palette"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l light -d "Use light color palette"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l theme -x -a "(__diffbandit_themes)" -d "Color theme preset, terminal, nvim, or custom theme path"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l transparent -d "Use terminal's native background color"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l no-transparent -d "Force opaque header background"
complete -c diffbandit -n "$__diffbandit_pager_cond" -s w -l width -x -d "Output width in columns"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l renderer -x -a "(__diffbandit_renderer_modes)" -d "Connector renderer mode"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l kitty -d "Force Kitty Graphics bezier ribbons"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l cells -d "Force Unicode cell connectors"
complete -c diffbandit -n "$__diffbandit_pager_cond" -s U -l context -x -d "Unchanged context lines around hunks (default 3)"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l full -d "Show full file without folding unchanged lines"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l smart -d "Force structured & lockfile Smart Diff"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l no-smart -d "Disable structured & lockfile Smart Diff"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l moves -d "Enable within-file moved-block detection"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l no-moves -d "Disable within-file moved-block detection"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l syntax -d "Enable syntax highlighting"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l no-syntax -d "Disable syntax highlighting"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l color -x -a "(__diffbandit_color_modes)" -d "Control ANSI color output"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l no-color -d "Disable ANSI colors"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l tab-width -x -d "Tab expansion width (default 4)"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l tabs -x -d "Tab expansion width (alias for --tab-width)"
complete -c diffbandit -n "$__diffbandit_pager_cond" -s b -l ignore-whitespace -d "Ignore whitespace differences"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l paging -x -a "never" -d "Delta compatibility flag (always non-paging)"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l side-by-side -d "Delta compatibility flag (always side-by-side)"
complete -c diffbandit -n "$__diffbandit_pager_cond" -l compact -d "Compact output compatibility flag"
complete -c diffbandit -n "$__diffbandit_pager_cond" -s h -l help -d "Show help message"
complete -c diffbandit -n "__diffbandit_using_command ext-diff" -F

# completions subcommand
set -l __diffbandit_comp_cond "__diffbandit_using_command completions; and not __fish_seen_subcommand_from fish bash zsh usage"
complete -c diffbandit -n "__diffbandit_using_command completions" -s h -l help -d "Show help message"
complete -c diffbandit -n "$__diffbandit_comp_cond" -a fish -d "Fish shell completion script"
complete -c diffbandit -n "$__diffbandit_comp_cond" -a bash -d "Bash shell completion script"
complete -c diffbandit -n "$__diffbandit_comp_cond" -a zsh -d "Zsh shell completion script"
complete -c diffbandit -n "$__diffbandit_comp_cond" -a usage -d "usage.jdx.dev KDL specification"
