//! Why a model server, or a model on it, does not work: each reason says which part failed.

use std::time::Duration;

use serde::Serialize;

use crate::fill;
use crate::parts::REPAIR_TEXT;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ModelFailure {
    /// Nothing that needs no model is answered.
    ServerUnreachable {
        why: String,
    },
    /// The server does not have it.
    ModelMissing {
        address: String,
        model: String,
        /// Why EVY's last download of it failed.
        download: Option<String>,
    },
    CopyNotMade {
        why: String,
    },
    NotLoaded {
        why: String,
    },
    /// In tokens.
    ContextTooSmall {
        got: u64,
        want: u64,
    },
    /// An answer of the wrong shape, or none for as long as EVY waits.
    WrongAnswer {
        to: ModelQuestion,
        why: String,
    },
    /// The right shape, late each time it was asked.
    TooSlow {
        to: ModelQuestion,
        took: Duration,
        limit: Duration,
    },
}

/// What the full check of a model asks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelQuestion {
    Plain,
    /// To read a request, as it does for each message of mine.
    Request,
}

/// `number` as I read it: `65,536`.
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// Whole seconds. What took longer than a limit never reads the same as it.
fn seconds(time: Duration) -> String {
    let whole = time.as_secs() + u64::from(time.subsec_nanos() > 0);
    whole.to_string()
}

impl ModelFailure {
    /// Nothing answers at `address`.
    pub fn silent(address: &str) -> ModelFailure {
        ModelFailure::ServerUnreachable {
            why: fill(&REPAIR_TEXT.reasons.silent, &[("address", address)]),
        }
    }

    /// Goes on from the name of the part.
    pub fn text(&self) -> String {
        let texts = &REPAIR_TEXT.reasons;
        match self {
            ModelFailure::ServerUnreachable { why } => why.clone(),
            ModelFailure::ModelMissing {
                address,
                model,
                download,
            } => {
                let (text, error) = match download {
                    None => (&texts.not_listed, ""),
                    Some(error) => (&texts.not_downloaded, error.as_str()),
                };
                let values = [("address", &**address), ("model", model), ("error", error)];
                fill(text, &values)
            }
            ModelFailure::CopyNotMade { why } => fill(&texts.copy_not_made, &[("why", why)]),
            ModelFailure::NotLoaded { why } => fill(&texts.not_loaded, &[("why", why)]),
            ModelFailure::ContextTooSmall { got, want } => {
                let values = [("got", &*grouped(*got)), ("want", &*grouped(*want))];
                fill(&texts.context_too_small, &values)
            }
            ModelFailure::WrongAnswer { to, why } => {
                let text = match to {
                    ModelQuestion::Plain => &texts.wrong_answer,
                    ModelQuestion::Request => &texts.wrong_reading,
                };
                fill(text, &[("why", why)])
            }
            ModelFailure::TooSlow { to, took, limit } => {
                let doing = match to {
                    ModelQuestion::Plain => &texts.answering,
                    ModelQuestion::Request => &texts.reading,
                };
                let values = [
                    ("doing", &**doing),
                    ("took", &*seconds(*took)),
                    ("limit", &*seconds(*limit)),
                ];
                fill(&texts.too_slow, &values)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_says_its_numbers_as_i_read_them() {
        for (number, text) in [
            (0, "0"),
            (999, "999"),
            (65_536, "65,536"),
            (1_000_000, "1,000,000"),
        ] {
            assert_eq!(grouped(number), text);
        }
        let small = ModelFailure::ContextTooSmall {
            got: 32_768,
            want: 65_536,
        };
        assert!(
            small.text().contains("32,768 of 65,536"),
            "{}",
            small.text()
        );
        // A little too late is not told as in time.
        let limit = Duration::new(30, 0);
        let slow = ModelFailure::TooSlow {
            to: ModelQuestion::Request,
            took: limit + Duration::new(0, 1),
            limit,
        };
        let text = slow.text();
        assert!(text.contains("31") && text.contains("30"), "{text}");
    }
}
