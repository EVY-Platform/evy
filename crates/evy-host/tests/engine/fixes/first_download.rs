//! The real manager of the model on the fix runner, with an Ollama that has no model yet.

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use evy_contracts::OLLAMA as SERVER;
use evy_host::api::model::ModelState;
use evy_host::config::Environment;
use evy_host::model::OllamaManager;
use evy_host::store::Store;

use super::*;

/// The names of the models that are there, and how often one was downloaded.
#[derive(Default)]
struct Server {
    models: Mutex<Vec<String>>,
    pulls: Mutex<usize>,
}

type Shared = State<Arc<Server>>;

async fn tags(State(server): Shared) -> Json<Value> {
    let models = server.models.lock().unwrap();
    let listed = (models.iter()).map(|name| json!({"name": name, "digest": name}));
    Json(json!({"models": listed.collect::<Vec<_>>()}))
}

async fn pull(State(server): Shared, Json(asked): Json<Value>) -> Json<Value> {
    *server.pulls.lock().unwrap() += 1;
    let name = asked["model"].as_str().unwrap().to_owned();
    server.models.lock().unwrap().push(name);
    Json(json!({"status": SERVER.pull_success}))
}

async fn create(State(server): Shared, Json(asked): Json<Value>) -> Json<Value> {
    let name = asked["model"].as_str().unwrap().to_owned();
    server.models.lock().unwrap().push(name);
    Json(json!({}))
}

/// Its address.
async fn serve(server: Arc<Server>) -> String {
    let version = || async { Json(json!({"version": "1.0.0"})) };
    let context = Settings::defaults().model().ollama_context();
    let shown = json!({"parameters": format!("num_ctx {context}")});
    let nothing_loaded = || async { Json(json!({"models": []})) };
    let router = Router::new()
        .route(SERVER.paths.version, get(version))
        .route(SERVER.paths.ps, get(nothing_loaded))
        .route(SERVER.paths.tags, get(tags))
        .route(SERVER.paths.show, post(async move || Json(shown)))
        .route(SERVER.paths.pull, post(pull))
        .route(SERVER.paths.create, post(create))
        .with_state(server);
    let any = (std::net::Ipv4Addr::LOCALHOST, 0);
    let listener = tokio::net::TcpListener::bind(any).await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    fill(&FX.model_change.here, &[("addr", &address)])
}

/// The manager of the Ollama of `settings`, which keeps what it knows in `dir`.
fn manager(settings: &Settings, dir: &Path) -> OllamaManager {
    let data = dir.join("managers");
    let mut config =
        HostConfig::new("manager", &data, idle_target(&data)).with_settings(settings.clone());
    config.install_home = Some(dir.join("home"));
    let db = DataLayout::new(&data).db();
    let store = Store::open(&db, &settings.engine().store).unwrap();
    let nobody = evy_host::deps::environment::HostEnvironment::from_vars([]);
    OllamaManager::for_host(&config, &nobody, Arc::new(store)).unwrap()
}

#[tokio::test]
async fn a_missing_model_is_downloaded_by_its_fix_and_evy_is_ready() {
    let bench = Bench::new(&[]);
    let server = Arc::new(Server::default());
    let address = serve(server.clone()).await;
    let env = [(FX.model_change.address_variable.as_str(), address.as_str())];
    let settings = Settings::resolve(&Environment::from_pairs(env)).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let mut host = bench.start_with(Opts {
        model: Arc::new(manager(&settings, elsewhere.path())),
        settings: Some(settings.clone()),
        ..bench.opts()
    });
    assert_eq!(
        host.fixed().await.text,
        "EVY downloaded the model EVY thinks with. The model EVY thinks with works again."
    );
    let works = |s: &HostSnapshot| s.model.state == ModelState::Ready && s.blocked.is_none();
    let snap = host.wait_snap("the model", works).await;
    let model = settings.model();
    assert_eq!(snap.model.model, model.id());
    assert_eq!(
        *server.models.lock().unwrap(),
        [model.base().to_owned(), model.id().to_owned()]
    );
    assert_eq!(*server.pulls.lock().unwrap(), 1);
    bench.end(host).await;
}
