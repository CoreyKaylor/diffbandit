//! Shell completion scripts and `usage.jdx.dev` KDL spec (`diffbandit completions <target>`).

const FISH: &str = include_str!("../completions/diffbandit.fish");
const BASH: &str = include_str!("../completions/diffbandit.bash");
const ZSH: &str = include_str!("../completions/_diffbandit");
const USAGE_KDL: &str = include_str!("../completions/diffbandit.usage.kdl");

pub const COMPLETIONS_USAGE: &str = "\
usage: diffbandit completions <TARGET>

Print a shell completion script or usage.jdx.dev KDL specification to stdout.

Targets:
  fish    Native Fish shell completion script
  bash    Native Bash shell completion script
  zsh     Native Zsh shell completion script
  usage   usage.jdx.dev KDL specification (for `usage generate completion`)

Examples:
  diffbandit completions fish > ~/.config/fish/completions/diffbandit.fish
  diffbandit completions zsh  > \"${fpath[1]}/_diffbandit\"
  diffbandit completions bash > ~/.local/share/bash-completion/completions/diffbandit
  usage generate completion fish diffbandit --usage-cmd \"diffbandit completions usage\" > ~/.config/fish/completions/diffbandit.fish
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionTarget {
    Fish,
    Bash,
    Zsh,
    Usage,
}

impl CompletionTarget {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "fish" => Some(Self::Fish),
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "usage" => Some(Self::Usage),
            _ => None,
        }
    }

    pub fn script(self) -> &'static str {
        match self {
            Self::Fish => FISH,
            Self::Bash => BASH,
            Self::Zsh => ZSH,
            Self::Usage => USAGE_KDL,
        }
    }
}

/// Entry point invoked from `main()` for `diffbandit completions <TARGET>`.
pub fn run_cli(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("-h" | "--help") => {
            print!("{COMPLETIONS_USAGE}");
            0
        }
        None => {
            eprintln!("diffbandit completions: missing target (expected: fish, bash, zsh, or usage)");
            eprintln!("Run `diffbandit completions --help` for usage.");
            2
        }
        Some(target) if args.len() == 1 => match CompletionTarget::parse(target) {
            Some(t) => {
                print!("{}", t.script());
                0
            }
            None => {
                eprintln!(
                    "diffbandit completions: unknown target {target:?} (expected: fish, bash, zsh, or usage)"
                );
                eprintln!("Run `diffbandit completions --help` for usage.");
                2
            }
        },
        Some(_) => {
            if args.iter().any(|a| a == "-h" || a == "--help") {
                print!("{COMPLETIONS_USAGE}");
                return 0;
            }
            eprintln!("diffbandit completions: expected a single target (fish, bash, zsh, or usage)");
            eprintln!("Run `diffbandit completions --help` for usage.");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_targets() {
        assert_eq!(CompletionTarget::parse("fish"), Some(CompletionTarget::Fish));
        assert_eq!(CompletionTarget::parse("bash"), Some(CompletionTarget::Bash));
        assert_eq!(CompletionTarget::parse("zsh"), Some(CompletionTarget::Zsh));
        assert_eq!(
            CompletionTarget::parse("usage"),
            Some(CompletionTarget::Usage)
        );
        assert_eq!(CompletionTarget::parse("unknown"), None);
    }

    #[test]
    fn run_cli_exit_codes() {
        assert_eq!(run_cli(&["fish".into()]), 0);
        assert_eq!(run_cli(&["bash".into()]), 0);
        assert_eq!(run_cli(&["zsh".into()]), 0);
        assert_eq!(run_cli(&["usage".into()]), 0);
        assert_eq!(run_cli(&["--help".into()]), 0);
        assert_eq!(run_cli(&["-h".into()]), 0);
        assert_eq!(run_cli(&[]), 2);
        assert_eq!(run_cli(&["tcsh".into()]), 2);
        assert_eq!(run_cli(&["fish".into(), "extra".into()]), 2);
    }

    #[test]
    fn all_subcommands_present_in_every_completion() {
        let subcommands = [
            "review",
            "compare",
            "show",
            "log",
            "pr",
            "reflog",
            "ops",
            "diff",
            "folder",
            "edit",
            "merge",
            "pager",
            "ext-diff",
            "completions",
        ];
        for (name, content) in [
            ("fish", FISH),
            ("bash", BASH),
            ("zsh", ZSH),
            ("usage", USAGE_KDL),
        ] {
            for cmd in subcommands {
                assert!(
                    content.contains(cmd),
                    "{name} completion is missing subcommand {cmd:?}"
                );
            }
        }
    }

    #[test]
    fn core_flags_present_in_every_completion() {
        let flags = [
            "staged",
            "cached",
            "direct",
            "renderer",
            "cells",
            "kitty",
            "cell-wedges",
            "p3",
            "srgb",
            "cell-px",
            "theme",
            "transparent",
            "no-transparent",
            "list-themes",
            "fold",
            "fold-context",
            "ignore-whitespace",
            "review-stdout",
            "review-out",
            "review-format",
            "dark",
            "light",
            "width",
            "context",
            "full",
            "smart",
            "no-smart",
            "moves",
            "no-moves",
            "syntax",
            "no-syntax",
            "color",
            "no-color",
            "tab-width",
            "paging",
            "side-by-side",
        ];
        for (name, content) in [
            ("fish", FISH),
            ("bash", BASH),
            ("zsh", ZSH),
            ("usage", USAGE_KDL),
        ] {
            for flag in flags {
                assert!(
                    content.contains(flag),
                    "{name} completion is missing flag {flag:?}"
                );
            }
        }
    }
}
