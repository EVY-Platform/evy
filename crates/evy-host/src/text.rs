//! Small helpers on text.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_word_keeps_its_quotes() {
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }
}
