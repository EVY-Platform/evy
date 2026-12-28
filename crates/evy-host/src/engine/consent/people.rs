//! The people a request of mine names, and whether one of them is a person that a step reaches.
//!
//! A name counts only where the sentence puts a person: after "to", after "email", or in a list that
//! began there. The words for that are in `config/contracts/tool-facts.json`.

use std::collections::{BTreeMap, BTreeSet};

use crate::engine::facts::contract::TOOL_FACTS;
use crate::engine::facts::listed::Person;

/// A piece of a sentence.
pub(super) enum Token<'a> {
    Word(&'a str),
    /// A list may go on after it.
    Comma,
    /// The sentence or its part is over, or what to say or somebody else's words begin.
    Stop,
}

/// `text` in words and what parts them. Marks inside a word are part of it, so an address is one word.
pub(super) fn tokens(text: &str) -> Vec<Token<'_>> {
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
    words
        .flat_map(|word| parts(strip_possessive(&word).unwrap_or(&word)))
        .collect()
}

/// The words inside one word, such as the names in an address.
pub(super) fn parts(word: &str) -> Vec<String> {
    (word.split(|c: char| !c.is_alphanumeric()))
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// `word` without its possessive ending, if it has one.
pub(super) fn strip_possessive(word: &str) -> Option<&str> {
    let ends = ["'s", "’s", "'", "’"];
    ends.iter().find_map(|end| word.strip_suffix(end))
}

/// One name, in lower case.
#[derive(Debug)]
pub(super) struct Name {
    /// Its words, those inside an address too.
    parts: Vec<String>,
    /// An address in it.
    address: Option<String>,
    /// It is a name of a person, whatever else the sentence says.
    pub sure: bool,
}

/// What a request says before the text that it asks to write.
pub(super) struct Read {
    pub names: Vec<Name>,
    pub words: BTreeSet<String>,
}

/// Whether the words that come now may be a name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Closed,
    /// Of a person, or they are a thing.
    MaybeThing,
    /// Only a person comes here.
    Person,
}

/// Reads the names in one sentence.
struct Reader<'a> {
    nature: &'a str,
    /// The verb of the request.
    verb: &'a str,
    /// Whether to read past the words that say what to write.
    whole: bool,
    read: Read,
    current: Vec<String>,
    list: List,
    /// A thing is described, so its words are no verbs: "the email Ben sent".
    thing: bool,
    /// A person was named and something else followed. What comes now may be what to say.
    over: bool,
}

/// Whether `word` puts a person after it in a sentence of some kind.
fn introduces_somewhere(word: &str) -> bool {
    let words = &TOOL_FACTS.people;
    (words.introduce.values())
        .chain(words.introduce_for.values().flat_map(BTreeMap::values))
        .any(|introduce| introduce.contains(word))
}

