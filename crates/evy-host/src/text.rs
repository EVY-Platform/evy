//! Small helpers on text.

use anyhow::{Context as _, Result};

/// The longest start of `text` of at most `max` bytes, cut at a character boundary.
pub(crate) fn head(text: &str, max: usize) -> &str {
    text.split_at(text.floor_char_boundary(max)).0
}

pub(crate) fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    format!("{}…", head(s, max))
}

/// `text` as one word of a POSIX shell command.
pub(crate) fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The numbers of a dotted version. What a `-` or `+` starts (`1.2.0-beta.1`) does not count.
pub(crate) fn version_parts(text: &str) -> Result<Vec<u64>> {
    let numbers = text.split(['-', '+']).next().unwrap_or(text);
    (numbers.split('.'))
        .map(|part| {
            part.parse::<u64>()
                .with_context(|| format!("{text:?} is not a dotted version"))
        })
        .collect()
}

pub(crate) fn version_at_least(found: &str, minimum: &str) -> Result<bool> {
    Ok(version_parts(found)? >= version_parts(minimum)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_its_numbers() {
        assert_eq!(version_parts("1.2.0-beta.1").unwrap(), [1, 2, 0]);
        for text in ["", "v1.2", "1.", "latest"] {
            assert!(version_parts(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_shell_word_keeps_its_quotes() {
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }
}
