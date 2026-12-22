//! The text EVY puts before a command it allows: the hook overwrites the command with it, so the
//! runtime's own shell runs the owner's command with the owner's `HOME` and `PATH`, without the
//! runtime's own variables, and carrying this launch's mark ([`super::process`]), which lets
//! the runtime's stop end what the command leaves running.
//!
//! Every value is one shell word, and every step ends the command (status 126) when it fails,
//! including when the mark file the descriptor holds does not hold this launch's value. The
//! steps are POSIX `sh` but one: unsetting variables by prefix needs bash's `${!PREFIX@}` or
//! zsh's `unset -m`, since POSIX `sh` can only list names by parsing `set` or `export -p`, whose
//! values may span lines. So a prefix to unset makes the shell having to be bash or zsh a step of
//! its own: Hermes runs a background command in the owner's login shell, zsh by default on macOS.
//! Each shell's form is behind `eval`, so the other shell never parses it. A variable name that
//! is not a plain name, or a launch with no mark, gives no prefix: the command is denied rather
//! than run unmarked. The original command follows the prefix unchanged after a newline. The
//! facts, the digest, the audit and what the owner is shown are the original command's;
//! [`shown`] strips exactly the prefix issued for a call and nothing that only looks like it.

use super::native_tools::CommandEnvironment;
use super::process::shell_word;

/// What goes before a command under `environment`, ending with a newline.
pub(crate) fn prefix(environment: &CommandEnvironment) -> Option<String> {
    let mark = environment.mark.as_ref()?;
    let names = (environment.unset.iter())
        .chain(environment.unset_prefixes.iter())
        .chain(environment.set.keys())
        .chain([&mark.variable]);
    if !names.into_iter().all(|name| plain_name(name)) {
        return None;
    }
    let mut steps = Vec::new();
    if !environment.unset.is_empty() {
        steps.push(format!("unset {}", environment.unset.join(" ")));
    }
    if !environment.unset_prefixes.is_empty() {
        steps.push("[ -n \"${BASH_VERSION-}${ZSH_VERSION-}\" ]".to_owned());
    }
    for prefix in &environment.unset_prefixes {
        steps.push(format!(
            "eval 'if [ -n \"${{ZSH_VERSION-}}\" ]; then unset -m \"{prefix}*\"; \
             [ -z \"${{(k)parameters[(I){prefix}*]}}\" ]; else unset ${{!{prefix}@}}; fi'"
        ));
    }
    let exported: Vec<String> = (environment.set.iter())
        .chain([(&mark.variable, &mark.value)])
        .map(|(name, value)| format!("{name}={}", shell_word(value)))
        .collect();
    steps.push(format!("export {}", exported.join(" ")));
    let lines: Vec<String> = (steps.iter())
        .map(|step| format!("{step} || exit 126\n"))
        .collect();
    Some(format!("{}{}", lines.concat(), mark.prefix))
}

/// `command` as the runtime runs it after `prefix`.
pub(crate) fn prefixed(prefix: &str, command: &str) -> String {
    format!("{prefix}{command}")
}

/// The command the model wrote, of `sent`, the command run after `prefix`.
pub(crate) fn original<'a>(sent: &'a str, prefix: &str) -> &'a str {
    sent.strip_prefix(prefix).unwrap_or(sent)
}

/// What the owner is shown of `text`, which may show `sent`, the command run after `prefix`:
/// without `prefix` where it starts with exactly it, and with the command the model wrote
/// wherever it quotes `sent` exactly. `None` when it does neither.
pub(crate) fn shown(text: &str, prefix: &str, sent: &str) -> Option<String> {
    let stripped = text.strip_prefix(prefix);
    if stripped.is_none() && !text.contains(sent) {
        return None;
    }
    Some(
        stripped
            .unwrap_or(text)
            .replace(sent, original(sent, prefix)),
    )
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
            mark: Some(mark),
        }
    }

    /// Runs `script` in bash with the runtime's variables, and no program to find on `PATH`.
    fn shell(script: &str) -> std::process::Output {
        shell_in("/bin/bash", script)
    }

    fn shell_in(program: &str, script: &str) -> std::process::Output {
        Command::new(program)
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

    /// Only unsetting variables by prefix needs bash or zsh: in a POSIX `sh` that is neither,
    /// the prefix runs the command when there is no prefix to unset, and ends it when there is.
    #[test]
    fn only_a_prefix_to_unset_needs_bash_or_zsh() {
        let dir = tempfile::tempdir().unwrap();
        let mut environment = environment(dir.path());
        let posix = |environment: &CommandEnvironment| {
            let command = prefixed(&prefix(environment).unwrap(), "printf ran");
            Command::new("/bin/dash")
                .arg("-c")
                .arg(command)
                .output()
                .unwrap()
        };
        let ended = posix(&environment);
        assert_eq!(ended.status.code(), Some(126), "{ended:?}");
        assert!(ended.stdout.is_empty(), "{ended:?}");
        environment.unset_prefixes.clear();
        let ran = posix(&environment);
        assert!(ran.status.success(), "{ran:?}");
        assert_eq!(ran.stdout, b"ran");
    }

    fn runs_with_the_owners_environment_and_the_mark(program: &str) {
        let dir = tempfile::tempdir().unwrap();
        let environment = environment(dir.path());
        let prefix = prefix(&environment).unwrap();
        let command = "printf '%s|' \"$HOME\" \"$PATH\" \"${PI_SECRET-}\" \"${PI_OTHER-}\" \
                       \"${EVY_HOOK_TOKEN-}\" \"$KEPT\" \"$EVY_COMMAND_MARK\"; \
                       test -e /dev/fd/9 && printf marked";
        let mark = environment.mark.as_ref().unwrap();
        let output = shell_in(program, &prefixed(&prefix, command));
        assert!(output.status.success(), "{program}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "{}|/usr/bin:/bin||||kept|{}|marked",
                environment.set["HOME"], mark.value
            ),
            "{program}"
        );
    }

    #[test]
    fn a_prefixed_command_runs_with_the_owners_environment_and_the_mark_in_bash() {
        runs_with_the_owners_environment_and_the_mark("/bin/bash");
    }

    /// zsh is the owner's login shell by default on macOS, where Hermes runs a background
    /// command in it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_prefixed_command_runs_with_the_owners_environment_and_the_mark_in_zsh() {
        runs_with_the_owners_environment_and_the_mark("/bin/zsh");
    }

    #[test]
    fn the_original_command_follows_unchanged_and_only_the_exact_prefix_is_stripped() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = prefix(&environment(dir.path())).unwrap();
        let command = "echo 'a\nb'";
        let sent = prefixed(&prefix, command);
        assert!(sent.ends_with(&format!("\n{command}")));
        assert_eq!(shown(&sent, &prefix, &sent).as_deref(), Some(command));
        let quoted = format!("$ {sent}");
        assert_eq!(shown(&quoted, &prefix, &sent), Some(format!("$ {command}")));
        let other = prefix.replacen("export", "export X=1", 1);
        let lookalike = prefixed(&other, command);
        assert_eq!(shown(&lookalike, &prefix, &sent), None);
    }

    #[test]
    fn no_mark_or_a_name_that_is_not_plain_gives_no_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let mut environment = environment(dir.path());
        environment.unset.push("A;rm -rf /".to_owned());
        assert!(prefix(&environment).is_none());
        let mut unmarked = CommandEnvironment {
            mark: None,
            ..environment
        };
        unmarked.unset.pop();
        assert!(prefix(&unmarked).is_none());
    }
}
