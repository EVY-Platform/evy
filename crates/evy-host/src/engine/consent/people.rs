//! The people a request of mine names, and whether one of them is a person that a step reaches.
//!
//! A name counts only where the sentence puts a person: after "to", after "email", or in a list that
//! began there. The words for that are in `config/contracts/tool-facts.json`.

use std::collections::BTreeSet;

use crate::engine::facts::contract::TOOL_FACTS;
use crate::engine::facts::listed::Person;

/// A piece of a sentence.
enum Token<'a> {
    Word(&'a str),
    /// A list may go on after it.
    Comma,
    /// The sentence or its part is over, or somebody else's words begin.
    Stop,
    /// What to say follows.
    Colon,
}

/// `text` in words and what parts them. Marks inside a word are part of it, so an address is one word.
fn tokens(text: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut start = None;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (at, (index, c)) in chars.iter().copied().enumerate() {
        let next = chars.get(at + 1).map(|(_, next)| *next);
        let joins = "'’._-+@%".contains(c) && next.is_some_and(char::is_alphanumeric);
        // "James' email"
        let before = at.checked_sub(1).map(|before| chars[before].1);
        let owns = matches!(c, '\'' | '’') && matches!(before, Some('s' | 'S'));
        let inside = c.is_alphanumeric() || (start.is_some() && (joins || owns));
        if inside {
            start.get_or_insert(index);
            continue;
        }
        if let Some(from) = start.take() {
            tokens.extend(text.get(from..index).map(Token::Word));
        }
        match c {
            ',' => tokens.push(Token::Comma),
            ':' => tokens.push(Token::Colon),
            '&' => tokens.push(Token::Word("&")),
            '<' | '>' => {}
            c if c.is_whitespace() && c != '\n' => {}
            _ => tokens.push(Token::Stop),
        }
    }
    if let Some(from) = start {
        tokens.extend(text.get(from..).map(Token::Word));
    }
    tokens
}

/// The words of `text` in lower case, each without a possessive ending.
pub(super) fn words(text: &str) -> BTreeSet<String> {
    let words = tokens(text).into_iter().filter_map(|token| match token {
        Token::Word(word) => Some(word.to_lowercase()),
        _ => None,
    });
    words.flat_map(|word| parts(owner(&word).0)).collect()
}

/// The words inside one word, such as the names in an address.
fn parts(word: &str) -> Vec<String> {
    (word.split(|c: char| !c.is_alphanumeric()))
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// `word` without a possessive ending, and whether it had one.
fn owner(word: &str) -> (&str, bool) {
    let ends = ["'s", "’s", "'", "’"];
    let base = ends.iter().find_map(|end| word.strip_suffix(end));
    (base.unwrap_or(word), base.is_some())
}

/// What makes a name one of a person.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    /// A word that only a person follows.
    Person,
    /// A verb that a thing may follow as well.
    Either,
}

/// One name, in lower case.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Name {
    words: Vec<String>,
    /// It is a name of a person, whatever else the sentence says.
    pub sure: bool,
}

/// Reads the names in one sentence.
struct Reader<'a> {
    nature: &'a str,
    /// The verb of the request.
    verb: &'a str,
    names: Vec<(Vec<String>, After)>,
    current: Vec<String>,
    /// Another name may follow, of this sort.
    open: Option<After>,
    /// A thing is described, so its words are no verbs: "the email Ben sent".
    thing: bool,
}

impl Reader<'_> {
    fn end_name(&mut self) {
        let name = std::mem::take(&mut self.current);
        if let Some(after) = self.open.filter(|_| !name.is_empty()) {
            self.names.push((name, after));
        }
    }

    fn end_list(&mut self) {
        self.end_name();
        self.open = None;
    }

    fn begin(&mut self, after: Option<After>) {
        self.end_name();
        self.open = after;
        self.thing = false;
    }

    /// Whether `word` puts a person after it, in any sentence and in this one.
    fn introduces(&self, word: &str) -> (bool, bool) {
        let words = &TOOL_FACTS.people;
        let any = (words.introduce.values())
            .chain(
                words
                    .introduce_for
                    .values()
                    .flat_map(|by_verb| by_verb.values()),
            )
            .any(|introduce| introduce.contains(word));
        let here = (words.introduce.get(self.nature).into_iter())
            .chain(
                (words.introduce_for.get(self.nature)).and_then(|by_verb| by_verb.get(self.verb)),
            )
            .any(|introduce| introduce.contains(word));
        (any, here)
    }

    /// Whether `word` begins what the person just named is to do.
    fn says_what_to_do(&self, word: &str) -> bool {
        let named = self.open == Some(After::Person) && !self.current.is_empty();
        named && word == TOOL_FACTS.people.infinitive && self.introduces(word).1
    }

    fn word(&mut self, word: &str) {
        let words = &TOOL_FACTS.people;
        let (any, here) = self.introduces(word);
        if any {
            self.begin(here.then_some(After::Person));
        } else if words.determiners.contains(word) {
            self.end_list();
            self.thing = true;
        } else if words.join.contains(word) {
            self.end_name();
            self.thing = false;
        } else if words.end.contains(word) || words.days.contains(word) {
            self.end_list();
        } else if words.take_a_person.contains(word) && !self.thing {
            self.begin(Some(After::Person));
        } else if words.take_a_thing_too.contains(word) && !self.thing {
            self.begin(Some(After::Either));
        } else if self.open.is_some() {
            self.current.push(word.to_owned());
        }
    }

    /// Somebody's thing means the person only when it is what a person wrote or arranged.
    fn owned(&mut self, owner: &str, thing: Option<&str>) {
        self.current.push(owner.to_owned());
        let theirs = thing.is_some_and(|thing| TOOL_FACTS.people.belongings.contains(thing));
        if self.open != Some(After::Person) || !theirs {
            self.current.clear();
        }
        self.end_list();
        self.thing = true;
    }
}

