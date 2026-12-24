//! The one place where test code reads the environment (docs/rules.md, T3).
//!
//! Each function returns what the caller needs or panics and names what is missing. None says
//! whether something is there, so a test cannot decide by it whether to run.

use std::ffi::OsString;
use std::path::PathBuf;

/// The `PATH` the tests run with.
pub fn search_path() -> OsString {
    std::env::var_os("PATH").expect("the tests need a PATH")
}

/// Every variable except `HOME`: the owner's environment for a test that has a home of its own.
pub fn without_home() -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os().filter(|(name, _)| name != "HOME")
}

/// Where a part a test needs is: the path `variable` holds, else `place`. Panics when nothing is
/// there, with `fix`, which says how to get it.
pub fn required_part(variable: &str, place: PathBuf, fix: &str) -> PathBuf {
    let path = std::env::var_os(variable).map_or(place, PathBuf::from);
    assert!(
        path.exists(),
        "a part this test needs is missing at {}: {fix} (or set {variable})",
        path.display()
    );
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "/no/such/part: run the fetch script (or set EVY_TEST_NO_SUCH)")]
    fn a_missing_part_fails_and_says_how_to_get_it() {
        required_part(
            "EVY_TEST_NO_SUCH",
            PathBuf::from("/no/such/part"),
            "run the fetch script",
        );
    }

    #[test]
    fn a_part_in_its_place_is_found() {
        let place = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(required_part("EVY_TEST_NO_SUCH", place.clone(), ""), place);
    }
}
