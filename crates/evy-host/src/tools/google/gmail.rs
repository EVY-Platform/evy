//! Email, and the Apple notes Gmail keeps under a label of their own. Each is kept out of the other's
//! tools: I allow them apart.

use std::collections::HashMap;

use evy_contracts::utc::format_utc_ms;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use reqwest::Method;
use serde_json::{Value, json};
use url::Url;

use super::call::{Emails, Item as OneItem, Labels, Letter, NotesSearch, Search};
use super::http::{Failure, Request, below};
use super::listed::Item;
use super::mime::{self, Answered, compose, content, header};
use super::settings::GOOGLE;
use super::{Session, cut};

/// Gmail's label ids by name.
struct LabelIds(HashMap<String, String>);

impl LabelIds {
    /// Gmail's own labels have their name as id, in capitals.
    fn find(&self, name: &str) -> Option<&str> {
        let name = name.trim();
        (self.0.iter())
            .find(|(known, _)| known.eq_ignore_ascii_case(name))
            .map(|(_, id)| id.as_str())
    }

    fn notes(&self) -> Option<&str> {
        self.find(&GOOGLE.notes_label)
    }
}

fn has_label(message: &Value, id: Option<&str>) -> bool {
    let labels = message["labelIds"].as_array();
    id.is_some_and(|id| labels.is_some_and(|labels| labels.iter().any(|label| label == id)))
}

fn sent_at(message: &Value) -> Option<String> {
    let ms = message["internalDate"].as_str()?.parse().ok()?;
    Some(format_utc_ms(ms))
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default()
}