/// The people named in `text`, a request to do `verb` with something of `nature`. `whole` reads past the
/// words that say what to write, as in what I forbid.
pub(super) fn named(text: &str, nature: &str, verb: &str, whole: bool) -> Vec<Name> {
    let mut reader = Reader {
        nature,
        verb,
        names: Vec::new(),
        current: Vec::new(),
        open: None,
        thing: false,
    };
    let tokens = tokens(text);
    for (at, token) in tokens.iter().enumerate() {
        let word = match token {
            Token::Word(word) => word.to_lowercase().replace('’', "'"),
            Token::Comma => {
                reader.end_name();
                continue;
            }
            Token::Stop | Token::Colon if !whole => break,
            Token::Stop | Token::Colon => {
                reader.end_list();
                continue;
            }
        };
        let starts_text = |word: &str| TOOL_FACTS.people.then_the_text.contains(word);
        // "I'm" and "she's" as well.
        let text = starts_text(&word) || word.split('\'').next().is_some_and(starts_text);
        if text || reader.says_what_to_do(&word) {
            reader.end_list();
            if whole {
                continue;
            }
            break;
        }
        let (base, owns) = owner(&word);
        if owns {
            let next = match tokens.get(at + 1) {
                Some(Token::Word(next)) => Some(next.to_lowercase()),
                _ => None,
            };
            reader.owned(base, next.as_deref());
        } else {
            reader.word(&word);
        }
    }
    reader.end_list();
    let introduced = (reader.names.iter()).any(|(_, after)| *after == After::Person);
    (reader.names.into_iter())
        .filter(|(_, after)| *after == After::Person || !introduced)
        .map(|(words, after)| Name {
            words,
            sure: after == After::Person,
        })
        .collect()
}

/// The words `person` goes by: those before the @, and those of the names Google gave.
fn names_of(person: &Person) -> BTreeSet<String> {
    let mut words: BTreeSet<String> = parts(local_part(person)).into_iter().collect();
    words.extend(person.names.iter().flat_map(|name| parts(name)));
    words
}

fn local_part(person: &Person) -> &str {
    person.address.split('@').next().unwrap_or_default()
}

/// Every word that may tell `person` from somebody else.
pub(super) fn all_words(person: &Person) -> BTreeSet<String> {
    let mut words = names_of(person);
    words.extend(parts(&person.address));
    words
}

impl Name {
    fn address(&self) -> Option<&str> {
        self.words
            .iter()
            .map(String::as_str)
            .find(|word| word.contains('@'))
    }

    fn parts(&self) -> Vec<String> {
        self.words.iter().flat_map(|word| parts(word)).collect()
    }

    /// Whether every word of it is in `said`, my own words.
    pub(super) fn is_in(&self, said: &BTreeSet<String>) -> bool {
        self.parts().iter().all(|part| said.contains(part))
    }

    pub(super) fn has(&self, word: &String) -> bool {
        self.parts().contains(word)
    }

    /// Whether it may be `person`. An address in it decides alone; else all of the name must fit, so
    /// "Ana Lopez" is not another Ana.
    fn fits(&self, person: &Person) -> bool {
        if let Some(address) = self.address() {
            return address.eq_ignore_ascii_case(&person.address);
        }
        let (parts, known) = (self.parts(), names_of(person));
        let says_something = parts.iter().any(|part| part.chars().count() > 1);
        let all = parts.iter().all(|part| known.contains(part));
        let address = local_part(person).to_lowercase();
        says_something && (all || parts.concat() == address)
    }

    /// Whether it is `person` and nobody else of `others`.
    pub(super) fn means<'a>(
        &self,
        person: &Person,
        others: impl IntoIterator<Item = &'a Person>,
    ) -> bool {
        let another = |other: &Person| !other.address.eq_ignore_ascii_case(&person.address);
        self.fits(person)
            && !others
                .into_iter()
                .any(|other| another(other) && self.fits(other))
    }

    /// Whether `person` may go by a short or a long form of it: "Sam" for Samantha.
    pub(super) fn is_near(&self, person: &Person) -> bool {
        const ENOUGH: usize = 3;
        if self.address().is_some() {
            return self.fits(person);
        }
        let known = all_words(person);
        self.parts()
            .iter()
            .filter(|part| part.chars().count() >= ENOUGH)
            .any(|part| {
                let near = |word: &String| {
                    word.starts_with(part.as_str())
                        || (word.chars().count() >= ENOUGH && part.starts_with(word.as_str()))
                };
                known.iter().any(near)
            })
    }
}
