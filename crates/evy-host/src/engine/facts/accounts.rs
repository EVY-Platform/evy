//! The facts of an account tool's call: whose account it is on, what it touches there and who else
//! gets something of it. What an id stands for comes from what EVY itself listed, never from the model.

use evy_contracts::Denial;
use evy_contracts::accounts::AccountAction;
use serde_json::Value;

use super::contract::TOOL_FACTS;
use crate::engine::policy::table::{Audience, EffectKind};
use crate::engine::policy::{Beside, Destination, Effect, Facts, Place, Scope};
use crate::tools::google::Google;
use crate::tools::google::call::{self, Call, Letter, OneNote};
use crate::tools::google::listed::{Item, Key, is_main};

evy_contracts::wire_enum! {
    /// One line of what a question shows of a call.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub(crate) enum Line {
        Account => "account",
        Calendar => "calendar",
        To => "to",
        Cc => "cc",
        Bcc => "bcc",
        Subject => "subject",
        Message => "message",
        Answers => "answers",
        Emails => "emails",
        Add => "add",
        Remove => "remove",
        Event => "event",
        Title => "title",
        Start => "start",
        End => "end",
        Location => "location",
        Description => "description",
        Guests => "guests",
        Emailed => "emailed",
        Organizer => "organizer",
        Answer => "answer",
        Note => "note",
        Search => "search",
    }
}

/// What a question shows of an account tool's call.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub action: AccountAction,
    pub holder: String,
    pub lines: Vec<(Line, String)>,
}

impl Step {
    /// The call of `tool` in one line: what it touches, and not the text it writes.
    pub(crate) fn words(&self, tool: &str) -> String {
        let written = [Line::Message, Line::Description];
        let lines = (self.lines.iter())
            .filter(|(line, _)| !written.contains(line))
            .map(|(line, text)| format!("{}: {text}", line.as_str()));
        format!("{tool} {}", lines.collect::<Vec<_>>().join(", "))
    }

    fn line(&mut self, line: Line, text: &str) {
        self.lines.push((line, text.to_owned()));
    }

    fn some(&mut self, line: Line, text: Option<&String>) {
        if let Some(text) = text {
            self.line(line, text);
        }
    }

    fn all(&mut self, line: Line, names: &[String]) {
        if !names.is_empty() {
            self.line(line, &names.join(", "));
        }
    }

    /// Who has the event, and whether Google emails them about the step.
    fn guests(&mut self, guests: &[String], notify: Option<bool>) {
        self.all(Line::Guests, guests);
        if notify == Some(true) {
            self.all(Line::Emailed, guests);
        }
    }

    fn letter(&mut self, letter: &Letter) {
        self.all(Line::To, &letter.to);
        self.all(Line::Cc, &letter.cc);
        self.all(Line::Bcc, &letter.bcc);
        self.line(Line::Subject, &letter.subject);
        self.line(Line::Message, &letter.body);
    }
}

/// Who gets something of a call besides the owner.
struct Reached {
    who: Vec<String>,
    audience: Audience,
}

/// Completes `facts`, those of a call of the tool `action` as the contract gives them, with the account
/// and what the call touches in it.
pub(super) fn account(
    action: AccountAction,
    nature: &str,
    mut facts: Facts,
    arguments: &Value,
    google: &Google,
) -> Result<(Facts, Step), Denial> {
    let call = Call::parse(action, arguments).ok_or(Denial::BadArguments)?;
    let holder =
        (call.holder().and_then(|holder| google.holder(holder))).ok_or(Denial::UnknownAccount)?;
    let mut step = Step {
        action,
        holder: holder.clone(),
        lines: vec![(Line::Account, holder.clone())],
    };
    if let Some(Reached { who, audience }) =
        describe(&call, &holder, google, &mut step, &mut facts)?
    {
        let who = Some(who.join(", "));
        facts.destination = Destination::new(Place::External, who).expect("someone is reached");
        facts.audience = audience;
        // It has no name: my words can name one person it goes to, and not that there is no other. So
        // what I asked for never covers it, and I see who it goes to first.
        facts.resource.names.clear();
    } else {
        // Only one account can be meant by "my email".
        if google.connected() == [holder.clone()] {
            let names = TOOL_FACTS.accounts.names.get(nature);
            (facts.resource.names).extend(names.into_iter().flatten().cloned());
        }
        facts.resource.names.push(holder.clone());
    }
    facts.resource.beside = beside(&holder, nature, google);
    facts.account = Some(holder);
    Ok((facts, step))
}

