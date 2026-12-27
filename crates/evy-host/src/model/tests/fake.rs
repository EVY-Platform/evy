//! An Ollama on this computer that has the models a test gives it, and makes and downloads others.

use futures::StreamExt as _;

use super::*;

#[derive(Default)]
pub(super) struct Fake {
    /// Answer at all (every endpoint returns 503 otherwise).
    pub(super) up: AtomicBool,
    /// Also answer once this file exists (set by a fake `ollama serve` script).
    pub(super) up_marker: Option<PathBuf>,
    pub(super) tags: Mutex<Vec<String>>,
    pub(super) ps: Mutex<Value>,
    /// NDJSON lines `/api/pull` streams, one per `pull_line_interval`.
    pub(super) pull_lines: Vec<Value>,
    /// Overrides the fixture's `pull_line_interval`.
    pub(super) pull_line_interval: Option<Duration>,
    /// `/api/pull` goes silent after this many lines (0: before sending the headers).
    pub(super) pull_stall_after: Option<usize>,
    pub(super) pull_bodies: Mutex<Vec<Value>>,
    pub(super) ps_calls: AtomicUsize,
    /// A model loads: `/api/ps` does not answer, and everything else does.
    pub(super) loading: AtomicBool,
    /// What each model has now that changed since it was there first.
    pub(super) digests: Mutex<BTreeMap<String, String>>,
    /// Each model that was made, by its name.
    pub(super) made: Mutex<BTreeMap<String, Value>>,
    pub(super) create_bodies: Mutex<Vec<Value>>,
    /// When each `/api/version` request arrived, answered or not.
    pub(super) version_calls: Mutex<Vec<Instant>>,
}

impl Fake {
    fn is_up(&self) -> bool {
        self.up.load(Ordering::SeqCst) || self.up_marker.as_ref().is_some_and(|p| p.exists())
    }
}

pub(super) fn loaded_ps(ctx: u64) -> Value {
    let model = copy_name();
    let f = &FX.fake_ollama;
    json!({"models":[{"name":model,"model":model,"size":f.size,"context_length":ctx,"runner":f.runner,
                          "details":{"format":f.format,"quantization_level":f.quantization_level}}]})
}

fn digest_of(model: &str) -> String {
    format!("digest of {model}")
}

pub(super) fn no_models() -> Value {
    FX.real.empty_ps.clone()
}

fn unavailable() -> Response {
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

async fn version(State(f): State<Arc<Fake>>) -> Response {
    f.version_calls.lock().unwrap().push(Instant::now());
    if !f.is_up() {
        return unavailable();
    }
    axum::Json(json!({"version": FX.fake_ollama.version})).into_response()
}

async fn tags(State(f): State<Arc<Fake>>) -> Response {
    if !f.is_up() {
        return unavailable();
    }
    let digests = f.digests.lock().unwrap();
    let models: Vec<Value> = f
        .tags
        .lock()
        .unwrap()
        .iter()
        .map(|n| {
            let o = &FX.fake_ollama;
            let digest = digests.get(n).cloned().unwrap_or_else(|| digest_of(n));
            json!({"name":n,"model":n,"size":o.size,"digest":digest,
                   "details":{"format":o.format,"runner":o.runner}})
        })
        .collect();
    axum::Json(json!({ "models": models })).into_response()
}

/// Makes the model with a digest of its own, over one of that name.
async fn create(State(f): State<Arc<Fake>>, axum::Json(body): axum::Json<Value>) -> Response {
    let name = body["model"].as_str().unwrap().to_owned();
    let mut bodies = f.create_bodies.lock().unwrap();
    bodies.push(body.clone());
    let digest = format!("{} {}", digest_of(&name), bodies.len());
    f.digests.lock().unwrap().insert(name.clone(), digest);
    f.made.lock().unwrap().insert(name.clone(), body);
    let mut tags = f.tags.lock().unwrap();
    if !tags.contains(&name) {
        tags.push(name);
    }
    axum::Json(json!({ "status": "success" })).into_response()
}

/// As Ollama prints a model's own settings.
async fn show(State(f): State<Arc<Fake>>, axum::Json(body): axum::Json<Value>) -> Response {
    let made = f.made.lock().unwrap();
    let context = &made[body["model"].as_str().unwrap()]["parameters"]["num_ctx"];
    let parameters = format!(
        "stop                           \"<end>\"\nnum_ctx                        {context}"
    );
    axum::Json(json!({ "parameters": parameters })).into_response()
}

async fn ps(State(f): State<Arc<Fake>>) -> Response {
    if !f.is_up() {
        return unavailable();
    }
    f.ps_calls.fetch_add(1, Ordering::SeqCst);
    if f.loading.load(Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    axum::Json(f.ps.lock().unwrap().clone()).into_response()
}

async fn pull(State(f): State<Arc<Fake>>, axum::Json(body): axum::Json<Value>) -> Response {
    if !f.is_up() {
        return unavailable();
    }
    f.pull_bodies.lock().unwrap().push(body.clone());
    let succeeds = f
        .pull_lines
        .iter()
        .any(|l| l["status"] == OLLAMA.pull_success);
    if succeeds {
        f.tags
            .lock()
            .unwrap()
            .push(body["model"].as_str().unwrap().to_string());
    }
    if f.pull_stall_after == Some(0) {
        std::future::pending::<()>().await;
    }
    let lines = f.pull_lines.clone();
    let interval = f
        .pull_line_interval
        .unwrap_or(FX.fake_ollama.pull_line_interval);
    let pace = tokio::time::interval_at(Instant::now() + interval, interval);
    let stream =
        futures::stream::unfold((pace, lines.into_iter()), |(mut pace, mut lines)| async {
            let line = lines.next()?;
            pace.tick().await;
            Some((Ok::<_, Infallible>(format!("{line}\n")), (pace, lines)))
        });
    let stream = match f.pull_stall_after {
        Some(n) => stream.take(n).chain(futures::stream::pending()).boxed(),
        None => stream.boxed(),
    };
    Response::builder()
        .header("content-type", FX.fake_ollama.pull_content_type.as_str())
        .body(Body::from_stream(stream))
        .unwrap()
}

pub(super) async fn serve(fake: Arc<Fake>) -> String {
    let paths = &OLLAMA.paths;
    let app = Router::new()
        .route(paths.version, get(version))
        .route(paths.tags, get(tags))
        .route(paths.ps, get(ps))
        .route(paths.pull, post(pull))
        .route(paths.create, post(create))
        .route(paths.show, post(show))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind(&FX.fake_ollama.bind)
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    endpoint_at(&FX.fake_ollama.endpoint, addr)
}
