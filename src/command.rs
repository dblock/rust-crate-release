use crate::{Error, Result};
use std::io::{Seek, Write};
use std::path::Path;
use std::process::{Command, Output};

pub fn run(root: &Path, program: &str, args: &[&str]) -> Result<Output> {
    run_with_env(root, program, args, &[])
}

pub fn run_with_env(
    root: &Path,
    program: &str,
    args: &[&str],
    environment: &[(&str, &str)],
) -> Result<Output> {
    run_with_env_and_remove(root, program, args, environment, &[])
}

thread_local! {
    static SOURCE_DATE_EPOCH: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Sets `SOURCE_DATE_EPOCH` for every build and package command that this thread starts.
pub(crate) struct SourceDate(Option<i64>);

impl SourceDate {
    pub(crate) fn set(epoch: i64) -> Self {
        Self(SOURCE_DATE_EPOCH.replace(Some(epoch)))
    }
}

impl Drop for SourceDate {
    fn drop(&mut self) {
        SOURCE_DATE_EPOCH.set(self.0);
    }
}

pub(crate) fn apply_source_date(command: &mut Command) {
    if let Some(epoch) = SOURCE_DATE_EPOCH.get() {
        command.env("SOURCE_DATE_EPOCH", epoch.to_string());
    }
}

pub fn run_with_env_and_remove(
    root: &Path,
    program: &str,
    args: &[&str],
    environment: &[(&str, &str)],
    remove: &[&str],
) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(args).current_dir(root);
    for name in remove {
        command.env_remove(name);
    }
    apply_source_date(&mut command);
    command.envs(environment.iter().copied());
    finish(program, command)
}

/// Runs a command that reads `input`, which can be longer than a command line.
pub(crate) fn run_with_input(
    root: &Path,
    program: &str,
    args: &[&str],
    input: &str,
) -> Result<Output> {
    // A file cannot block a command that writes output before it has read everything.
    let mut file = tempfile::tempfile()?;
    file.write_all(input.as_bytes())?;
    file.rewind()?;
    let mut command = Command::new(program);
    command.args(args).current_dir(root).stdin(file);
    apply_source_date(&mut command);
    finish(program, command)
}

#[cfg(test)]
thread_local! {
    /// The number of commands that this thread has run.
    pub(crate) static COMMANDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn finish(program: &str, mut command: Command) -> Result<Output> {
    #[cfg(test)]
    COMMANDS.set(COMMANDS.get() + 1);
    let output = command.env("GIT_TERMINAL_PROMPT", "0").output()?;
    if !output.status.success() {
        return Err(Error::invalid(format!(
            "{program} failed ({}):\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output)
}

pub fn text(output: Output) -> Result<String> {
    String::from_utf8(output.stdout)
        .map(|value| value.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|_| Error::invalid("command output must be UTF-8"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn failed_children_preserve_both_output_channels() {
        let temporary = tempfile::tempdir().unwrap();
        let error = run(
            temporary.path(),
            "sh",
            &[
                "-c",
                "printf 'test stdout\\n'; printf 'test stderr\\n' >&2; exit 1",
            ],
        )
        .unwrap_err();
        assert!(error.to_string().contains("test stdout"));
        assert!(error.to_string().contains("test stderr"));
    }

    #[test]
    fn commands_get_the_source_date_only_while_it_is_set() {
        let date = || {
            let mut command = Command::new("cargo");
            apply_source_date(&mut command);
            command
                .get_envs()
                .find(|(name, _)| *name == "SOURCE_DATE_EPOCH")
                .and_then(|(_, value)| value.map(|value| value.to_owned()))
        };
        let outer = SourceDate::set(1);
        {
            let _inner = SourceDate::set(2);
            assert_eq!(date(), Some("2".into()));
        }
        assert_eq!(date(), Some("1".into()));
        drop(outer);
        assert_eq!(date(), None);
    }
}
