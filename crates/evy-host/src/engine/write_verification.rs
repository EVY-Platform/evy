//! Reply verification for a bounded set of direct, single-file owner requests.
//!
//! This classification guides the runtime and delays reply delivery. The hook's check still
//! decides whether the operation may run, and its report gives the outcome.

use super::facts::{self, ToolRule};
use super::policy::{EffectKind, Operation};

pub(super) struct WriteVerification {
    target: String,
    relative: String,
    /// The turn's latest whole-file write of the target: only its report and hash can verify
    /// the request.
    pub write: Expected,
    pub declined: bool,
    pub overflowed: bool,
}

impl WriteVerification {
    pub fn from_prompt(prompt: &str, workspace: &str, max_bytes: usize) -> Option<Self> {
        if prompt.len() > max_bytes {
            return None;
        }
        let (target, named) = requested_path(prompt.trim())?;
        // A bare target needs a file-shaped name. Quoting or "a file named" makes an
        // extensionless name explicit. Limit the alphabet and decline glob or traversal forms.
        let name = target.rsplit('/').next()?;
        if name.is_empty()
            || !(named || name.contains('.'))
            || !target
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ' '))
            || target.split('/').any(|part| part == "..")
        {
            return None;
        }
        let target = facts::workspace_file(target, workspace)?;
        let relative = std::path::Path::new(&target)
            .strip_prefix(workspace)
            .ok()?
            .to_str()?
            .to_owned();
        Some(Self {
            target,
            relative,
            write: Expected::None,
            declined: false,
            overflowed: false,
        })
    }

    /// Keep the owner text intact for policy, storage, and later imports.
    pub fn runtime_prompt(&self, text: &str) -> String {
        use crate::contracts::{RUNTIMES, fill};
        let mut prompt = fill(&RUNTIMES.workspace_write, &[("path", &self.relative)]);
        prompt.push_str(text);
        prompt
    }

    /// Whether `op`, a call of a tool under `rule`, is a whole-file write of the target.
    pub fn matches(&self, op: &Operation, rule: Option<&ToolRule>) -> bool {
        // A whole-file write can be classified as an edit when a version already exists.
        // Match the native tool's contract and the bound document independently of that effect.
        matches!(
            rule,
            Some(ToolRule::File {
                effect: EffectKind::Create,
                ..
            })
        ) && op.resource().document.as_deref() == Some(self.target.as_str())
    }
}

/// The turn's latest whole-file write of the requested file.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Expected {
    None,
    /// Allowed under `key`; `hashing` while EVY hashes the file its report says it wrote.
    Allowed {
        key: String,
        hashing: bool,
    },
    /// Reported, and the file holds the content it was allowed with.
    Verified,
}

impl Expected {
    /// Starts hashing the file for the report of `key`: only the expected write's counts.
    pub fn hash(&mut self, key: &str) -> bool {
        match self {
            Expected::Allowed {
                key: expected,
                hashing,
            } if expected == key => {
                *hashing = true;
                true
            }
            _ => false,
        }
    }

    /// The hash for the report of `key` is known, or ran out of time.
    pub fn hashed(&mut self, key: &str, verified: bool) {
        if matches!(self, Expected::Allowed { key: expected, hashing: true } if expected == key) {
            *self = if verified {
                Expected::Verified
            } else {
                Expected::Allowed {
                    key: key.to_owned(),
                    hashing: false,
                }
            };
        }
    }

    pub fn hashing(&self) -> bool {
        matches!(self, Expected::Allowed { hashing: true, .. })
    }
}

