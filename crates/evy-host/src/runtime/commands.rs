//! The text of Pi's `shellCommandPrefix` setting (`commands.pi_setting`), which Pi's bash tool
//! puts before every command, joined by one newline: the command then runs with the owner's
//! `HOME` and `PATH`, without Pi's own variables, and carrying this launch's mark
//! ([`super::process`]), which lets Pi's stop end what the command leaves running. Pi applies it
//! after EVY's hook and the ACP event, so those only ever carry the model's own command.
//!
//! Every value is one shell word, and every step ends the command (status 126) when it fails,
//! including when the mark file the descriptor holds does not hold this launch's value. Pi runs
//! commands in bash (EVY never sets its `shellPath`), whose `${!PREFIX@}` lists the variables to
//! unset by prefix. A variable name that is not a plain name gives no prefix, and a launch
//! without one does not start.

use anyhow::{Result, ensure};

use super::native_tools::CommandEnvironment;
use super::process::shell_word;

/// What goes before a command under `environment`, without the newline Pi puts after it.
pub(crate) fn prefix(environment: &CommandEnvironment) -> Result<String> {
    let mark = &environment.mark;
    let names = (environment.unset.iter())
        .chain(environment.unset_prefixes.iter())
        .chain(environment.set.keys())
        .chain([&mark.variable]);
    for name in names {
        ensure!(plain_name(name), "{name:?} is not a plain variable name");
    }
    let mut steps = Vec::new();
    if !environment.unset.is_empty() {
        steps.push(format!("unset {}", environment.unset.join(" ")));
    }
    for prefix in &environment.unset_prefixes {
        steps.push(format!("unset ${{!{prefix}@}}"));
    }
    let exported: Vec<String> = (environment.set.iter())
        .chain([(&mark.variable, &mark.value)])
        .map(|(name, value)| format!("{name}={}", shell_word(value)))
        .collect();
    steps.push(format!("export {}", exported.join(" ")));
    let lines: Vec<String> = (steps.iter())
        .map(|step| format!("{step} || exit 126\n"))
        .collect();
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
    use std::collections::BTreeMap;
    use std::process::Command;

    use super::*;
    use crate::runtime::process::MarkPlace;

    fn environment(dir: &std::path::Path) -> CommandEnvironment {
        let mark = MarkPlace {
            path: dir.join("commands.mark"),
            variable: "EVY_COMMAND_MARK".to_owned(),
        }
        .create()
        .unwrap();
        CommandEnvironment {
            set: BTreeMap::from([
                (
                    "HOME".to_owned(),
                    dir.join("it's \"home\" $X").display().to_string(),
                ),
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            ]),
            unset: vec!["EVY_HOOK_TOKEN".to_owned()],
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
            .env("EVY_HOOK_TOKEN", "token")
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
        ended(&format!("readonly HOME\n{command}"));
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
    fn a_prefixed_command_runs_with_the_owners_environment_and_the_mark() {
        let dir = tempfile::tempdir().unwrap();
        let environment = environment(dir.path());
        let prefix = prefix(&environment).unwrap();
        let command = "printf '%s|' \"$HOME\" \"$PATH\" \"${PI_SECRET-}\" \"${PI_OTHER-}\" \
                       \"${EVY_HOOK_TOKEN-}\" \"$KEPT\" \"$EVY_COMMAND_MARK\"; \
                       test -e /dev/fd/9 && printf marked";
        let mark = &environment.mark;
        assert_eq!(
            run(&prefixed(&prefix, command)),
            format!(
                "{}|/usr/bin:/bin||||kept|{}|marked",
                environment.set["HOME"], mark.value
            )
        );
    }

    #[test]
    fn a_name_that_is_not_plain_gives_no_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let mut environment = environment(dir.path());
        let name = "A;rm -rf /";
        environment.unset.push(name.to_owned());
        let error = prefix(&environment).unwrap_err().to_string();
        assert!(error.contains(name), "{error}");
    }
}
