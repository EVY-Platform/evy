//! A folder that stands for a computer without Ollama, with stand-ins for the system commands an
//! install runs and a local server in the place of the official site: `config/fixtures/host/system.json`.

use std::collections::{BTreeMap, VecDeque};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use evy_contracts::FILES;
use evy_contracts::os::PerOs;
use evy_test_support::environment;
use serde::Deserialize;

use super::*;
use crate::config::Settings;
use crate::config::timing::millis;
use crate::deps::download::Transport;
use crate::disk::write_atomic_executable;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fixture {
    official: String,
    /// Where its versions are published.
    releases: String,
    bind: String,
    downloads: PerOs<String>,
    pub(super) version: String,
    pub(super) host: String,
    pub(super) mac_app: String,
    #[serde(rename = "server_poll_ms", deserialize_with = "millis")]
    server_poll: Duration,
    #[serde(rename = "server_settle_ms", deserialize_with = "millis")]
    server_settle: Duration,
    /// By path in the computer: what the stand-in does, after it notes its arguments.
    tools: PerOs<BTreeMap<String, String>>,
    pub(super) steps: PerOs<Vec<String>>,
    /// What it has to be `required` of. For `codesign`: `refused`, or `checked` by the real one. For
    /// `ditto`: what it unpacks then.
    pub(super) signature: BTreeMap<String, String>,
    pub(super) osascript: BTreeMap<String, String>,
    pub(super) pkexec: BTreeMap<String, String>,
    pub(super) script: Script,
}

/// The computer on which `evy-install-ollama` itself runs.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Script {
    /// Real programs it finds on its `PATH`.
    pub(super) borrowed: Vec<String>,
    pub(super) tools: BTreeMap<String, String>,
    pub(super) installer: String,
    /// All but the variables of the service.
    pub(super) arguments: Vec<String>,
    /// How `curl` has to be called.
    pub(super) download: String,
    pub(super) conf: String,
}

pub(super) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/system.json"
    ))
    .unwrap()
});

const OLLAMA: &str = "ollama";

