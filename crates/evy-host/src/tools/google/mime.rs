//! Emails as text: writing one for Gmail to send, and reading the text out of one it gives.

use data_encoding::{BASE64, BASE64_MIME, BASE64URL, BASE64URL_NOPAD};
use encoding_rs::Encoding;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
    TokenizerResult,
};
use serde_json::Value;

use super::call::Letter;

/// The email a reply answers: its own id and those of the emails before it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Answered {
    pub message_id: String,
    pub references: String,
}

/// `letter` from `from`, encoded as Gmail takes it. Its addresses and subject were checked to be free
/// of line breaks as they were read.
pub(super) fn compose(from: &str, letter: &Letter, answered: Option<&Answered>) -> String {
    let mut lines = vec![format!("From: {from}")];
    for (header, addresses) in [
        ("To", &letter.to[..]),
        ("Cc", letter.cc()),
        ("Bcc", letter.bcc()),
    ] {
        if !addresses.is_empty() {
            lines.push(format!("{header}: {}", addresses.join(",\r\n ")));
        }
    }
    lines.push(format!("Subject: {}", header_text(&letter.subject)));
    if let Some(answered) = answered {
        lines.push(format!("In-Reply-To: {}", answered.message_id));
        let before = answered.references.split_whitespace();
        let all: Vec<&str> = before.chain([answered.message_id.as_str()]).collect();
        lines.push(format!("References: {}", all.join("\r\n ")));
    }
    lines.extend(
        [
            "MIME-Version: 1.0",
            "Content-Type: text/plain; charset=UTF-8",
            "Content-Transfer-Encoding: base64",
            "",
        ]
        .map(str::to_owned),
    );
    let body = letter.body.replace("\r\n", "\n").replace('\n', "\r\n");
    lines.push(BASE64_MIME.encode(body.as_bytes()));
    BASE64URL.encode(lines.join("\r\n").as_bytes())
}

/// Text of a header: itself when it is ASCII, else encoded words of at most 75 characters (RFC 2047).
fn header_text(text: &str) -> String {
    /// `=?UTF-8?B?` and `?=` leave 63 characters, which is this many bytes in base64.
    const WORD: usize = 45;
    if text.is_ascii() && !text.contains("=?") {
        return text.to_owned();
    }
    let mut words = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (word, more) = rest.split_at(rest.floor_char_boundary(WORD));
        words.push(format!("=?UTF-8?B?{}?=", BASE64.encode(word.as_bytes())));
        rest = more;
    }
    words.join("\r\n ")
}

/// The value of the header `name` of a message part, or nothing.
pub(super) fn header<'a>(part: &'a Value, name: &str) -> &'a str {
    let headers = part["headers"].as_array().map_or(&[][..], Vec::as_slice);
    (headers.iter())
        .find(|h| (h["name"].as_str()).is_some_and(|n| n.eq_ignore_ascii_case(name)))
        .and_then(|h| h["value"].as_str())
        .unwrap_or_default()
}

/// What an email says, and the names of the files attached to it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Content {
    pub text: String,
    /// Gmail sent all of it.
    pub whole: bool,
    pub attachments: Vec<String>,
}

/// The content of the message whose top part is `payload`: every text in it, HTML as plain text.
pub(super) fn content(payload: &Value) -> Content {
    let mut content = Content {
        whole: true,
        ..Content::default()
    };
    let text = content.read(payload);
    text.trim().clone_into(&mut content.text);
    content
}

impl Content {
    /// The text of `part`. The names of its files are kept, and whether Gmail left a text out, as it
    /// does with a very long one, or gave one that cannot be decoded.
    fn read(&mut self, part: &Value) -> String {
        let name = part["filename"].as_str().unwrap_or_default();
        if !name.is_empty() {
            self.attachments.push(name.to_owned());
            return String::new();
        }
        let kind = part["mimeType"].as_str().unwrap_or_default();
        let inner = part["parts"].as_array().into_iter().flatten();
        let mut texts: Vec<(bool, String)> = inner
            .map(|part| (part["mimeType"] == "text/plain", self.read(part)))
            .filter(|(_, text)| !text.trim().is_empty())
            .collect();
        if kind.eq_ignore_ascii_case("multipart/alternative") {
            // The same text in several forms: the plain one, which says where a link goes.
            let plain = texts.iter().position(|(plain, _)| *plain);
            texts = texts.into_iter().skip(plain.unwrap_or(0)).take(1).collect();
        }
        let is_html = kind == "text/html";
        if !is_html && kind != "text/plain" {
            let texts: Vec<String> = texts.into_iter().map(|(_, text)| text).collect();
            return texts.join("\n");
        }
        let body = &part["body"];
        // Gmail keeps a long text apart, with no data here or an empty one.
        let apart = body["attachmentId"].is_string();
        let data = body["data"].as_str().filter(|_| !apart);
        match data.and_then(|data| decoded(data, header(part, "Content-Type"))) {
            Some(text) if is_html => html_text(&text),
            Some(text) => text,
            None => {
                self.whole &= !apart && data.is_none();
                String::new()
            }
        }
    }
}

