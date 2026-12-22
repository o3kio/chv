//! Shell completion script generation (`chvctl completion bash|zsh|fish`).

use clap::{CommandFactory, ValueEnum};
use clap_complete::Shell;

use crate::cli::Cli;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl From<CompletionShell> for Shell {
    fn from(value: CompletionShell) -> Self {
        match value {
            CompletionShell::Bash => Shell::Bash,
            CompletionShell::Zsh => Shell::Zsh,
            CompletionShell::Fish => Shell::Fish,
        }
    }
}

/// Render the completion script for `shell` into a string.
pub fn render(shell: CompletionShell) -> String {
    let mut command = Cli::command();
    let mut out = Vec::new();
    clap_complete::generate(Shell::from(shell), &mut command, "chvctl", &mut out);
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bash_completion_is_generated() {
        let script = render(CompletionShell::Bash);
        assert!(script.contains("_chvctl"), "bash script names the function");
        assert!(
            script.contains("completion"),
            "bash script covers subcommands"
        );
        assert!(script.contains("vm"), "bash script covers the vm group");
    }

    #[test]
    fn zsh_completion_is_generated() {
        let script = render(CompletionShell::Zsh);
        assert!(script.contains("#compdef chvctl"), "zsh script header");
        assert!(script.contains("vm"), "zsh script covers the vm group");
    }

    #[test]
    fn fish_completion_is_generated() {
        let script = render(CompletionShell::Fish);
        assert!(script.contains("complete -c chvctl"), "fish completions");
        assert!(script.contains("vm"), "fish script covers the vm group");
    }
}
