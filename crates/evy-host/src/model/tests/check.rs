use axum::Json;
use evy_contracts::fill;
use evy_contracts::model_failure::{ModelFailure, ModelQuestion};
use evy_contracts::parts::REPAIR_TEXT;
use tokio::sync::Notify;

use super::*;
use crate::config::defaults::MODEL;
use crate::model::check::{ModelChecks, ModelTarget, no_answer};

/// A server that has one model, and says what each test sets.
struct Server {
    /// To the plain question. `Null`: it refuses.
    answer: Mutex<Value>,
    /// To the warm-up. `Null`: it refuses.
    warmed: Mutex<Value>,
    /// The context the model is loaded with.
    context: Mutex<Option<u64>>,
    /// The name and the digest it is loaded under.
    loaded: Mutex<[&'static str; 2]>,
    /// The answers that wait for this.
    gate: Option<(&'static str, Notify)>,
    asked: Mutex<Vec<(String, Value)>>,
}

const HAS: &str = "small";
const DIGEST: &str = "its digest";
const CONTEXT: u64 = 4096;

/// Where the agents ask.
fn warm_up() -> String {
    format!("{}{}", MODEL.runtime_api_path, OLLAMA.paths.completions)
}

async fn respond(
    State(server): State<Arc<Server>>,
    uri: axum::http::Uri,
    body: axum::body::Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    server.asked.lock().unwrap().push((path.clone(), body));
    if let Some((held, gate)) = &server.gate
        && path.ends_with(held)
    {
        gate.notified().await;
    }
    let paths = &OLLAMA.paths;
    let answer = if path == paths.version {
        json!({ "version": "1.0.0" })
    } else if path == paths.tags {
        json!({ "models": [{ "name": HAS, "model": HAS, "digest": DIGEST }] })
    } else if path == paths.ps {
        let context = *server.context.lock().unwrap();
        let [name, digest] = *server.loaded.lock().unwrap();
        json!({ "models": [{ "name": name, "digest": digest, "context_length": context }] })
    } else if path == warm_up() {
        server.warmed.lock().unwrap().clone()
    } else {
        match server.answer.lock().unwrap().clone() {
            Value::Null => Value::Null,
            said => json!({ "message": { "content": said } }),
        }
    };
    if answer.is_null() {
        let error = json!({ "error": "not enough memory" });
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response();
    }
    Json(answer).into_response()
}

async fn serve_model(
    answer: Value,
    gate: Option<(&'static str, Notify)>,
) -> (Arc<Server>, ModelTarget) {
    let server = Arc::new(Server {
        answer: Mutex::new(answer),
        warmed: Mutex::new(json!({ "choices": [] })),
        context: Mutex::new(Some(CONTEXT)),
        loaded: Mutex::new([HAS, DIGEST]),
        gate,
        asked: Mutex::default(),
    });
    let listener = tokio::net::TcpListener::bind(&FX.fake_ollama.bind).await;
    let listener = listener.unwrap();
    let target = ModelTarget {
        address: format!("http://{}", listener.local_addr().unwrap()),
        model: HAS.to_owned(),
        context: CONTEXT,
    };
    let app = Router::new()
        .fallback(respond)
        .with_state(Arc::clone(&server));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (server, target)
}

impl Server {
    /// What it was asked since the last time.
    fn asked(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    fn paths(&self) -> Vec<String> {
        self.asked().into_iter().map(|(path, _)| path).collect()
    }
}

fn right() -> Value {
    json!(MODEL.plain_question.answer)
}

fn checks() -> ModelChecks {
    ModelChecks::new(&Settings::defaults())
}

/// The warm-up is the way the agents ask, which has no context in it.
#[tokio::test]
async fn a_cold_model_is_warmed_before_it_is_timed() {
    let (server, target) = serve_model(right(), None).await;
    checks().server(&target.address).await.unwrap();
    checks().answers(&target).await.unwrap();
    let asked = server.asked();
    let paths = &OLLAMA.paths;
    let order: Vec<&str> = asked.iter().map(|(path, _)| path.as_str()).collect();
    let warm = warm_up();
    assert_eq!(
        order,
        [paths.version, paths.tags, &warm, paths.ps, paths.chat]
    );
    let [_, _, (_, warmed), _, (_, timed)] = &asked[..] else {
        unreachable!()
    };
    assert_eq!([&warmed["model"], &timed["model"]], [HAS, HAS]);
    assert!(!warmed.to_string().contains("num_ctx"), "{warmed}");
    assert_eq!(timed["options"]["num_ctx"], CONTEXT);
}

/// Another EVY on this computer has a copy too, and Ollama loads the two once.
#[tokio::test]
async fn a_model_loaded_under_the_name_of_its_twin_works() {
    let (server, target) = serve_model(right(), None).await;
    *server.loaded.lock().unwrap() = ["twin", DIGEST];
    checks().answers(&target).await.unwrap();
    *server.loaded.lock().unwrap() = ["twin", "another"];
    let failed = checks().answers(&target).await.unwrap_err();
    assert!(
        matches!(failed, ModelFailure::NotLoaded { .. }),
        "{failed:?}"
    );
}

#[tokio::test]
async fn a_look_at_a_model_loads_nothing() {
    let (server, target) = serve_model(Value::Null, None).await;
    checks().listed(&target).await.unwrap();
    assert_eq!(server.paths(), [OLLAMA.paths.tags]);
    let model = "absent".to_owned();
    let absent = ModelTarget { model, ..target };
    let missing = checks().listed(&absent).await.unwrap_err();
    assert!(
        matches!(missing, ModelFailure::ModelMissing { .. }),
        "{missing:?}"
    );
    assert_eq!(checks().answers(&absent).await, Err(missing));
}

fn wrong(why: String) -> ModelFailure {
    let to = ModelQuestion::Plain;
    ModelFailure::WrongAnswer { to, why }
}

fn refused() -> String {
    let error = [("error", "not enough memory")];
    fill(&REPAIR_TEXT.reasons.refused, &error)
}

#[tokio::test]
async fn a_model_that_answers_wrongly_or_not_at_all_is_broken() {
    let (server, target) = serve_model(json!("a number"), None).await;
    let said = fill(&REPAIR_TEXT.reasons.said, &[("said", "a number")]);
    assert_eq!(checks().answers(&target).await, Err(wrong(said)));
    *server.answer.lock().unwrap() = json!(7);
    let shape = REPAIR_TEXT.reasons.wrong_shape.clone();
    assert_eq!(checks().answers(&target).await, Err(wrong(shape)));
    *server.answer.lock().unwrap() = Value::Null;
    assert_eq!(checks().answers(&target).await, Err(wrong(refused())));

    // One that is not loaded is asked nothing else.
    *server.warmed.lock().unwrap() = Value::Null;
    drop(server.asked());
    let unloaded = ModelFailure::NotLoaded { why: refused() };
    assert_eq!(checks().answers(&target).await, Err(unloaded));
    assert_eq!(server.paths(), [OLLAMA.paths.tags, &warm_up()]);

    // The port of a server that is gone.
    let address = format!("http://{}", dead_addr());
    let gone = checks().server(&address).await;
    assert_eq!(gone, Err(ModelFailure::silent(&address)));
}

#[tokio::test]
async fn a_smaller_loaded_context_fails_the_check_with_both_sizes() {
    let (server, target) = serve_model(right(), None).await;
    let got = CONTEXT - 1;
    *server.context.lock().unwrap() = Some(got);
    let small = ModelFailure::ContextTooSmall { got, want: CONTEXT };
    assert!(small.text().contains("4,095 of 4,096"), "{}", small.text());
    assert_eq!(checks().answers(&target).await, Err(small));
    let asked = server.paths();
    assert!(!asked.iter().any(|path| path == OLLAMA.paths.chat));

    *server.context.lock().unwrap() = None;
    let unknown = ModelFailure::NotLoaded {
        why: REPAIR_TEXT.reasons.no_context.clone(),
    };
    assert_eq!(checks().answers(&target).await, Err(unknown));
    *server.context.lock().unwrap() = Some(CONTEXT * 2);
    checks().answers(&target).await.unwrap();
}

/// It took the question, so it is there: that is another failure than a server nothing answers at.
#[tokio::test]
async fn a_server_that_sends_nothing_for_too_long_is_late() {
    let gate = Some((OLLAMA.paths.completions, Notify::new()));
    let (_server, target) = serve_model(right(), gate).await;
    let stalls = FX.timing.poll_interval;
    let settings = Settings::defaults_with(|o| o.timing.model.warm_timeout = stalls).unwrap();
    let late = ModelChecks::new(&settings).answers(&target).await;
    let why = no_answer(stalls);
    assert_eq!(late, Err(ModelFailure::NotLoaded { why }));

    // It takes connections and answers none, not even what needs no model.
    let busy = std::net::TcpListener::bind(&FX.fake_ollama.bind).unwrap();
    let address = format!("http://{}", busy.local_addr().unwrap());
    let settings = Settings::defaults_with(|o| o.timing.checks.server_answer = stalls).unwrap();
    let checks = ModelChecks::new(&settings);
    let why = REPAIR_TEXT.reasons.late.clone();
    let late = Err(ModelFailure::ServerUnreachable { why });
    assert_eq!(checks.server(&address).await, late);
    let target = ModelTarget { address, ..target };
    assert_eq!(checks.answers(&target).await, late);
}

#[tokio::test]
async fn a_late_answer_twice_is_too_slow_with_the_time_and_the_limit() {
    let gate = Some((OLLAMA.paths.chat, Notify::new()));
    let (server, target) = serve_model(right(), gate).await;
    let limit = FX.timing.poll_interval;
    let settings = Settings::defaults_with(|o| o.timing.page_subject.timeout = limit).unwrap();
    let checks = ModelChecks::new(&settings);
    let chats = || {
        let asked = server.asked.lock().unwrap();
        let chats = asked.iter().filter(|(path, _)| path == OLLAMA.paths.chat);
        chats.count()
    };
    let (answered, ()) = tokio::join!(checks.answers(&target), async {
        for times in 1..=2 {
            waits::until("the question", TIMING.timeout(), || chats() == times).await;
            let asked = Instant::now();
            waits::until("the limit", TIMING.timeout(), || asked.elapsed() > limit).await;
            server.gate.as_ref().unwrap().1.notify_one();
        }
    });
    let Err(ModelFailure::TooSlow {
        to: ModelQuestion::Plain,
        took,
        limit: told,
    }) = answered
    else {
        panic!("{answered:?}");
    };
    assert!(took > limit, "{took:?}");
    assert_eq!(told, limit);
}

/// Asks what takes each of `times`, on a clock of its own. `None`: it is never answered.
async fn timed(limit: Duration, times: &[Option<Duration>]) -> (Result<(), ModelFailure>, usize) {
    let asked = std::cell::Cell::new(0);
    let ask = || async {
        let time = times[asked.replace(asked.get() + 1)];
        let Some(time) = time else {
            return std::future::pending().await;
        };
        tokio::time::advance(time).await;
        Ok(())
    };
    let to = ModelQuestion::Request;
    let answered = checks().in_time(to, limit, ask).await;
    (answered, asked.get())
}

#[tokio::test(start_paused = true)]
async fn a_late_answer_is_asked_for_once_more_and_none_is_broken() {
    let limit = Settings::defaults().engine().intent.timeout;
    let [quick, late] = [limit / 2, limit * 2];
    assert_eq!(timed(limit, &[Some(quick)]).await, (Ok(()), 1));
    assert_eq!(timed(limit, &[Some(late), Some(quick)]).await, (Ok(()), 2));
    let why = no_answer(Settings::defaults().model().timing().check_ceiling);
    let to = ModelQuestion::Request;
    let none = ModelFailure::WrongAnswer { to, why };
    assert_eq!(timed(limit, &[None]).await, (Err(none), 1));
}