impl Reader<'_> {
    fn end_name(&mut self) {
        let words = std::mem::take(&mut self.current);
        if self.list != List::Closed && !words.is_empty() {
            self.read.names.push(Name {
                parts: words.iter().flat_map(|word| parts(word)).collect(),
                address: words.into_iter().find(|word| word.contains('@')),
                sure: self.list == List::Person,
            });
        }
    }

    fn end_list(&mut self) {
        self.end_name();
        self.list = List::Closed;
        self.over |= !self.whole && self.read.names.iter().any(|name| name.sure);
    }

    fn begin(&mut self, list: List) {
        self.end_name();
        self.list = list;
        self.thing = false;
    }

    /// Whether `word` puts a person after it in this sentence.
    fn introduces_here(&self, word: &str) -> bool {
        let words = &TOOL_FACTS.people;
        let by_verb = words.introduce_for.get(self.nature);
        let here = (words.introduce.get(self.nature).into_iter())
            .chain(by_verb.and_then(|by_verb| by_verb.get(self.verb)))
            .any(|introduce| introduce.contains(word));
        here && !(self.over && words.once.contains(word))
    }

    /// Whether `word` begins what to say, or what the person just named is to do.
    fn starts_text(&self, word: &str) -> bool {
        let words = &TOOL_FACTS.people;
        let named = !self.current.is_empty();
        // "I'm" and "she's" as well.
        words.then_the_text.contains(word)
            || (word.split('\'').next()).is_some_and(|base| words.then_the_text.contains(base))
            || (word == words.clause && (named || self.over))
            || (word == words.infinitive
                && named
                && self.list == List::Person
                && self.introduces_here(word))
    }

    fn word(&mut self, word: &str) {
        let words = &TOOL_FACTS.people;
        let verb = !self.thing && !self.over;
        if self.introduces_here(word) {
            self.begin(List::Person);
        } else if introduces_somewhere(word) {
            self.end_list();
            self.thing = false;
        } else if words.determiners.contains(word) {
            if self.list == List::MaybeThing && !self.current.is_empty() {
                // "Send Ana the plan": two things in a row, so the first is a person.
                self.list = List::Person;
                for name in &mut self.read.names {
                    name.sure = true;
                }
            }
            self.end_list();
            self.thing = true;
        } else if words.join.contains(word) {
            self.end_name();
            self.thing = false;
        } else if words.end.contains(word) || TOOL_FACTS.dates.begin_with(word) {
            self.end_list();
        } else if verb && words.take_a_person.contains(word) {
            self.begin(List::Person);
        } else if verb && words.take_a_thing_too.contains(word) {
            self.begin(List::MaybeThing);
        } else if self.list != List::Closed {
            self.current.push(word.to_owned());
        }
    }

    /// Somebody's thing means the person only when it is what a person wrote or arranged.
    fn owned(&mut self, owner: &str, thing: Option<&str>) {
        let theirs = thing.is_some_and(|thing| TOOL_FACTS.people.belongings.contains(thing));
        if theirs && self.list == List::Person {
            self.current.push(owner.to_owned());
        } else {
            self.current.clear();
        }
        self.end_list();
        self.thing = true;
    }
}

/// The people named in `text`, a request to do `verb` with something of `nature`. `whole` reads past the
/// words that say what to write, as in what I forbid.
pub(super) fn read(text: &str, nature: &str, verb: &str, whole: bool) -> Read {
    let mut reader = Reader {
        nature,
        verb,
        whole,
        read: Read {
            names: Vec::new(),
            words: BTreeSet::new(),
        },
        current: Vec::new(),
        list: List::Closed,
        thing: false,
        over: false,
    };
    let tokens = tokens(text);
    for (at, token) in tokens.iter().enumerate() {
        let word = match token {
            Token::Word(word) => word.to_lowercase().replace('’', "'"),
            Token::Comma => {
                reader.end_name();
                continue;
            }
            Token::Stop => String::new(),
        };
        if word.is_empty() || reader.starts_text(&word) {
            reader.end_list();
            if whole {
                continue;
            }
            break;
        }
        let owner = strip_possessive(&word);
        reader.read.words.extend(parts(owner.unwrap_or(&word)));
        if let Some(owner) = owner {
            let next = match tokens.get(at + 1) {
                Some(Token::Word(next)) => Some(next.to_lowercase()),
                _ => None,
            };
            reader.owned(owner, next.as_deref());
        } else {
            reader.word(&word);
        }
    }
    reader.end_list();
    let mut read = reader.read;
    if read.names.iter().any(|name| name.sure) {
        read.names.retain(|name| name.sure);
    }
    read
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
    /// Whether every word of it is in `said`, my own words.
    pub(super) fn is_in(&self, said: &BTreeSet<String>) -> bool {
        self.parts.iter().all(|part| said.contains(part))
    }

    pub(super) fn has(&self, word: &String) -> bool {
        self.parts.contains(word)
    }

    /// Whether it may be `person`. An address in it decides alone; else all of the name must fit, so
    /// "Ana Lopez" is not another Ana.
    fn fits(&self, person: &Person) -> bool {
        if let Some(address) = &self.address {
            return address.eq_ignore_ascii_case(&person.address);
        }
        let known = names_of(person);
        let says_something = self.parts.iter().any(|part| part.chars().count() > 1);
        let all = self.parts.iter().all(|part| known.contains(part));
        says_something && (all || self.parts.concat() == local_part(person).to_lowercase())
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
        if self.address.is_some() {
            return self.fits(person);
        }
        let known = all_words(person);
        self.parts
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