impl Session<'_> {
    fn gmail(&self, path: &[&str]) -> Url {
        below(&self.google.settings.endpoints.gmail, path)
    }

    async fn labels(&self) -> Result<LabelIds, Failure> {
        let answer = self.send(&Request::get(self.gmail(&["labels"]))).await?;
        let labels = answer["labels"].as_array().into_iter().flatten();
        let named = labels.map(|label| {
            let id = text(label, "id").to_owned();
            (text(label, "name").to_owned(), id)
        });
        Ok(LabelIds(named.collect()))
    }

    /// One page of the messages `list` asks for, with their headers, in Gmail's order.
    async fn messages(&self, list: Request) -> Result<(Vec<Value>, Value), Failure> {
        let most = GOOGLE.limits.results;
        let page = self
            .send(&list.with("maxResults", most.to_string()))
            .await?;
        let ids = page["messages"].as_array().cloned().unwrap_or_default();
        let read = |message: Value| async move {
            let id = text(&message, "id").to_owned();
            let one = (Request::get(self.gmail(&["messages", &id])).with("format", "metadata"))
                .with("metadataHeaders", "From")
                .with("metadataHeaders", "To")
                .with("metadataHeaders", "Subject");
            self.send(&one).await
        };
        let messages = (stream::iter(ids).map(read).buffered(most))
            .try_collect()
            .await?;
        Ok((messages, page["nextPageToken"].clone()))
    }

    pub(super) async fn email_search(&self, call: &Search) -> Result<Value, Failure> {
        let notes = &GOOGLE.notes_label;
        // The query in brackets, so that an OR in it cannot let the notes back in.
        let query = match call.query.trim() {
            "" => format!("-label:{notes}"),
            query => format!("({query}) -label:{notes}"),
        };
        let list = (Request::get(self.gmail(&["messages"])).with("q", query))
            .with_some("pageToken", call.page.as_ref());
        let (labels, found) = tokio::try_join!(self.labels(), self.messages(list))?;
        let (messages, next) = found;
        let emails: Vec<Value> = (messages.iter())
            .filter(|message| !has_label(message, labels.notes()))
            .map(|message| {
                let id = text(message, "id");
                let top = &message["payload"];
                let (from, subject) = (header(top, "From"), header(top, "Subject"));
                self.list(
                    id,
                    Item::Email {
                        subject: subject.to_owned(),
                        from: from.to_owned(),
                    },
                );
                json!({
                    "id": id,
                    "from": from,
                    "to": header(top, "To"),
                    "subject": subject,
                    "date": sent_at(message),
                    "first_words": mime::html_text(text(message, "snippet")),
                    "unread": has_label(message, Some("UNREAD")),
                })
            })
            .collect();
        Ok(json!({"emails": emails, "next_page": next}))
    }

    /// The whole message `id`, and whether it is a note.
    async fn message(&self, id: &str) -> Result<(LabelIds, Value, bool), Failure> {
        let message = Request::get(self.gmail(&["messages", id])).with("format", "full");
        let (labels, message) = tokio::try_join!(self.labels(), self.send(&message))?;
        let is_note = has_label(&message, labels.notes());
        Ok((labels, message, is_note))
    }

    pub(super) async fn email_read(&self, call: &OneItem) -> Result<Value, Failure> {
        let (labels, message, is_note) = self.message(&call.id).await?;
        if is_note {
            return Err(Failure::new("This is a note: read it with notes_read."));
        }
        let top = &message["payload"];
        let content = content(top);
        let (body, whole) = cut(&content.text);
        let named = (labels.0.iter())
            .filter(|(_, id)| has_label(&message, Some(id)))
            .map(|(name, _)| name);
        Ok(json!({
            "id": call.id,
            "from": header(top, "From"),
            "to": header(top, "To"),
            "cc": header(top, "Cc"),
            "reply_to": header(top, "Reply-To"),
            "subject": header(top, "Subject"),
            "date": sent_at(&message),
            "labels": named.collect::<Vec<_>>(),
            "text": body,
            "text_is_whole": whole && content.whole,
            "attachments": content.attachments,
        }))
    }

    /// `letter` as Gmail takes it: its text, and the thread of the email it answers.
    async fn written(&self, letter: &Letter) -> Result<Value, Failure> {
        let from = &self.account.email;
        let Some(id) = &letter.reply_to else {
            return Ok(json!({"raw": compose(from, letter, None)}));
        };
        let headers = (Request::get(self.gmail(&["messages", id])).with("format", "metadata"))
            .with("metadataHeaders", "Message-ID")
            .with("metadataHeaders", "References");
        let message = self.send(&headers).await?;
        let top = &message["payload"];
        let answered = Answered {
            message_id: header(top, "Message-ID").trim().to_owned(),
            references: header(top, "References").to_owned(),
        };
        // Without an id of its own nothing can point at it.
        let answered = Some(&answered).filter(|a| !a.message_id.is_empty());
        Ok(json!({
            "raw": compose(from, letter, answered),
            "threadId": message["threadId"],
        }))
    }

    pub(super) async fn email_draft(&self, letter: &Letter) -> Result<Value, Failure> {
        let message = self.written(letter).await?;
        let draft = Request::new(Method::POST, self.gmail(&["drafts"]));
        let saved = self.send(&draft.json(json!({"message": message}))).await?;
        Ok(json!({"draft": saved["id"], "sent": false}))
    }

    pub(super) async fn email_send(&self, letter: &Letter) -> Result<Value, Failure> {
        let message = self.written(letter).await?;
        let send = Request::new(Method::POST, self.gmail(&["messages", "send"]));
        let sent = self.send(&send.json(message)).await?;
        Ok(json!({"sent": true, "id": sent["id"], "to": letter.recipients()}))
    }

    pub(super) async fn email_organize(&self, call: &Labels) -> Result<Value, Failure> {
        let labels = self.labels().await?;
        let ids = |names: &[String]| -> Result<Vec<String>, Failure> {
            let id = |name: &String| labels.find(name).map(str::to_owned);
            (names.iter())
                .map(|name| {
                    id(name).ok_or_else(|| {
                        let mut known: Vec<&str> = labels.0.keys().map(String::as_str).collect();
                        known.sort_unstable();
                        let known = known.join(", ");
                        Failure::new(format!("No label is called {name}. There are: {known}"))
                    })
                })
                .collect()
        };
        let (add, remove) = (ids(call.add())?, ids(call.remove())?);
        self.relabel(&call.ids, &add, &remove).await?;
        Ok(json!({"changed": call.ids.len()}))
    }

    pub(super) async fn email_trash(&self, call: &Emails) -> Result<Value, Failure> {
        let (add, remove) = (["TRASH".to_owned()], ["INBOX".to_owned()]);
        self.relabel(&call.ids, &add, &remove).await?;
        Ok(json!({"moved_to_bin": call.ids.len()}))
    }

    /// Changes all of `ids` in one request, so that none is left out when it fails.
    async fn relabel(
        &self,
        ids: &[String],
        add: &[String],
        drop: &[String],
    ) -> Result<(), Failure> {
        let change = Request::new(Method::POST, self.gmail(&["messages", "batchModify"]));
        let body = json!({"ids": ids, "addLabelIds": add, "removeLabelIds": drop});
        self.send(&change.json(body)).await.map(|_| ())
    }

    pub(super) async fn notes_search(&self, call: &NotesSearch) -> Result<Value, Failure> {
        let labels = self.labels().await?;
        let Some(notes) = labels.notes() else {
            return Err(no_notes());
        };
        let list = (Request::get(self.gmail(&["messages"])).with("labelIds", notes))
            .with_some("q", call.query.as_ref())
            .with_some("pageToken", call.page.as_ref());
        let (messages, next) = self.messages(list).await?;
        let notes: Vec<Value> = (messages.iter())
            .filter(|message| has_label(message, Some(notes)))
            .map(|message| {
                let (id, title) = (text(message, "id"), header(&message["payload"], "Subject"));
                self.list(
                    id,
                    Item::Note {
                        title: title.to_owned(),
                    },
                );
                json!({
                    "id": id,
                    "title": title,
                    "date": sent_at(message),
                    "first_words": mime::html_text(text(message, "snippet")),
                })
            })
            .collect();
        Ok(json!({"notes": notes, "next_page": next}))
    }

    pub(super) async fn notes_read(&self, call: &OneItem) -> Result<Value, Failure> {
        let (_, message, is_note) = self.message(&call.id).await?;
        if !is_note {
            return Err(Failure::new("This is no note: read it with email_read."));
        }
        let top = &message["payload"];
        let content = content(top);
        let (body, whole) = cut(&content.text);
        Ok(json!({
            "id": call.id,
            "title": header(top, "Subject"),
            "date": sent_at(&message),
            "text": body,
            "text_is_whole": whole && content.whole,
            "attachments": content.attachments,
        }))
    }
}

fn no_notes() -> Failure {
    Failure::new(
        "This account keeps no Apple notes. The owner can turn Notes on for it in the Internet Accounts settings of the Mac or iPhone. Notes kept in iCloud are not in Gmail.",
    )
}
