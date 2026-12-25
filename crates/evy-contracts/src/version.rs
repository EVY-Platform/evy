//! Dotted versions, compared number by number.

use anyhow::{Context as _, Result};

/// The numbers of a dotted version. What a `-` or `+` starts (`1.2.0-beta.1`) does not count.
pub fn parts(text: &str) -> Result<Vec<u64>> {
    let numbers = text.split(['-', '+']).next().unwrap_or(text);
    (numbers.split('.'))
        .map(|part| {
            part.parse::<u64>()
                .with_context(|| format!("{text:?} is not a dotted version"))
        })
        .collect()
}

pub fn at_least(found: &str, minimum: &str) -> Result<bool> {
    Ok(parts(found)? >= parts(minimum)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_its_numbers() {
        assert_eq!(parts("1.2.0-beta.1").unwrap(), [1, 2, 0]);
        for text in ["", "v1.2", "1.", "latest"] {
            assert!(parts(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn versions_compare_by_number_and_not_as_text() {
        for (found, minimum, reaches) in [
            ("1.10.0", "1.9.0", true),
            ("1.9.0", "1.10.0", false),
            ("0.0.36", "0.0.36", true),
            ("0.0.9", "0.0.36", false),
        ] {
            assert_eq!(at_least(found, minimum).unwrap(), reaches, "{found}");
        }
        assert!(at_least("latest", "1.0").is_err());
    }
}
