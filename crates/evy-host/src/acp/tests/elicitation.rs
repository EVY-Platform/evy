use super::*;

const QUESTION: &str = "Send it?";

/// Hermes' form with `answer` as its one field.
fn form(answer: &Value) -> Value {
    json!({
        "sessionId": FX.permission.session,
        "mode": "form",
        "message": QUESTION,
        "requestedSchema": {
            "type": "object",
            "properties": {"answer": answer},
            "required": ["answer"],
        },
    })
}

fn one_of(choices: &[&str]) -> Value {
    form(&json!({"type": "string", "enum": choices}))
}

/// What `reply` to `form` writes to the agent, or why it was not taken.
fn answer_to(form: &Value, reply: PermissionReply) -> Result<Value, ResolveError> {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, _prompt) = w.prompt(&p.session);
    w.elicit(&p.ids.number, form);
    let request = asked(&mut rx);
    assert_eq!(request.title.as_deref(), Some(QUESTION));
    let taken = w.conn.resolve_permission(&request.key, reply);
    let mut answers = w.answers(&p.ids.number);
    taken.map(|()| {
        assert_eq!(answers.len(), 1, "{answers:?}");
        answers.remove(0)
    })
}

impl Wire {
    fn elicit(&self, id: &Value, params: &Value) {
        self.feed(&json!({
            "jsonrpc": RPC.jsonrpc,
            "id": id,
            "method": ACP.methods.elicitation_create,
            "params": params,
        }));
    }
}

#[test]
fn an_agent_is_told_that_a_form_can_be_answered() {
    let params = to_params(&initialize_request()).unwrap();
    let offered = &params["clientCapabilities"]["elicitation"];
    assert_eq!(*offered, json!({"form": {}}));
}

#[test]
fn a_form_is_answered_with_the_text_of_the_choice() {
    let chosen = |option: &str| PermissionReply::Selected(option.to_owned());
    let accepted = |answer: Value| Ok(json!({"action": "accept", "content": {"answer": answer}}));
    let choices = one_of(&["Yes", "No"]);
    assert_eq!(
        answer_to(&choices, chosen("choice-1")),
        accepted(json!("No"))
    );
    let several = form(&json!({"type": "array", "items": {"enum": ["Yes", "No"]}}));
    assert_eq!(
        answer_to(&several, chosen("choice-0")),
        accepted(json!(["Yes"]))
    );
    assert_eq!(
        answer_to(&choices, chosen("skip")),
        Ok(json!({"action": "decline"}))
    );
    assert_eq!(
        answer_to(&choices, PermissionReply::Cancelled),
        Ok(json!({"action": "cancel"}))
    );
}

/// Text is for a question without choices: it could say what none of them does.
#[test]
fn only_a_form_without_choices_takes_text() {
    let text = || PermissionReply::Text("ALLOW_ONCE".to_owned());
    let open = form(&json!({"type": "string"}));
    assert_eq!(
        answer_to(&open, text()),
        Ok(json!({"action": "accept", "content": {"answer": "ALLOW_ONCE"}}))
    );
    let choices = one_of(&["Yes", "No"]);
    assert_eq!(answer_to(&choices, text()), Err(ResolveError::NotOffered));

    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, _prompt) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let permission = asked(&mut rx);
    assert_eq!(
        w.conn.resolve_permission(&permission.key, text()),
        Err(ResolveError::NotOffered)
    );
}

#[test]
fn a_form_that_cannot_be_shown_whole_is_cancelled_at_once() {
    let mut two_fields = one_of(&["Yes"]);
    two_fields["requestedSchema"]["properties"]["password"] = json!({"type": "string"});
    let mut elsewhere = one_of(&["Yes"]);
    elsewhere["mode"] = json!("url");
    let mut silent = one_of(&["Yes"]);
    silent["message"] = Value::Null;
    let nameless = form(&json!({"type": "string", "enum": ["Yes", " "]}));
    let mut secret = form(&json!({"type": "string"}));
    secret["requestedSchema"]["properties"] = json!({"password": {"type": "string"}});
    let [number, yes_or_no, untyped, any_list] = [
        json!({"type": "number"}),
        json!({"type": "boolean"}),
        json!({"title": "Answer"}),
        json!({"type": "array", "items": {"type": "string"}}),
    ]
    .map(|answer| form(&answer));

    let p = &FX.permission;
    for params in [
        two_fields, elsewhere, silent, nameless, secret, number, yes_or_no, untyped, any_list,
    ] {
        let mut w = wire();
        let (mut rx, _prompt) = w.prompt(&p.session);
        w.elicit(&p.ids.number, &params);
        assert!(seen(&mut rx).is_empty(), "{params}");
        let cancelled = [json!({"action": "cancel"})];
        assert_eq!(w.answers(&p.ids.number), cancelled, "{params}");
    }
}

/// The answer that grants nothing has the form's own shape, however the question ends.
#[test]
fn a_form_that_waits_is_cancelled_with_its_prompt() {
    let p = &FX.permission;
    let mut w = wire();
    w.elicit(&p.ids.number, &one_of(&["Yes"]));
    let cancelled = [json!({"action": "cancel"})];
    assert_eq!(w.answers(&p.ids.number), cancelled, "no prompt runs");

    let (mut rx, _prompt) = w.prompt(&p.session);
    w.elicit(&p.ids.number, &one_of(&["Yes"]));
    let request = asked(&mut rx);
    w.dispatcher.finish(p.close_reason.clone(), &w.closed);
    assert_eq!(w.answers(&p.ids.number), cancelled, "it closed");
    let late = PermissionReply::Selected("choice-0".to_owned());
    assert_eq!(
        w.conn.resolve_permission(&request.key, late),
        Err(ResolveError::PromptEnded)
    );
}