/// Gmail mostly converts a text to UTF-8 but leaves its header as it was, so the character set the
/// header names counts only when the text is not UTF-8 already.
fn decoded(data: &str, content_type: &str) -> Option<String> {
    let bytes = (BASE64URL_NOPAD.decode(data.trim_end_matches('=').as_bytes())).ok()?;
    let charset = content_type.split(';').find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        (name.trim().eq_ignore_ascii_case("charset"))
            .then(|| value.trim().trim_matches('"').to_owned())
    });
    let named = charset.and_then(|name| Encoding::for_label(name.as_bytes()));
    // ISO-2022-JP is escape sequences in ASCII, so it always looks like UTF-8.
    let escaped = bytes.contains(&0x1b);
    match std::str::from_utf8(&bytes) {
        Ok(text) if !escaped => Some(text.to_owned()),
        _ => {
            let encoding = named.unwrap_or(encoding_rs::WINDOWS_1252);
            Some(encoding.decode(&bytes).0.into_owned())
        }
    }
}

/// The words of an HTML text, with a line break where a block ends.
pub(super) fn html_text(html: &str) -> String {
    let mut input = BufferQueue::default();
    input.push_back(html.into());
    let mut page = Tokenizer::new(Page::default(), TokenizerOpts::default());
    // Only a script pauses it, to be run, and EVY runs none.
    while let TokenizerResult::Script(()) = page.feed(&mut input) {}
    page.end();
    page.sink.text.trim().to_owned()
}

#[derive(Default)]
struct Page {
    text: String,
    /// Inside an element whose text is not shown.
    hidden: bool,
}

impl TokenSink for Page {
    type Handle = ();