/// Supported forms are a direct create/write followed by the path and an optional literal
/// content clause, or `write "literal" to path`. A colon after a content marker introduces
/// literal bytes. Other trailing prose leaves the request outside this grammar.
fn requested_path(prompt: &str) -> Option<(&str, bool)> {
    let prompt = after(prompt, "please ").unwrap_or(prompt);
    let mut rest = after(prompt, "create ").or_else(|| after(prompt, "write "))?;
    if let Some(write) = after(prompt, "write ")
        && let Some((_, tail)) = quoted(write)
        && let Some(path) = after(tail.trim_start(), "to ")
    {
        rest = path;
    }
    let file_prefix = [
        "a file called ",
        "a file named ",
        "file called ",
        "file named ",
    ]
    .into_iter()
    .find_map(|prefix| after(rest, prefix));
    rest = file_prefix.unwrap_or(rest);
    let (path, tail, named) = if let Some((path, tail)) = quoted(rest) {
        (path, tail, true)
    } else {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let (path, tail) = rest.split_at(end);
        let path = if tail.is_empty() {
            path.strip_suffix('.').unwrap_or(path)
        } else {
            path
        };
        (path, tail, file_prefix.is_some())
    };
    let tail = tail.trim_start();
    let tail = after(tail, "in the workspace")
        .filter(|rest| rest.is_empty() || rest.starts_with([' ', '.']))
        .unwrap_or(tail)
        .trim_start();
    if tail.is_empty() || tail == "." || literal_content(tail) {
        Some((path, named))
    } else {
        None
    }
}

fn literal_content(text: &str) -> bool {
    let Some(content) = [
        "with the following content:",
        "containing the single line:",
        "containing the text:",
        "containing:",
        "with:",
    ]
    .into_iter()
    .find_map(|marker| after(text, marker)) else {
        return ["with ", "containing "]
            .into_iter()
            .find_map(|marker| after(text, marker))
            .and_then(quoted)
            .is_some_and(|(_, tail)| matches!(tail.trim(), "" | "."));
    };
    !content.trim().is_empty()
}

fn quoted(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next()?;
    if !matches!(quote, '\'' | '"' | '`') {
        return None;
    }
    text.strip_prefix(quote)?.split_once(quote)
}

fn after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, rest) = text.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use serde_json::Value;

    use super::*;
    use crate::config::Settings;

    #[test]
    fn write_verification_matches_the_labeled_requests() {
        let fixtures: Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/engine.json"))
                .unwrap();
        let held_out = fixtures["write_verification"]["held_out"].clone();
        let held_out: Vec<(String, Option<String>)> = serde_json::from_value(held_out).unwrap();
        let max_bytes = Settings::defaults().engine().limits.write_request_bytes;
        let workspace = "/test/workspace";
        let mut totals = [0; 4];
        for (prompt, expected) in held_out {
            let start = Instant::now();
            let found = WriteVerification::from_prompt(&prompt, workspace, max_bytes);
            let elapsed = start.elapsed();
            let expected = expected.map(|path| format!("{workspace}/{path}"));
            let found = found.map(|write| write.target);
            let class = match (&expected, &found) {
                (Some(a), Some(b)) if a == b => 0,
                (None, None) => 1,
                (Some(_), _) => 2,
                (None, Some(_)) => 3,
            };
            totals[class] += 1;
            eprintln!("{elapsed:?} observed for {prompt:?}: classification {class}");
        }
        let [true_positives, true_negatives, misses, false_positives] = totals;
        eprintln!(
            "Held-out classifications: {true_positives} positive, {true_negatives} negative, {misses} misses, {false_positives} false positives"
        );
        assert!(true_positives > 0 && true_negatives > 0);
        assert_eq!((misses, false_positives), (0, 0), "{totals:?}");

        let switch: Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/switch_history.json"
        ))
        .unwrap();
        for runtime in ["pi", "hermes"] {
            let prompt = switch["prompts"][runtime].as_str().unwrap();
            let write = WriteVerification::from_prompt(prompt, workspace, max_bytes).unwrap();
            assert_eq!(write.target, format!("{workspace}/notes.md"));
            let sent = write.runtime_prompt(prompt);
            let guidance = sent.strip_suffix(prompt).unwrap();
            assert!(guidance.contains(switch["file"].as_str().unwrap()));
            assert!(!guidance.contains(workspace));
        }
    }
}
