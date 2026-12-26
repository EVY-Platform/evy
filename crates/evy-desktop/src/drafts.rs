//! What I wrote and EVY has not taken, kept in the data folder by the starter. There is one box, so
//! at most one draft of a text that was never sent. A message I sent is a draft until EVY says what
//! became of it.

use evy_host::api::{Draft, StartRequest, WaitingPrompt};
use tokio::sync::{mpsc, watch};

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

    /// What the last run of the app left, the first time it can be read: the chat it belongs to and
    /// the text for the box, with the messages EVY never took first.
    pub(crate) fn read(&mut self) -> Option<(Option<String>, String)> {
        // A starter that is gone reads nothing more.
        if self.wanted.is_some() || !self.saved.has_changed().unwrap_or(false) {
            return None;
        }
        let saved = self.saved.borrow_and_update().clone();
        self.wanted = Some(saved.clone());
        let chat = saved.iter().find_map(|draft| draft.conversation.clone());
        let (sent, typed): (Vec<_>, Vec<_>) = saved.iter().partition(|draft| draft.id.is_some());
        let text = sent.into_iter().chain(typed).map(|draft| &draft.text);
        Some((chat, join(text)))
    }

    /// The messages EVY has not taken, as one text. The box has them from then on, so
    /// they stop being drafts of their own.
    pub(crate) fn take_sent(&mut self) -> String {
        let wanted = self.wanted.clone().unwrap_or_default();
        let sent: Vec<Draft> = (wanted.into_iter())
            .filter(|draft| draft.id.is_some())
            .collect();
        let text = join(sent.iter().map(|draft| &draft.text));
        for draft in sent {
            self.remove(draft);
        }
        text
    }

    /// Makes `text` the only draft that was never sent.
    pub(crate) fn save_box(&mut self, chat: Option<String>, text: &str) {
        let next = Draft {
            conversation: chat,
            id: None,
            text: text.to_owned(),
        };
        let kept = self.wanted.as_deref().unwrap_or_default();
        let earlier: Vec<Draft> = (kept.iter())
            .filter(|draft| draft.id.is_none() && !draft.same_place(&next))
            .cloned()
            .collect();
        for draft in earlier {
            self.remove(draft);
        }
        self.save(next);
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
