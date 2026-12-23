//! The text of Pi's `shellCommandPrefix` setting (`commands.pi_setting`), which Pi's bash tool
//! puts before every command, joined by one newline. Pi itself already runs with the owner's `HOME`
//! and this launch's mark (`runtimes/pi/start-pi.sh`), so the prefix does only what Pi's own
//! environment cannot:
//!
//! - it unsets Pi's variables: Pi needs `PI_CODING_AGENT_DIR` and adds more for each command;
//! - it sets the owner's `PATH` again, because Pi puts its own `agent/bin` in front of it;
//! - it opens the mark file ([`super::marks`]), which finds the programs whose environment macOS
//!   hides.
//!
//! Pi applies it after EVY's hook and the ACP event, so those only ever carry the model's own
//! command.
//!
//! Every value is one shell word, and every step ends the command (status 126) when it fails,
//! including when the mark file the descriptor holds does not hold this launch's value. Pi runs
//! commands in bash (EVY never sets its `shellPath`), whose `${!PREFIX@}` lists the variables to
//! unset by prefix. The catalog holds only plain variable names (`Catalog::validate`).

use super::marks::{CommandMark, shell_word};
use super::native_tools;

/// What goes before a command that runs with `owner_path` and `mark`, without the newline Pi puts
/// after it.
pub(crate) fn prefix(owner_path: &str, mark: &CommandMark) -> String {
    let rules = native_tools::commands();
    let mut lines: Vec<String> = (rules.pi_prefixes.iter())
        .map(|prefix| format!("unset ${{!{prefix}@}} || exit 126\n"))
        .collect();
    lines.push(format!(
        "export {}={} || exit 126\n",
        rules.path,
        shell_word(owner_path)
    ));
    let text = format!("{}{}", lines.concat(), mark.prefix);
    text.strip_suffix('\n').unwrap_or(&text).to_owned()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    const OWNER_PATH: &str = "/it's \"bin\" $X:/usr/bin:/bin";

    fn mark(dir: &std::path::Path) -> CommandMark {
        native_tools::command_marks_in(dir).create().unwrap()
    }

    fn prefixed(prefix: &str, command: &str) -> String {
        format!("{prefix}\n{command}")
    }

    /// Runs `script` in bash with the runtime's variables, and no program to find on `PATH`.
    fn shell(script: &str) -> std::process::Output {
        Command::new("/bin/bash")
            .arg("-c")
            .arg(script)
            .env("PI_SECRET", "runtime's")
            .env("PI_OTHER", "x")
            .env("KEPT", "kept")
            .env("PATH", "/nonexistent")
            .output()
            .unwrap()
    }

    fn run(script: &str) -> String {
        let output = shell(script);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// A setup step that fails, or a mark file that holds anything but this
    /// launch's value, ends the command before it runs.
    #[test]
    fn a_failed_step_or_another_mark_ends_the_command_before_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = prefix(OWNER_PATH, &mark(dir.path()));
        let command = prefixed(&prefix, "printf ran");
        let mark = native_tools::command_marks_in(dir.path()).path;
        let ended = |script: &str| {
            let output = shell(script);
            assert_eq!(output.status.code(), Some(126), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
        };
        ended(&format!("readonly PATH\n{command}"));
        ended(&format!("readonly PI_SECRET\n{command}"));
        let value = std::fs::read_to_string(&mark).unwrap();
        for other in [
            "another launch".to_owned(),
            format!("{value}\n"),
            format!("{value}\nmore"),
            format!(" {value}"),
        ] {
            std::fs::write(&mark, other).unwrap();
            ended(&command);
        }
        std::fs::write(&mark, value).unwrap();
        assert_eq!(run(&command), "ran");
    }

    #[test]
    fn a_prefixed_command_runs_with_the_owners_path_without_pis_variables_and_holds_the_mark() {
        let dir = tempfile::tempdir().unwrap();
        let mark = mark(dir.path());
        let prefix = prefix(OWNER_PATH, &mark);
        let command = "printf '%s|' \"$PATH\" \"${PI_SECRET-}\" \"${PI_OTHER-}\" \
                       \"$KEPT\" \"$EVY_COMMAND_MARK\"; \
                       test -e /dev/fd/9 && printf marked";
        assert_eq!(
            run(&prefixed(&prefix, command)),
            format!("{}|||kept|{}|marked", OWNER_PATH, mark.value)
        );
    }
}
