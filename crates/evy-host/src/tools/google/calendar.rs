//! Google Calendar. A guest sees every change of an event, so [`Item::Event`] keeps who they are.

use reqwest::Method;
use serde_json::{Map, Value, json};
use url::Url;

use super::call::{ChangedEvent, DeletedEvent, Events, NewEvent, PRIMARY, Response, When};
use super::http::{Failure, Request, below};
use super::listed::{Item, Key};
use super::settings::GOOGLE;
use super::{Session, cut};

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default()
}

/// Google's form of a time. The other form is cleared, for an event that had it.
fn time(at: &str) -> Value {
    match When::parse(at) {
        Some(When::Day(_)) => json!({"date": at, "dateTime": null}),
        _ => json!({"date": null, "dateTime": at}),
    }
}

/// Whether Google emails the guests.
fn updates(notify: bool) -> &'static str {
    if notify { "all" } else { "none" }
}

/// When `event` has its `side`, start or end.
fn at(event: &Value, side: &str) -> Option<String> {
    let side = &event[side];
    (side["dateTime"].as_str().or_else(|| side["date"].as_str())).map(str::to_owned)
}

/// What an event is, for the check of a later call on it.
fn item(event: &Value) -> Item {
    let guests = event["attendees"].as_array().into_iter().flatten();
    let organizer = &event["organizer"];
    Item::Event {
        title: text(event, "summary").to_owned(),
        start: at(event, "start"),
        guests: guests
            .filter(|guest| guest["self"] != true && guest["resource"] != true)
            .map(|guest| match text(guest, "email") {
                "" => "a guest without an address".to_owned(),
                email => email.to_owned(),
            })
            .collect(),
        organizer: (organizer["self"] != true)
            .then(|| text(organizer, "email").to_owned())
            .filter(|email| !email.is_empty()),
        etag: text(event, "etag").to_owned(),
    }
}

/// What the model is told of an event.
fn shown(event: &Value) -> Value {
    let guests = event["attendees"].as_array().into_iter().flatten();
    let mine = guests.clone().find(|guest| guest["self"] == true);
    let others: Vec<Value> = guests
        .filter(|guest| guest["self"] != true)
        .map(|guest| json!({"email": guest["email"], "answer": guest["responseStatus"]}))
        .collect();
    let (description, whole) = cut(text(event, "description"));
    json!({
        "id": event["id"],
        "title": event["summary"],
        "start": at(event, "start"),
        "end": at(event, "end"),
        "location": event["location"],
        "description": description,
        "description_is_whole": whole,
        "organizer": event["organizer"]["email"],
        "guests": others,
        "my_answer": mine.map(|guest| guest["responseStatus"].clone()),
        "repeats": event["recurringEventId"].is_string(),
    })
}

