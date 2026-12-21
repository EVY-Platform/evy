//! The text EVY puts before a command it allows: the hook overwrites the command with it, so the
//! runtime's own shell runs the owner's command with the owner's `HOME` and `PATH`, without the
//! runtime's own variables, and carrying this launch's mark ([`super::process`]), which lets
//! the runtime's stop end what the command leaves running.
//!
//! Every value is one shell word. A variable name that is not a plain name, or a launch with no
//! mark, gives no prefix: the command is denied rather than run unmarked. The original command
//! follows the prefix unchanged after a newline. The facts, the digest, the audit and what the
//! owner is shown are the original command's; [`shown`] strips exactly the prefix issued for a
//! call and nothing that only looks like it.

use super::policy::CommandEnvironment;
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
    let mut lines = Vec::new();
    if !environment.unset.is_empty() {
        lines.push(format!("unset {}", environment.unset.join(" ")));
    }
    for prefix in &environment.unset_prefixes {
        lines.push(format!(
            "unset $(env | sed -n 's/^\\({prefix}[A-Za-z0-9_]*\\)=.*/\\1/p')"
        ));
    }
    let exported: Vec<String> = (environment.set.iter())
        .chain([(&mark.variable, &mark.value)])
        .map(|(name, value)| format!("{name}={}", shell_word(value)))
        .collect();
    lines.push(format!("export {}", exported.join(" ")));
    Some(format!("{}\n{}", lines.join("\n"), mark.prefix))
}

/// `command` as the runtime runs it after `prefix`.
pub(crate) fn prefixed(prefix: &str, command: &str) -> String {
    format!("{prefix}{command}")
}

/// What the owner is shown of `text`: without `prefix` only when it starts with exactly it.
pub(crate) fn shown<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.strip_prefix(prefix).unwrap_or(text)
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

    fn run(script: &str) -> String {
        let output = Command::new("/bin/bash")
            .arg("-c")
            .arg(script)
            .env("PI_SECRET", "runtime's")
            .env("PI_OTHER", "x")
            .env("EVY_HOOK_TOKEN", "token")
            .env("KEPT", "kept")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn a_prefixed_command_runs_with_the_owners_environment_and_the_mark() {
        let dir = tempfile::tempdir().unwrap();
        let environment = environment(dir.path());
        let prefix = prefix(&environment).unwrap();
        let command = "printf '%s|' \"$HOME\" \"$PATH\" \"${PI_SECRET-}\" \"${PI_OTHER-}\" \
                       \"${EVY_HOOK_TOKEN-}\" \"$KEPT\" \"$EVY_COMMAND_MARK\"; \
                       test -e /dev/fd/9 && printf marked";
        let out = run(&prefixed(&prefix, command));
        let mark = environment.mark.as_ref().unwrap();
        assert_eq!(
            out,
            format!(
                "{}|/usr/bin:/bin||||kept|{}|marked",
                environment.set["HOME"], mark.value
            )
        );
    }

    #[test]
    fn the_original_command_follows_unchanged_and_only_the_exact_prefix_is_stripped() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = prefix(&environment(dir.path())).unwrap();
        let command = "echo 'a\nb'";
        let sent = prefixed(&prefix, command);
        assert!(sent.ends_with(&format!("\n{command}")));
        assert_eq!(shown(&sent, &prefix), command);
        let other = prefix.replacen("export", "export X=1", 1);
        let lookalike = prefixed(&other, command);
        assert_eq!(shown(&lookalike, &prefix), lookalike);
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