/// What the official site serves here, and so what the installed program holds: a server that notes how
/// it was started, in the folder of the computer it is on.
pub(super) const PROGRAM: &str = r#"#!/bin/sh
computer=${0%/Applications/*}
echo "ollama $* at $OLLAMA_HOST" >> "$computer/calls"
touch "$computer/up"
"#;

#[derive(Default)]
pub(super) struct Site {
    /// The paths asked for, the version checks aside.
    pub(super) asked: Mutex<Vec<String>>,
    /// Serves no download any more.
    pub(super) gone: AtomicBool,
    /// Whether the installed server answers its next checks. Then it does once it was started.
    pub(super) answers: Mutex<VecDeque<bool>>,
    pub(super) silent_at: Mutex<Option<Instant>>,
    up: PathBuf,
}

async fn answer(State(site): State<Arc<Site>>, uri: Uri) -> Response {
    let path = uri.path().to_owned();
    if path != evy_contracts::OLLAMA.paths.version {
        site.asked.lock().unwrap().push(path.clone());
        let known = Os::ALL.map(|os| FX.downloads.get(os).clone());
        return if known.contains(&path) && !site.gone.load(Ordering::SeqCst) {
            PROGRAM.into_response()
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    let next = site.answers.lock().unwrap().pop_front();
    if next.unwrap_or_else(|| site.up.exists()) {
        return axum::Json(serde_json::json!({ "version": FX.version })).into_response();
    }
    *site.silent_at.lock().unwrap() = Some(Instant::now());
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

pub(crate) struct Computer {
    folder: tempfile::TempDir,
    os: Os,
    pub(super) site: Arc<Site>,
    server: String,
}

impl Computer {
    pub(crate) async fn new(os: Os) -> Computer {
        let folder = tempfile::tempdir().unwrap();
        let site = Arc::new(Site {
            up: folder.path().join("up"),
            ..Site::default()
        });
        let listener = tokio::net::TcpListener::bind(&FX.bind).await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(answer).with_state(site.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let computer = Computer {
            folder,
            os,
            site,
            server,
        };
        std::fs::create_dir(computer.path("Applications")).unwrap();
        for (path, script) in FX.tools.get(os) {
            computer.put_tool(path, script);
        }
        computer
    }

    pub(crate) fn path(&self, below: &str) -> PathBuf {
        self.folder.path().join(below)
    }

    /// Exists once the installed server was started.
    pub(crate) fn up(&self) -> PathBuf {
        self.site.up.clone()
    }

    /// The program `path`, which notes its arguments and then runs `script`.
    pub(super) fn put_tool(&self, path: &str, script: &str) {
        let file = self.path(path);
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        let script = fill(
            &format!("#!/bin/sh\necho \"{name} $*\" >> '{{root}}/calls'\n{script}\n"),
            &[("root", path_text(self.folder.path()).unwrap())],
        );
        write_atomic_executable(&file, script.as_bytes()).unwrap();
    }

    /// A program that does nothing.
    pub(super) fn put_program(&self, path: &str) -> PathBuf {
        let file = self.path(path);
        write_atomic_executable(&file, b"").unwrap();
        file
    }

    /// The commands that ran, in order, each with its arguments.
    pub(super) fn calls(&self) -> Vec<String> {
        match std::fs::read_to_string(self.path("calls")) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
                Vec::new()
            }
        }
    }

    pub(super) fn restrict_applications(&self) {
        let mode = std::fs::Permissions::from_mode(FILES.private_dir_mode & !0o222);
        std::fs::set_permissions(self.path("Applications"), mode).unwrap();
    }

    /// The packaged spec, with this computer's server in the place of the official site.
    pub(super) fn spec() -> &'static str {
        crate::deps::registry().unwrap().spec(OLLAMA).unwrap()
    }

    pub(super) fn tool_with(
        &self,
        named: Option<PathBuf>,
        search_path: Vec<PathBuf>,
        settings: InstallSettings,
    ) -> SystemTool {
        let text = Self::spec();
        let official = format!("{}{}", FX.official, FX.downloads.get(self.os));
        assert!(text.contains(&official), "{official} is not installed from");
        let text = (text.replace(&FX.official, &self.server)).replace(&FX.releases, &self.server);
        assert!(
            !text.contains("https://"),
            "a test may not leave this machine"
        );
        let place = Place {
            os: self.os,
            root: Some(self.folder.path().to_owned()),
            data: self.path("data"),
            work: self.path("work"),
            kept: self.path("kept"),
            named: named.map(|program| NamedProgram {
                variable: "EVY_OLLAMA".to_owned(),
                program,
            }),
            search_path,
            values: [
                ("server", self.server.as_str()),
                ("version_path", evy_contracts::OLLAMA.paths.version),
                ("host", &FX.host),
                (
                    "host_variable",
                    Settings::defaults().model().host_variable(),
                ),
                (
                    "log",
                    path_text(&self.path("data/logs/ollama.log")).unwrap(),
                ),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .to_vec(),
            settings,
            host: HostEnvironment::from_vars([("PATH".into(), environment::search_path())]),
        };
        let mut spec = SystemSpec::parse(&text).unwrap();
        spec.transport = Transport::Plain;
        SystemTool::new(OLLAMA, Arc::new(spec), place)
    }

    /// Ollama on this computer, found nowhere but in the spec's own places.
    pub(crate) fn tool(&self) -> SystemTool {
        self.tool_with(None, Vec::new(), quick())
    }
}

/// The packaged settings, with a server that settles soon.
pub(super) fn quick() -> InstallSettings {
    let settings = Settings::defaults_with(|o| {
        o.timing.install.server_poll = FX.server_poll;
        o.timing.install.server_settle = FX.server_settle;
    });
    *settings.unwrap().install()
}