fn beside(holder: &str, nature: &str, google: &Google) -> Beside {
    let names = &TOOL_FACTS.accounts.names;
    let mut accounts = google.connected();
    accounts.retain(|account| account != holder);
    let Some(service) = names.get(nature) else {
        return Beside {
            accounts,
            ..Beside::default()
        };
    };
    let others = names.values().flatten();
    Beside {
        accounts,
        service: service.clone(),
        services: (others.filter(|name| !service.contains(name)))
            .cloned()
            .collect(),
    }
}

/// How a question calls the calendar `id` of `holder`, or nothing for the main one. Others may see
/// what is in any calendar but that one, and EVY cannot look up who does.
fn other_calendar(holder: &str, id: Option<&String>, google: &Google) -> Option<String> {
    let id = id?;
    if is_main(holder, id) {
        return None;
    }
    Some(match google.listed(&Key::of(holder, id)) {
        Some(Item::Calendar { name }) => format!("{name} ({id})"),
        _ => id.clone(),
    })
}

/// Adds what `call` touches to `step` and `facts`. The answer is who it reaches. It is
/// refused when it names something EVY did not list.
fn describe(
    call: &Call,
    holder: &str,
    google: &Google,
    step: &mut Step,
    facts: &mut Facts,
) -> Result<Option<Reached>, Denial> {
    let email = |id: &str| match google.listed(&Key::of(holder, id)) {
        Some(Item::Email { subject, from }) => Ok(format!("{subject} ({from})")),
        _ => Err(Denial::NotListed),
    };
    let note = |id: &str| match google.listed(&Key::of(holder, id)) {
        Some(Item::Note { title }) => Ok(title),
        _ => Err(Denial::NotListed),
    };
    match call {
        Call::EmailSearch(call) => step.line(Line::Search, &call.query),
        Call::NotesSearch(call) => step.some(Line::Search, call.query.as_ref()),
        Call::NotesAppFind(call) => step.some(Line::Search, call.query.as_ref()),
        Call::EmailRead(call) => {
            step.line(Line::Emails, &email(&call.id)?);
            facts.resource.document = Some(call.id.clone());
        }
        Call::NotesRead(call::Item { id, .. }) | Call::NotesAppRead(OneNote { id, .. }) => {
            step.line(Line::Note, &note(id)?);
            facts.resource.document = Some(id.clone());
        }
        Call::EmailDraft(letter) | Call::EmailSend(letter) => {
            step.letter(letter);
            if let Some(id) = &letter.reply_to {
                step.line(Line::Answers, &email(id)?);
            }
            if matches!(call, Call::EmailSend(_)) {
                return Ok(Some(Reached {
                    who: letter.recipients().into_iter().map(str::to_owned).collect(),
                    audience: Audience::New,
                }));
            }
        }
        Call::EmailOrganize(call) => {
            several(&call.ids, email, step, facts)?;
            step.all(Line::Add, &call.add);
            step.all(Line::Remove, &call.remove);
        }
        Call::EmailTrash(call) => several(&call.ids, email, step, facts)?,
        Call::CalendarEvents(call) => {
            let calendar = other_calendar(holder, call.calendar.as_ref(), google);
            step.some(Line::Calendar, calendar.as_ref());
            step.line(Line::Start, &call.from);
            step.line(Line::End, &call.to);
            step.some(Line::Search, call.query.as_ref());
        }
        Call::CalendarCreate(call) => {
            let calendar = other_calendar(holder, call.calendar.as_ref(), google);
            step.some(Line::Calendar, calendar.as_ref());
            step.line(Line::Title, &call.title);
            step.line(Line::Start, &call.start);
            step.line(Line::End, &call.end);
            step.some(Line::Location, call.location.as_ref());
            step.some(Line::Description, call.description.as_ref());
            step.all(Line::Guests, &call.guests);
            if !call.guests.is_empty() {
                facts.effect = shared();
                return Ok(Some(Reached {
                    who: call.guests.clone(),
                    audience: Audience::New,
                }));
            }
            if let Some(calendar) = calendar {
                facts.effect = shared();
                return Ok(Some(Reached {
                    who: vec![calendar],
                    audience: Audience::Existing,
                }));
            }
        }
        Call::CalendarUpdate(call) => {
            let event = event(
                call.calendar.as_ref(),
                &call.id,
                holder,
                google,
                step,
                facts,
            )?;
            step.some(Line::Title, call.title.as_ref());
            step.some(Line::Start, call.start.as_ref());
            step.some(Line::End, call.end.as_ref());
            step.some(Line::Location, call.location.as_ref());
            step.some(Line::Description, call.description.as_ref());
            step.guests(&event.guests, call.notify_guests);
            let reached = existing(event.guests, event.calendar);
            if reached.is_some() {
                facts.effect = shared();
            }
            return Ok(reached);
        }
        Call::CalendarDelete(call) => {
            let event = event(
                call.calendar.as_ref(),
                &call.id,
                holder,
                google,
                step,
                facts,
            )?;
            step.guests(&event.guests, call.notify_guests);
            return Ok(existing(event.guests, event.calendar));
        }
        Call::CalendarRespond(call) => {
            let event = event(
                call.calendar.as_ref(),
                &call.id,
                holder,
                google,
                step,
                facts,
            )?;
            step.line(Line::Answer, call.answer.as_str());
            step.some(Line::Organizer, event.organizer.as_ref());
            // The owner's own event tells its guests.
            let who = event.organizer.map_or(event.guests, |one| vec![one]);
            return Ok(existing(who, event.calendar));
        }
        Call::NotesCreate(call) => {
            step.line(Line::Title, &call.title);
            step.line(Line::Message, &call.body);
        }
        Call::NotesAppend(call) => {
            step.line(Line::Note, &note(&call.id)?);
            step.line(Line::Message, &call.text);
            facts.resource.document = Some(call.id.clone());
        }
        Call::CalendarList(_) | Call::Accounts | Call::NotesAppAccounts => {}
    }
    Ok(None)
}