impl Session<'_> {
    fn calendar(&self, path: &[&str]) -> Url {
        below(&self.google.settings.endpoints.calendar, path)
    }

    fn events(&self, calendar: Option<&String>) -> Url {
        let calendar = calendar.map_or(PRIMARY, String::as_str);
        self.calendar(&["calendars", calendar, "events"])
    }

    fn event(&self, calendar: Option<&String>, id: &str) -> Url {
        let calendar = calendar.map_or(PRIMARY, String::as_str);
        self.calendar(&["calendars", calendar, "events", id])
    }

    /// The version the call was allowed for. The event may have been listed again since.
    fn etag(&self) -> Result<&str, Failure> {
        let unlisted = || Failure::new("List this event with calendar_events first.");
        self.version.ok_or_else(unlisted)
    }

    pub(super) async fn calendar_list(&self) -> Result<Value, Failure> {
        let mut calendars = Vec::new();
        let mut page = None;
        loop {
            let list = Request::get(self.calendar(&["users", "me", "calendarList"]))
                .with_some("pageToken", page.as_ref());
            let answer = self.send(&list).await?;
            for calendar in answer["items"].as_array().into_iter().flatten() {
                let own = calendar["summaryOverride"].as_str();
                let name = own.unwrap_or_else(|| text(calendar, "summary"));
                let key = Key::of(&self.account.email, text(calendar, "id"));
                self.google.list(
                    key,
                    Item::Calendar {
                        name: name.to_owned(),
                    },
                );
                calendars.push(json!({
                    "id": calendar["id"],
                    "name": name,
                    "main": calendar["primary"] == true,
                    "access": calendar["accessRole"],
                    "time_zone": calendar["timeZone"],
                }));
            }
            page = answer["nextPageToken"].as_str().map(str::to_owned);
            if page.is_none() {
                return Ok(json!({"calendars": calendars}));
            }
        }
    }

    pub(super) async fn calendar_events(&self, call: &Events) -> Result<Value, Failure> {
        let list = (Request::get(self.events(call.calendar.as_ref())))
            .with("singleEvents", "true")
            .with("orderBy", "startTime")
            .with("timeMin", &call.from)
            .with("timeMax", &call.to)
            .with("maxResults", GOOGLE.limits.results.to_string())
            .with_some("q", call.query.as_ref())
            .with_some("pageToken", call.page.as_ref());
        let answer = self.send(&list).await?;
        let events = answer["items"].as_array().into_iter().flatten();
        let events: Vec<Value> = events
            .map(|event| {
                self.list_event(call.calendar.as_ref(), event);
                shown(event)
            })
            .collect();
        Ok(json!({
            "time_zone": answer["timeZone"],
            "events": events,
            "next_page": answer["nextPageToken"],
        }))
    }

    /// Remembers `event`, unless Google sent nothing to remember.
    fn list_event(&self, calendar: Option<&String>, event: &Value) {
        if let Some(id) = event["id"].as_str() {
            let key = Key::event(&self.account.email, calendar, id);
            self.google.list(key, item(event));
        }
    }

    pub(super) async fn calendar_create(&self, call: &NewEvent) -> Result<Value, Failure> {
        let mut event = Map::new();
        event.insert("summary".into(), json!(call.title));
        event.insert("start".into(), time(&call.start));
        event.insert("end".into(), time(&call.end));
        for (name, value) in [
            ("location", &call.location),
            ("description", &call.description),
        ] {
            if let Some(value) = value {
                event.insert(name.into(), json!(value));
            }
        }
        let guests = call.guests();
        if !guests.is_empty() {
            let guests: Vec<Value> = guests.iter().map(|g| json!({"email": g})).collect();
            event.insert("attendees".into(), json!(guests));
        }
        let create = Request::new(Method::POST, self.events(call.calendar.as_ref()))
            .with("sendUpdates", updates(!guests.is_empty()))
            .json(Value::Object(event));
        let created = self.send(&create).await?;
        self.list_event(call.calendar.as_ref(), &created);
        Ok(json!({"created": shown(&created)}))
    }

    pub(super) async fn calendar_update(&self, call: &ChangedEvent) -> Result<Value, Failure> {
        let mut change = Map::new();
        for (name, value) in [
            ("summary", &call.title),
            ("location", &call.location),
            ("description", &call.description),
        ] {
            if let Some(value) = value {
                change.insert(name.into(), json!(value));
            }
        }
        for (name, value) in [("start", &call.start), ("end", &call.end)] {
            if let Some(value) = value {
                change.insert(name.into(), time(value));
            }
        }
        let calendar = call.calendar.as_ref();
        let update = Request::new(Method::PATCH, self.event(calendar, &call.id))
            .with("sendUpdates", updates(call.notify_guests == Some(true)))
            .only_if(self.etag()?)
            .json(Value::Object(change));
        let changed = self.send(&update).await?;
        self.list_event(calendar, &changed);
        Ok(json!({"changed": shown(&changed)}))
    }

    pub(super) async fn calendar_delete(&self, call: &DeletedEvent) -> Result<Value, Failure> {
        let calendar = call.calendar.as_ref();
        let delete = Request::new(Method::DELETE, self.event(calendar, &call.id))
            .with("sendUpdates", updates(call.notify_guests == Some(true)))
            .only_if(self.etag()?);
        self.send(&delete).await?;
        Ok(json!({"deleted": call.id}))
    }

    pub(super) async fn calendar_respond(&self, call: &Response) -> Result<Value, Failure> {
        let calendar = call.calendar.as_ref();
        let etag = self.etag()?;
        let url = self.event(calendar, &call.id);
        // A list of guests is replaced as a whole, so the others are sent back as they are.
        let event = self.send(&Request::get(url.clone())).await?;
        let mut guests = event["attendees"].as_array().cloned().unwrap_or_default();
        let Some(mine) = guests.iter_mut().find(|guest| guest["self"] == true) else {
            return Err(Failure::new("The account is not invited to this event."));
        };
        mine["responseStatus"] = json!(call.answer);
        let answer = Request::new(Method::PATCH, url)
            .with("sendUpdates", updates(true))
            .only_if(etag)
            .json(json!({"attendees": guests}));
        let answered = self.send(&answer).await?;
        self.list_event(calendar, &answered);
        Ok(json!({"answered": call.answer, "event": shown(&answered)}))
    }
}
