//! What I wrote and EVY has not taken, kept in the data folder by the starter. Each chat has a box of
//! its own, whose text is a draft. A message I sent is one too, until EVY says what became of it.

use std::collections::BTreeMap;

use evy_host::api::{Draft, StartRequest, WaitingPrompt};
use tokio::sync::{mpsc, watch};

/// The boxes of the chats that are not on screen, by the chat (`None`: a new one). None is empty.
#[derive(Clone, Debug, Default)]
pub(crate) struct Boxes(BTreeMap<Option<String>, KeptBox>);

#[derive(Clone, Debug, Default)]
pub(crate) struct KeptBox {
    pub(crate) text: String,
    /// Why it has a message back, which I have not seen.
    pub(crate) notice: Option<String>,
}

impl Boxes {
    pub(crate) fn put(&mut self, chat: Option<String>, kept: KeptBox) {
        if kept.text.trim().is_empty() {
            self.0.remove(&chat);
        } else {
            self.0.insert(chat, kept);
        }
    }

    /// Puts `text` in the box of `chat`, before what is there, for the reason `notice`. Returns all of
    /// it.
    pub(crate) fn put_before(
        &mut self,
        chat: Option<String>,
        text: &str,
        notice: Option<String>,
    ) -> String {
        let mut kept = self.take(chat.as_ref());
        kept.text = join([text, &kept.text]);
        kept.notice = notice.or(kept.notice);
        let all = kept.text.clone();
        self.put(chat, kept);
        all
    }

    pub(crate) fn take(&mut self, chat: Option<&String>) -> KeptBox {
        self.0.remove(&chat.cloned()).unwrap_or_default()
    }

    /// The chats that have an id, with their texts.
    pub(crate) fn chats(&self) -> impl Iterator<Item = (&str, &str)> {
        (self.0.iter()).filter_map(|(chat, kept)| Some((chat.as_deref()?, kept.text.as_str())))
    }
}

#[derive(Debug)]
pub(crate) struct Drafts {
    requests: mpsc::UnboundedSender<StartRequest>,
    /// What the data folder has.
    pub(crate) saved: watch::Receiver<Vec<Draft>>,
    /// What it must have. `None` until the data folder is open: then nothing can be saved, and what I
    /// type stays in the box.
    wanted: Option<Vec<Draft>>,
}

impl Drafts {
    pub(crate) fn new(
        requests: mpsc::UnboundedSender<StartRequest>,
        saved: watch::Receiver<Vec<Draft>>,
    ) -> Drafts {
        Drafts {
            requests,
            saved,
            wanted: None,
        }
    }

    /// What the last run of the app left, the first time it can be read: the text for the box of each
    /// chat, with the messages EVY never took first.
    pub(crate) fn read(&mut self) -> Option<Vec<(Option<String>, String)>> {
        // A starter that is gone reads nothing more.
        if self.wanted.is_some() || !self.saved.has_changed().unwrap_or(false) {
            return None;
        }
        let saved = self.saved.borrow_and_update().clone();
        let boxes = by_chat(&saved);
        self.wanted = Some(saved);
        Some(boxes)
    }

    /// The messages EVY has not taken, as one text for the box of each chat. The boxes have them from
    /// then on, so they stop being drafts of their own.
    pub(crate) fn take_sent(&mut self) -> Vec<(Option<String>, String)> {
        let wanted = self.wanted.clone().unwrap_or_default();
        let sent: Vec<Draft> = (wanted.into_iter())
            .filter(|draft| draft.id.is_some())
            .collect();
        let boxes = by_chat(&sent);
        for draft in sent {
            self.remove(draft);
        }
        boxes
    }

    /// Makes `text` the draft in the box of `chat`.
    pub(crate) fn save_box(&mut self, chat: Option<String>, text: &str) {
        self.save(Draft {
            conversation: chat,
            id: None,
            // One of blanks only is empty.
            text: join([text]),
        });
    }

    pub(crate) fn sent(&mut self, prompt: &WaitingPrompt) {
        self.save(Draft {
            conversation: Some(prompt.conversation_id.clone()),
            id: Some(prompt.message_id.clone()),
            text: prompt.text.clone(),
        });
    }

    /// EVY took the message `id`, or gave it back.
    pub(crate) fn answered(&mut self, id: &str) {
        let wanted = self.wanted.as_deref().unwrap_or_default();
        let draft = (wanted.iter()).find(|draft| draft.id.as_deref() == Some(id));
        if let Some(draft) = draft.cloned() {
            self.remove(draft);
        }
    }

    fn remove(&mut self, draft: Draft) {
        self.save(Draft {
            text: String::new(),
            ..draft
        });
    }

    fn save(&mut self, draft: Draft) {
        let Some(wanted) = &mut self.wanted else {
            return;
        };
        let place = wanted.iter().position(|saved| saved.same_place(&draft));
        if place.map_or("", |at| wanted[at].text.as_str()) == draft.text {
            return;
        }
        match place {
            Some(at) if draft.text.is_empty() => drop(wanted.remove(at)),
            Some(at) => wanted[at] = draft.clone(),
            None => wanted.push(draft.clone()),
        }
        if self.requests.send(StartRequest::SaveDraft(draft)).is_err() {
            eprintln!("evy: a draft could not be saved: the task that starts EVY is gone");
        }
    }

    /// Whether the data folder has all of it. `None`: it is not open yet.
    pub(crate) fn all_saved(&self) -> Option<bool> {
        (self.wanted.as_ref()).map(|wanted| *self.saved.borrow() == *wanted)
    }
}

/// The text `drafts` make in the box of each chat, sent messages first. The chats are in the order of
/// their first draft.
fn by_chat(drafts: &[Draft]) -> Vec<(Option<String>, String)> {
    let mut boxes: Vec<(Option<String>, String)> = Vec::new();
    let (sent, typed): (Vec<_>, Vec<_>) = drafts.iter().partition(|draft| draft.id.is_some());
    for draft in drafts {
        if !boxes.iter().any(|(chat, _)| *chat == draft.conversation) {
            boxes.push((draft.conversation.clone(), String::new()));
        }
    }
    for draft in sent.into_iter().chain(typed) {
        for (_, text) in boxes
            .iter_mut()
            .filter(|(chat, _)| *chat == draft.conversation)
        {
            *text = join([&*text, &draft.text]);
        }
    }
    boxes
}

/// `texts` below each other, without the empty ones.
pub(crate) fn join(texts: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let mut all = String::new();
    for text in texts {
        let text = text.as_ref();
        if !text.trim().is_empty() {
            all.push_str(if all.is_empty() { "" } else { "\n" });
            all.push_str(text);
        }
    }
    all
}