/// Who has the event a call changes or answers.
struct Attended {
    /// Where it is, unless that is the main calendar.
    calendar: Option<String>,
    guests: Vec<String>,
    organizer: Option<String>,
}

/// Adds the event `id` of `calendar` to `step` and `facts`, in the version EVY listed.
fn event(
    calendar: Option<&String>,
    id: &str,
    holder: &str,
    google: &Google,
    step: &mut Step,
    facts: &mut Facts,
) -> Result<Attended, Denial> {
    let Some(Item::Event {
        title,
        start,
        guests,
        organizer,
        etag,
    }) = google.listed(&Key::event(holder, calendar, id))
    else {
        return Err(Denial::NotListed);
    };
    facts.resource.document = Some(id.to_owned());
    facts.resource.names.push(title.clone());
    facts.target_version = Some(etag);
    let calendar = other_calendar(holder, calendar, google);
    step.some(Line::Calendar, calendar.as_ref());
    let event = start.map_or(title.clone(), |start| format!("{title} ({start})"));
    step.line(Line::Event, &event);
    Ok(Attended {
        calendar,
        guests,
        organizer,
    })
}

/// Whom a step on an event reaches. Its guests have it in their own calendars, so they see a change or
/// a deletion whether or not Google emails them. So do those a calendar is shared with.
fn existing(mut who: Vec<String>, calendar: Option<String>) -> Option<Reached> {
    if who.is_empty() {
        who.extend(calendar);
    }
    (!who.is_empty()).then_some(Reached {
        who,
        audience: Audience::Existing,
    })
}

fn shared() -> Effect {
    Effect::new(EffectKind::Share, None).expect("not a payment")
}

/// Every email of `ids`, which are one resource or several at once.
fn several(
    ids: &[String],
    email: impl Fn(&str) -> Result<String, Denial>,
    step: &mut Step,
    facts: &mut Facts,
) -> Result<(), Denial> {
    let emails: Vec<String> = ids.iter().map(|id| email(id)).collect::<Result<_, _>>()?;
    step.line(Line::Emails, &emails.join("\n"));
    match ids {
        [id] => facts.resource.document = Some(id.clone()),
        _ => facts.resource.scope = Scope::Bulk,
    }
    Ok(())
}

#[cfg(test)]
mod tests;
