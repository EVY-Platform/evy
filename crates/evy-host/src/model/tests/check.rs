use axum::Json;
use tokio::sync::Notify;

use super::*;
use crate::config::defaults::MODEL;
use crate::model::check::{ModelChecks, ModelFault, ModelTarget};

/// A server that has one model, and says what each test sets.
struct Server {
    answer: Mutex<Value>,
    /// What it says of the model it was told to load.
    loaded: Mutex<Value>,
    /// The answer waits for this.
    gate: Option<Notify>,
    asked: Mutex<Vec<(String, Value)>>,
}

const HAS: &str = "small";
const CONTEXT: u64 = 4096;

async fn respond(
    State(server): State<Arc<Server>>,
    uri: axum::http::Uri,
    body: axum::body::Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    server.asked.lock().unwrap().push((path.clone(), body));
    let paths = &OLLAMA.paths;
    if path == paths.version {
        Json(json!({ "version": "1.0.0" })).into_response()
    } else if path == paths.tags {
        Json(json!({ "models": [{ "name": HAS, "model": HAS }] })).into_response()
    } else if path == paths.generate {
        Json(server.loaded.lock().unwrap().clone()).into_response()
    } else {
        if let Some(gate) = &server.gate {
            gate.notified().await;
        }
        match server.answer.lock().unwrap().clone() {
            Value::Null => {
                let error = json!({ "error": "not enough memory" });
                (StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response()
            }
            said => Json(json!({ "message": { "content": said } })).into_response(),
        }
    }
}

async fn serve_model(answer: Value, gate: Option<Notify>) -> (Arc<Server>, ModelTarget) {
    let server = Arc::new(Server {
        answer: Mutex::new(answer),
        loaded: Mutex::new(json!({ "done": true })),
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

fn checks() -> ModelChecks {
    ModelChecks::new(&Settings::defaults())
}

#[tokio::test]
async fn a_model_is_loaded_at_its_context_before_it_is_asked() {
    let (server, target) = serve_model(json!(MODEL.plain_question.answer), None).await;
    checks().server(&target.address).await.unwrap();
    checks().answers(&target).await.unwrap();
    let asked = std::mem::take(&mut *server.asked.lock().unwrap());
    let paths = &OLLAMA.paths;
    let order: Vec<&str> = asked.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        order,
        [paths.version, paths.tags, paths.generate, paths.chat]
    );
    for (path, body) in &asked[2..] {
        assert_eq!(body["model"], HAS, "{path}");
        assert_eq!(body["options"]["num_ctx"], CONTEXT, "{path}");
    }
}

#[tokio::test]
async fn a_look_at_a_model_loads_nothing() {
    let (server, target) = serve_model(Value::Null, None).await;
    checks().listed(&target).await.unwrap();
    let asked = server.asked.lock().unwrap().clone();
    assert_eq!(asked, [(OLLAMA.paths.tags.to_owned(), Value::Null)]);
    let model = "absent".to_owned();
    let absent = ModelTarget { model, ..target };
    let missing = checks().listed(&absent).await.unwrap_err();
    assert!(
        matches!(missing, ModelFault::NotListed { .. }),
        "{missing:?}"
    );
    assert_eq!(checks().answers(&absent).await, Err(missing));
}

#[tokio::test]
async fn a_model_that_answers_wrongly_or_not_at_all_is_broken() {
    let (server, target) = serve_model(json!("a number"), None).await;
    let wrong = checks().answers(&target).await;
    assert_eq!(wrong, Err(ModelFault::WrongAnswer));
    *server.answer.lock().unwrap() = Value::Null;
    let refused = checks().answers(&target).await;
    assert_eq!(
        refused,
        Err(ModelFault::Refused("not enough memory".to_owned()))
    );
    // A model that is not loaded is not asked.
    *server.loaded.lock().unwrap() = json!({ "done": false });
    let asked_before = server.asked.lock().unwrap().len();
    let unloaded = checks().answers(&target).await;
    assert_eq!(unloaded, Err(ModelFault::WrongAnswer));
    let asked = server.asked.lock().unwrap()[asked_before..].to_vec();
    let paths: Vec<&str> = asked.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, [OLLAMA.paths.tags, OLLAMA.paths.generate]);

    // The port of a server that is gone.
    let listener = std::net::TcpListener::bind(&FX.fake_ollama.bind).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let silent = checks().server(&address).await;
    assert_eq!(silent, Err(ModelFault::Silent { address }));
}

/// It took the question, so it is there: that is another failure than a server nothing answers at.
#[tokio::test]
async fn a_server_that_sends_nothing_for_too_long_is_late() {
    let (_server, target) = serve_model(Value::Null, Some(Notify::new())).await;
    let stalls = FX.timing.poll_interval;
    let settings = Settings::defaults_with(|o| o.timing.model.pull_idle_timeout = stalls).unwrap();
    let late = ModelChecks::new(&settings).answers(&target).await;
    assert_eq!(late, Err(ModelFault::Late));

    // It takes connections and answers none, not even what needs no model.
    let busy = std::net::TcpListener::bind(&FX.fake_ollama.bind).unwrap();
    let address = format!("http://{}", busy.local_addr().unwrap());
    let settings = Settings::defaults_with(|o| o.timing.checks.server_answer = stalls).unwrap();
    let checks = ModelChecks::new(&settings);
    let late = Err(ModelFault::ServerLate);
    assert_eq!(checks.server(&address).await, late);
    let target = ModelTarget { address, ..target };
    assert_eq!(checks.answers(&target).await, late);
}

#[tokio::test]
async fn a_right_answer_after_the_limit_is_too_slow() {
    let gate = Some(Notify::new());
    let (server, target) = serve_model(json!(MODEL.plain_question.answer), gate).await;
    let limit = FX.timing.poll_interval;
    let settings = Settings::defaults_with(|o| o.timing.page_subject.timeout = limit).unwrap();
    let checks = ModelChecks::new(&settings);
    let chat = || (server.asked.lock().unwrap().iter()).any(|(path, _)| path == OLLAMA.paths.chat);
    let (answered, ()) = tokio::join!(checks.answers(&target), async {
        waits::until("the question", TIMING.timeout(), chat).await;
        let asked = Instant::now();
        waits::until("the limit", TIMING.timeout(), || asked.elapsed() > limit).await;
        server.gate.as_ref().unwrap().notify_one();
    });
    let Err(ModelFault::TooSlow { took, limit: told }) = answered else {
        panic!("{answered:?}");
    };
    assert!(took > limit, "{took:?}");
    assert_eq!(told, limit);
}
