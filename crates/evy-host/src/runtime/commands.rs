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
//! unset by prefix. A variable name that is not a plain name gives no prefix, and a launch
//! without one does not start.

use anyhow::{Result, ensure};

use super::marks::shell_word;
use super::native_tools::CommandEnvironment;

/// What goes before a command under `environment`, without the newline Pi puts after it.
pub(crate) fn prefix(environment: &CommandEnvironment) -> Result<String> {
    let mark = &environment.mark;
    let (path, owner_path) = &environment.path;
    for name in (environment.unset_prefixes.iter()).chain([path, &mark.variable]) {
        ensure!(plain_name(name), "{name:?} is not a plain variable name");
    }
    let mut lines: Vec<String> = (environment.unset_prefixes.iter())
        .map(|prefix| format!("unset ${{!{prefix}@}} || exit 126\n"))
        .collect();
    lines.push(format!(
        "export {path}={} || exit 126\n",
        shell_word(owner_path)
    ));
    let text = format!("{}{}", lines.concat(), mark.prefix);
    Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
}

fn plain_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::runtime::marks::MarkPlace;

    fn environment(dir: &std::path::Path) -> CommandEnvironment {
        let mark = MarkPlace {
            path: dir.join("commands.mark"),
            variable: "EVY_COMMAND_MARK".to_owned(),
        }
        .create()
        .unwrap();
        CommandEnvironment {
            path: (
                "PATH".to_owned(),
                "/it's \"bin\" $X:/usr/bin:/bin".to_owned(),
            ),
            unset_prefixes: vec!["PI_".to_owned()],
            mark,
        }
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
        let environment = environment(dir.path());
        let prefix = prefix(&environment).unwrap();
        let command = prefixed(&prefix, "printf ran");
        let mark = dir.path().join("commands.mark");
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
        let environment = environment(dir.path());
        let prefix = prefix(&environment).unwrap();
        let command = "printf '%s|' \"$PATH\" \"${PI_SECRET-}\" \"${PI_OTHER-}\" \
                       \"$KEPT\" \"$EVY_COMMAND_MARK\"; \
                       test -e /dev/fd/9 && printf marked";
        let mark = &environment.mark;
        assert_eq!(
            run(&prefixed(&prefix, command)),
            format!("{}|||kept|{}|marked", environment.path.1, mark.value)
        );
    }

    #[test]
    fn a_name_that_is_not_plain_gives_no_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let mut environment = environment(dir.path());
        let name = "A;rm -rf /";
        environment.unset_prefixes.push(name.to_owned());
        let error = prefix(&environment).unwrap_err().to_string();
        assert!(error.contains(name), "{error}");
    }
}
