//! Destructive-action confirmation for `chvctl`.
//!
//! Destructive commands require the operator to type the target name on an
//! interactive terminal (`Type the name to confirm`). `--yes` skips the
//! prompt; without a TTY and without `--yes` the command refuses locally
//! before any request is sent. The prompt is written to stderr so machine
//! output on stdout stays clean.

use std::io::{self, BufRead, IsTerminal, Write};

use crate::client::CliError;

/// Confirmation policy threaded through command execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    yes: bool,
    stdin_is_tty: bool,
    scripted_answer: Option<String>,
}

impl Confirmation {
    /// Resolve `--yes` against the process's real stdin TTY state.
    pub fn from_terminal(yes: bool) -> Self {
        Self {
            yes,
            stdin_is_tty: io::stdin().is_terminal(),
            scripted_answer: None,
        }
    }

    /// Safe non-interactive default (used by the legacy `execute` wrappers):
    /// refuses destructive actions unless `--yes` was explicitly requested.
    pub fn non_interactive() -> Self {
        Self {
            yes: false,
            stdin_is_tty: false,
            scripted_answer: None,
        }
    }

    /// Explicit confirmation without a terminal (`--yes`).
    pub fn assume_yes() -> Self {
        Self {
            yes: true,
            stdin_is_tty: false,
            scripted_answer: None,
        }
    }

    /// Test double: behaves like a TTY that supplies `answer` to the prompt.
    pub fn scripted(yes: bool, answer: impl Into<String>) -> Self {
        Self {
            yes,
            stdin_is_tty: true,
            scripted_answer: Some(answer.into()),
        }
    }

    /// Refuse early (before any network/compatibility probe) when the
    /// destructive confirmation could not be answered.
    pub fn ensure_prompt_available(&self, action: &str, target: &str) -> Result<(), CliError> {
        if self.yes || self.stdin_is_tty {
            Ok(())
        } else {
            Err(CliError::Usage(format!(
                "refusing to {action} '{target}': confirmation requires a TTY; \
                 pass --yes to confirm non-interactively"
            )))
        }
    }

    /// Confirm a destructive action against `target` (usually the resource
    /// ID the operator passed on the command line).
    pub fn confirm(&self, action: &str, target: &str) -> Result<(), CliError> {
        self.ensure_prompt_available(action, target)?;
        if self.yes {
            return Ok(());
        }
        if let Some(answer) = &self.scripted_answer {
            return check_answer(action, target, answer);
        }
        let stdin = io::stdin();
        let mut input = stdin.lock();
        let stderr = io::stderr();
        let mut prompt_out = stderr.lock();
        confirm_with_io(action, target, &mut input, &mut prompt_out)
    }
}

/// Testable confirmation prompt over explicit readers/writers.
pub fn confirm_with_io<R: BufRead, W: Write>(
    action: &str,
    target: &str,
    input: &mut R,
    prompt_out: &mut W,
) -> Result<(), CliError> {
    write!(prompt_out, "Type the name to confirm ({target}): ")
        .map_err(|e| CliError::Io(format!("failed to write confirmation prompt: {e}")))?;
    prompt_out
        .flush()
        .map_err(|e| CliError::Io(format!("failed to flush confirmation prompt: {e}")))?;

    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|e| CliError::Io(format!("failed to read confirmation: {e}")))?;
    check_answer(action, target, &answer)
}

fn check_answer(action: &str, target: &str, answer: &str) -> Result<(), CliError> {
    if answer.trim() == target {
        Ok(())
    } else {
        Err(CliError::Usage(format!(
            "confirmation did not match '{target}'; refusing to {action}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn matching_name_is_accepted_and_prompt_says_what_to_type() {
        let mut input = Cursor::new("vm-1\n");
        let mut prompt = Vec::new();
        confirm_with_io("delete VM", "vm-1", &mut input, &mut prompt)
            .expect("matching confirmation succeeds");
        let prompt = String::from_utf8(prompt).expect("prompt is utf8");
        assert!(prompt.contains("Type the name to confirm"), "{prompt}");
        assert!(prompt.contains("vm-1"), "{prompt}");
    }

    #[test]
    fn mismatched_name_is_refused() {
        let mut input = Cursor::new("vm-2\n");
        let mut prompt = Vec::new();
        let error = confirm_with_io("delete VM", "vm-1", &mut input, &mut prompt)
            .expect_err("wrong name must refuse");
        assert!(error.to_string().contains("did not match"), "{error}");
    }

    #[test]
    fn non_tty_without_yes_refuses_before_prompting() {
        let error = Confirmation::non_interactive()
            .confirm("delete VM", "vm-1")
            .expect_err("non-TTY requires --yes");
        let message = error.to_string();
        assert!(
            message.contains("not a TTY") || message.contains("requires a TTY"),
            "{message}"
        );
        assert!(message.contains("--yes"), "{message}");
    }

    #[test]
    fn yes_skips_the_prompt() {
        Confirmation::assume_yes()
            .confirm("delete VM", "vm-1")
            .expect("--yes skips confirmation");
    }

    #[test]
    fn scripted_tty_answer_can_confirm_without_a_real_terminal() {
        Confirmation::scripted(false, "vm-1\n")
            .confirm("delete VM", "vm-1")
            .expect("scripted matching answer");
        let error = Confirmation::scripted(false, "wrong\n")
            .confirm("delete VM", "vm-1")
            .expect_err("scripted mismatch refuses");
        assert!(error.to_string().contains("did not match"), "{error}");
    }
}
