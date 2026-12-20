//! Which operating system a setting is resolved for.
//!
//! [`Os::current`] parses [`std::env::consts::OS`] through serde, so the names exist only as the
//! enum's `rename_all`. Tests pass an [`Os`] and assert every platform on either machine; an
//! unknown OS fails at startup instead of silently picking one side of a dictionary.

use anyhow::{Result, anyhow};
use serde::Deserialize;

crate::contracts::wire_enum! {
    /// The wire name is the config and fixture key.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum Os {
        #[default]
        Macos => "macos",
        Linux => "linux",
    }
}

impl Os {
    /// The OS this build runs on.
    ///
    /// Fails, naming the supported systems, when [`std::env::consts::OS`] is anything else, so a
    /// dictionary is never read for an OS it does not have.
    pub fn current() -> Result<Os> {
        parse(std::env::consts::OS)
    }
}

fn parse(name: &str) -> Result<Os> {
    serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .map_err(|err| anyhow!("operating system {name:?} is not supported: {err}"))
}

/// One value for every [`Os`].
///
/// Both sides are required: a packaged file that names only one OS is a broken build, not a
/// reason to use the other.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerOs<T> {
    macos: T,
    linux: T,
}

impl<T> PerOs<T> {
    pub fn get(&self, os: Os) -> &T {
        match os {
            Os::Macos => &self.macos,
            Os::Linux => &self.linux,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_names_parse() {
        assert_eq!(parse(Os::Macos.as_str()).unwrap(), Os::Macos);
        assert_eq!(parse(Os::Linux.as_str()).unwrap(), Os::Linux);
    }

    #[test]
    fn an_unknown_name_fails_and_names_the_supported_ones() {
        let err = parse("windows").unwrap_err().to_string();
        assert!(err.contains("windows"), "{err}");
        assert!(err.contains("macos"), "{err}");
        assert!(err.contains("linux"), "{err}");
    }

    #[test]
    fn current_is_this_build() {
        assert_eq!(Os::current().unwrap(), parse(std::env::consts::OS).unwrap());
    }

    #[test]
    fn a_dictionary_missing_a_key_fails() {
        let missing_linux = serde_json::from_str::<PerOs<String>>(r#"{"macos": "a"}"#);
        assert!(missing_linux.is_err());
        let missing_macos = serde_json::from_str::<PerOs<String>>(r#"{"linux": "b"}"#);
        assert!(missing_macos.is_err());
    }

    #[test]
    fn get_returns_the_side_for_the_os() {
        let values: PerOs<String> =
            serde_json::from_str(r#"{"macos": "m", "linux": "l"}"#).unwrap();
        assert_eq!(values.get(Os::Macos), "m");
        assert_eq!(values.get(Os::Linux), "l");
    }
}