    fn process_token(&mut self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let tag = match token {
            Token::CharacterTokens(words) if !self.hidden => {
                push_words(&mut self.text, &words);
                return TokenSinkResult::Continue;
            }
            Token::TagToken(tag) => tag,
            _ => return TokenSinkResult::Continue,
        };
        let ends = tag.kind == TagKind::EndTag;
        let raw = match &*tag.name {
            "script" => Some(RawKind::ScriptData),
            "style" => Some(RawKind::Rawtext),
            "title" => Some(RawKind::Rcdata),
            _ => None,
        };
        if let Some(raw) = raw {
            self.hidden = !ends;
            return if ends {
                TokenSinkResult::Continue
            } else {
                TokenSinkResult::RawData(raw)
            };
        }
        match &*tag.name {
            "br" => new_line(&mut self.text, true),
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                new_line(&mut self.text, false);
                if ends {
                    new_line(&mut self.text, true);
                }
            }
            "div" | "li" | "tr" | "table" | "ul" | "ol" | "blockquote" => {
                new_line(&mut self.text, false);
            }
            "td" | "th" => self.text.push(' '),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

/// Ends the line, or with `empty` adds one, but never two empty lines in a row.
fn new_line(out: &mut String, empty: bool) {
    out.truncate(out.trim_end_matches(' ').len());
    let ended = out.is_empty() || out.ends_with('\n');
    if !ended || (empty && !out.is_empty() && !out.ends_with("\n\n")) {
        out.push('\n');
    }
}

fn push_words(out: &mut String, text: &str) {
    if text.starts_with(char::is_whitespace) && !out.ends_with(char::is_whitespace) {
        out.push(' ');
    }
    let mut words = text.split_whitespace().peekable();
    let any = words.peek().is_some();
    while let Some(word) = words.next() {
        out.push_str(word);
        if words.peek().is_some() {
            out.push(' ');
        }
    }
    if any && text.ends_with(char::is_whitespace) {
        out.push(' ');
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn part(kind: &str, charset: &str, data: &[u8]) -> Value {
        json!({
            "mimeType": kind,
            "headers": [{"name": "content-type", "value": format!("{kind}; charset=\"{charset}\"")}],
            "body": {"data": BASE64URL.encode(data)},
        })
    }

    #[test]
    fn plain_text_wins_over_html_and_attached_files_are_only_named() {
        let mixed = json!({"mimeType": "multipart/mixed", "parts": [
            {"mimeType": "multipart/alternative", "parts": [
                part("text/plain", "utf-8", "Olá".as_bytes()),
                part("text/html", "utf-8", b"<b>Other</b>"),
            ]},
            {"mimeType": "text/plain", "filename": "a.txt", "body": {"data": "YQ=="}},
        ]});
        let want = Content {
            text: "Olá".to_owned(),
            whole: true,
            attachments: vec!["a.txt".to_owned()],
        };
        assert_eq!(content(&mixed), want);
        assert_eq!(
            content(&part("text/html", "utf-8", b"<p>Only</p>")).text,
            "Only"
        );
    }

    #[test]
    fn a_text_beside_another_is_not_left_out() {
        let mixed = json!({"mimeType": "multipart/mixed", "parts": [
            part("text/plain", "utf-8", b"See below"),
            part("text/html", "utf-8", b"<p>Meeting cancelled</p>"),
        ]});
        assert_eq!(content(&mixed).text, "See below\nMeeting cancelled");
        let empty = json!({"mimeType": "multipart/alternative", "parts": [
            part("text/plain", "utf-8", b" "),
            part("text/html", "utf-8", b"<p>Only</p>"),
        ]});
        assert_eq!(content(&empty).text, "Only");
        let html_first = json!({"mimeType": "multipart/alternative", "parts": [
            part("text/html", "utf-8", b"<a title=\"Room 4\">Join</a>"),
            part("text/plain", "utf-8", b"Join in Room 4"),
        ]});
        assert_eq!(content(&html_first).text, "Join in Room 4");
    }

    #[test]
    fn a_text_is_read_in_its_own_character_set_unless_it_is_utf_8_already() {
        let read = |charset, data: &[u8]| content(&part("text/plain", charset, data)).text;
        assert_eq!(read("iso-8859-1", b"caf\xe9"), "café");
        assert_eq!(read("iso-8859-1", "café".as_bytes()), "café");
        assert_eq!(read("iso-2022-jp", b"\x1b$B$\"\x1b(B"), "あ");
    }

    #[test]
    fn a_text_gmail_left_out_is_not_an_empty_email() {
        let long = json!({"mimeType": "text/plain", "body": {"attachmentId": "a", "size": 9}});
        assert!(!content(&long).whole);
        let long = json!({"mimeType": "text/plain", "body": {"attachmentId": "a", "data": ""}});
        assert!(!content(&long).whole);
        assert!(!content(&json!({"mimeType": "text/html", "body": {"data": "?"}})).whole);
        assert!(content(&json!({"mimeType": "text/plain", "body": {"size": 0}})).whole);
    }

    #[test]
    fn html_reads_as_lines_without_its_scripts_and_styles() {
        for (html, text) in [
            (
                "<style>p{}</style><p>One</p><p>Two  words</p>",
                "One\n\nTwo words",
            ),
            ("a<br>b<!-- <p>no</p> -->c", "a\nbc"),
            ("<ul><li>x</li><li>y</li></ul>", "x\ny"),
            ("2 &lt; 3 &#8364; &#x41; &nope; &", "2 < 3 € A &nope; &"),
            (
                "<script>if (a < b) {}</script>after <b>bold</b> word",
                "after bold word",
            ),
            ("open <b", "open"),
            (r#"<a title="x > y">Hello</a>"#, "Hello"),
        ] {
            assert_eq!(html_text(html), text, "{html}");
        }
    }

    #[test]
    fn a_long_subject_is_cut_into_words_a_header_may_hold() {
        let subject = "é".repeat(60);
        let header = header_text(&subject);
        let mut read = Vec::new();
        for word in header.split("\r\n ") {
            assert!(word.len() <= 75, "{word}");
            let word = word
                .strip_prefix("=?UTF-8?B?")
                .unwrap()
                .strip_suffix("?=")
                .unwrap();
            read.extend(BASE64.decode(word.as_bytes()).unwrap());
        }
        assert_eq!(String::from_utf8(read).unwrap(), subject);
        // Text that looks like an encoded word would be read as one.
        assert_ne!(header_text("=?x?="), "=?x?=");
    }
}
