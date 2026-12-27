//! What an engine is started with: the injected parts, the test-only knobs, and what a test reads
//! of a started engine.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Duration;

use anyhow::Result;
use evy_contracts::parts::{FixKind, PartId};
use evy_contracts::runtime_names::{BrowserTarget, RuntimeKind};
#[cfg(feature = "test-support")]
use tokio::sync::oneshot;
use tokio::sync::{mpsc, watch};

use super::browser_state::browser_need;
#[cfg(feature = "test-support")]
use super::checks::NoChecks;
use super::checks::{HostChecks, PartChecks};
use super::clock::Clock;
use super::fixes_state::{FixHandler, Need};
use super::history::Gate;
use super::intent::reader::ModelReader;
use super::intent::steer::SteerReader;
use super::intent::{IntentExtractor, PageNamer};
use crate::api::PeerStatus;
#[cfg(feature = "test-support")]
use crate::api::StartFailure;
use crate::config::google::{Client, GOOGLE};
use crate::config::{HostConfig, Settings};
use crate::deps;
use crate::deps::environment::HostEnvironment;
use crate::deps::manager::ToolManager;
use crate::host_rank::HostRank;
use crate::model::claude::Claude;
use crate::model::{ModelManager, OllamaConfig, OllamaManager};
use crate::runtime::RuntimeAdapter;
use crate::runtime::browser::OwnersBrowsers;
#[cfg(feature = "test-support")]
use crate::runtime::endpoints::{HookEndpoint, LaunchEndpoints, ToolEndpoint};
use crate::runtime::hermes::HermesAdapter;
use crate::runtime::pi::PiAdapter;
use crate::store::Store;
use crate::sync::SyncConfig;
#[cfg(feature = "test-support")]
use crate::tools::ToolServer;
use crate::tools::google::Google;
use crate::tools::google::keychain::SystemKeychain;
#[cfg(feature = "test-support")]
use crate::tools::google::scripts::ScriptedGoogle;

#[expect(
    missing_debug_implementations,
    reason = "a bag of injected trait objects"
)]
pub struct EngineParts {
    /// One adapter per runtime kind (both kinds are required).
    pub adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>>,
    /// Real Ollama (`OllamaManager`) or `NoopModelManager`.
    pub model: Arc<dyn ModelManager>,
    pub sync: SyncConfig,
    /// Every tool on this computer. `None`: the host shows none and keeps none up to date.
    pub tools: Option<Arc<ToolManager>>,
    /// The checks of the parts EVY needs.
    pub checks: Arc<dyn PartChecks>,
    #[cfg(feature = "test-support")]
    pub hooks: EngineHooks,
    #[cfg(not(feature = "test-support"))]
    pub(super) hooks: EngineHooks,
    /// The system's, unless a test moves time itself.
    pub clock: Clock,
    pub(super) intent: Arc<dyn IntentExtractor>,
    /// Names what a web page is about, once per site.
    pub(super) pages: Arc<dyn PageNamer>,
    /// Reads whether a message sent during a task is about it.
    pub(super) steer: Arc<dyn SteerReader>,
    pub(super) classifier: ClassifierSource,
    google: Arc<Google>,
    /// Makes those three again for another model. `None`: they stay as they are.
    clients: Option<MakeClients>,
    /// Makes [`Self::tools`] again for another pair.
    make_tools: Option<MakeTools>,
}

/// What asks the local model for EVY: one client reads what I ask for, names web pages and reads the
/// messages sent during a task.
pub(super) struct LocalClients {
    pub intent: Arc<dyn IntentExtractor>,
    pub pages: Arc<dyn PageNamer>,
    pub steer: Arc<dyn SteerReader>,
}

pub(super) type MakeClients = Arc<dyn Fn(&Settings) -> LocalClients + Send + Sync>;

/// The tools of the host a configuration is for. The model server is one while it is on this computer.
pub(super) type MakeTools = Arc<dyn Fn(&HostConfig) -> Result<ToolManager> + Send + Sync>;

/// What follows the pair I choose. `None`: it stays as it is.
pub(super) struct Makers {
    pub clients: Option<MakeClients>,
    pub tools: Option<MakeTools>,
}

impl LocalClients {
    fn of<M: IntentExtractor + PageNamer + SteerReader + 'static>(local: Arc<M>) -> LocalClients {
        LocalClients {
            intent: local.clone(),
            pages: local.clone(),
            steer: local,
        }
    }
}

#[derive(Clone)]
pub(super) enum ClassifierSource {
    /// The program `evy-classifier` with the pinned native library, started off the loop. The program
    /// comes from `HostConfig::classifier_program`, else from beside EVY's own, and the library from
    /// `HostConfig::classifier_library`, else the data directory.
    Packaged,
    #[cfg(feature = "test-support")]
    Ready(Arc<dyn super::classifier::Score>),
    /// Starts off the loop, like the packaged one, as a test scripts it.
    #[cfg(feature = "test-support")]
    Starting(super::scripts::ScriptedStart),
}

impl EngineParts {
    /// Parts whose local models answer nothing, for tests: a test scripts the answers it needs.
    #[cfg(feature = "test-support")]
    pub fn new(
        adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>>,
        model: Arc<dyn ModelManager>,
        sync: SyncConfig,
    ) -> Self {
        let local = LocalClients::of(Arc::new(super::scripts::Unanswered));
        let google = ScriptedGoogle::default().service();
        Self::with_local_model(adapters, model, sync, local, Arc::new(NoChecks), google)
    }

    fn with_local_model(
        adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>>,
        model: Arc<dyn ModelManager>,
        sync: SyncConfig,
        local: LocalClients,
        checks: Arc<dyn PartChecks>,
        google: Arc<Google>,
    ) -> Self {
        EngineParts {
            adapters,
            model,
            sync,
            tools: None,
            checks,
            hooks: EngineHooks::default(),
            clock: Clock::system(),
            intent: local.intent,
            pages: local.pages,
            steer: local.steer,
            classifier: ClassifierSource::Packaged,
            google,
            clients: None,
            make_tools: None,
        }
    }

    /// What makes the clients and the tools of another pair.
    pub(super) fn makers(&self) -> Makers {
        let makers = Makers {
            clients: self.clients.clone(),
            tools: self.make_tools.clone(),
        };
        #[cfg(feature = "test-support")]
        let makers = Makers {
            clients: (self.hooks.models.as_ref())
                .map(super::scripts::ModelScripts::clients)
                .or(makers.clients),
            tools: (self.hooks.tools.as_ref().map(|tools| tools.0.clone())).or(makers.tools),
        };
        makers
    }

    /// My Google account, or that of a test.
    pub(super) fn google(&self) -> Arc<Google> {
        #[cfg(feature = "test-support")]
        if let Some(script) = &self.hooks.google {
            return script.service();
        }
        self.google.clone()
    }

    /// The real parts, for the owner whose process this is.
    pub(super) fn real(config: &HostConfig, store: &Arc<Store>) -> Result<Self> {
        let owner = HostEnvironment::from_process();
        let google = Arc::new(google(&config.settings)?);
        let mut parts = Self::with_adapters(config, store, &owner, google)?;
        let make: MakeTools = Arc::new(move |config| {
            let server = OllamaConfig::for_host(&config.settings, &config.layout());
            let server = server.local_install_values();
            ToolManager::for_host(deps::registry()?, config, &owner, server.as_deref())
        });
        parts.tools = Some(Arc::new(make(config)?));
        parts.make_tools = Some(make);
        Ok(parts)
    }

    /// The real parts, for a host that manages no tools and has no account: a live test shares its
    /// programs with others and leaves my secret store alone.
    #[cfg(feature = "test-support")]
    pub(super) fn without_tools(config: &HostConfig, store: &Arc<Store>) -> Result<Self> {
        Self::for_owner(config, store, &HostEnvironment::from_process())
    }

    /// [`Self::without_tools`], whose adapters run the runtimes installed for `owner`.
    #[cfg(feature = "test-support")]
    pub(super) fn for_owner(
        config: &HostConfig,
        store: &Arc<Store>,
        owner: &HostEnvironment,
    ) -> Result<Self> {
        let google = ScriptedGoogle::default().service();
        Self::with_adapters(config, store, owner, google)
    }

    fn with_adapters(
        config: &HostConfig,
        store: &Arc<Store>,
        owner: &HostEnvironment,
        google: Arc<Google>,
    ) -> Result<Self> {
        let pi: Arc<dyn RuntimeAdapter> = Arc::new(PiAdapter::for_owner(config, owner.clone()));
        let hermes: Arc<dyn RuntimeAdapter> =
            Arc::new(HermesAdapter::for_owner(config, owner.clone()));
        let adapters = HashMap::from([(RuntimeKind::Pi, pi), (RuntimeKind::Hermes, hermes)]);
        let model = OllamaManager::for_host(config, owner, store.clone())?;
        let sync = SyncConfig::from_host_config(config);
        // The one place the intent extractor, the page namer and the steer reader are chosen: one
        // reader, which asks the model of each layer. Extraction runs once per interactive turn that
        // uses a native tool, and again after each message that joins the turn; naming once per site a
        // browser step opens; both once more after a failure. The steer reader runs once per message
        // sent during a task.
        let (folder, theirs) = (config.data_dir.clone(), owner.clone());
        let claude = Claude::new(&config.settings, config.data_dir.clone(), owner.clone());
        let clients: MakeClients = Arc::new(move |settings| {
            let claude = Claude::new(settings, folder.clone(), theirs.clone());
            LocalClients::of(Arc::new(ModelReader::new(settings, claude)))
        });
        let local = clients(&config.settings);
        let checks = Arc::new(HostChecks::new(&config.settings, claude));
        let mut parts =
            Self::with_local_model(adapters, Arc::new(model), sync, local, checks, google);
        parts.clients = Some(clients);
        if config.browser == BrowserTarget::Owners {
            let browsers = OwnersBrowsers::new(config, owner)?;
            parts.hooks.needs.push(browser_need(browsers));
        }
        Ok(parts)
    }
}

/// The owner's Google account, with the sign-in in this computer's own secret store. A client file
/// named in the environment counts instead of EVY's own client.
fn google(settings: &Settings) -> Result<Google> {
    let mut google = GOOGLE.clone();
    if let Some(file) = settings.google_client() {
        google.client = Some(Client::from_file(file)?);
    }
    let keychain = SystemKeychain(google.keychain.clone());
    Google::new(google, Arc::new(keychain))
}

/// Test-only knobs. The defaults change nothing.
#[derive(Clone, Debug, Default)]
pub struct EngineHooks {
    /// Supply a fixed rank instead of sampling the machine running the test.
    pub host_rank: Option<HostRank>,
    /// While true, a turn whose reply finished (`end_turn`) is **not** committed: the engine stops
    /// abruptly instead, exactly as on host death between the runtime finishing and the commit.
    pub die_before_commit: Arc<AtomicBool>,
    /// Supervised restart delays instead of [`crate::config::EngineSettings::restart_backoff`]
    /// (the attempt count is the length).
    pub restart_backoff: Option<Vec<Duration>>,
    /// Each history read first waits for one message on this gate (or for its sender to be
    /// dropped), so a test can hold a read open.
    pub history_gate: Option<Gate>,
    /// Each operation waits on this gate as it reaches the store to be recorded as dispatched, so
    /// a test can act before its file is looked at once more. It holds the engine loop.
    pub dispatch_gate: Option<Gate>,
    /// What the engine reads as the status of my other computers, instead of what sync says.
    pub sync_status: Option<watch::Receiver<Vec<PeerStatus>>>,
    /// While true, no operation has inputs for the classifier.
    pub no_classifier_inputs: Arc<AtomicBool>,
    /// Receives every operation whose classifier inputs the engine projected, whether or not
    /// the classifier is running. An observed start sets it, replacing any other.
    pub projected: Option<mpsc::UnboundedSender<Projected>>,
    /// How often the stores were read for what became of a task's steps.
    pub step_reads: Arc<AtomicUsize>,
    /// What makes some of the fixes, instead of what EVY has for them.
    pub fixes: Vec<(PartId, FixKind, FixHandler)>,
    /// What some tools need, and the fix that a call of one asks for.
    pub needs: Vec<Need>,
    /// What each model answers that EVY calls after the first.
    #[cfg(feature = "test-support")]
    pub models: Option<super::scripts::ModelScripts>,
    /// A test's own server in Google's place.
    #[cfg(feature = "test-support")]
    pub google: Option<ScriptedGoogle>,
    /// Makes the tools again for another pair.
    #[cfg(feature = "test-support")]
    pub tools: Option<super::scripts::ToolScript>,
}

/// One operation whose classifier inputs the engine projected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Projected {
    pub operation: String,
    pub tool: String,
}

/// What a test reads of a started engine besides its handle
/// ([`super::Engine::start_observed`], [`super::Engine::start_with_observed`]).
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct Observed {
    /// The engine's own store: reads see its state and writes reach its commit feed.
    pub store: Arc<Store>,
    /// Where the launch that runs now reaches EVY, to call it the way that launch does.
    pub hook: HookWatch,
    projected: mpsc::UnboundedReceiver<Projected>,
    /// `None` for an engine of a starter, which gives its failures to the window.
    pub(super) ended: Option<oneshot::Receiver<Option<StartFailure>>>,
}

#[cfg(feature = "test-support")]
impl Observed {
    /// Waits for the engine to be gone. `Some`: it stopped because a required part failed.
    pub async fn failure(&mut self) -> Option<StartFailure> {
        self.ended.take()?.await.ok()?
    }

    /// The next operation the engine projects for the classifier (`None`: the engine is gone).
    pub async fn next_projected(&mut self) -> Option<Projected> {
        self.projected.recv().await
    }

    /// Every operation the engine projected for the classifier since the last call.
    pub fn take_projected(&mut self) -> Vec<Projected> {
        std::iter::from_fn(|| self.projected.try_recv().ok()).collect()
    }

    pub(super) fn of(
        store: &Arc<Store>,
        tools: &ToolServer,
        projected: mpsc::UnboundedReceiver<Projected>,
    ) -> Observed {
        Observed {
            projected,
            ended: None,
            store: store.clone(),
            hook: HookWatch {
                launch: tools.launch_watch(),
                queued: tools.queued_watch(),
                shift: tools.stamp_shift(),
            },
        }
    }
}

/// The two routes, for the launch that may call them now ([`Observed::hook`]).
#[cfg(feature = "test-support")]
pub struct HookWatch {
    launch: Box<dyn Fn() -> Option<LaunchEndpoints> + Send + Sync>,
    queued: Box<dyn Fn() -> usize + Send + Sync>,
    shift: Box<dyn Fn(i64, i64) + Send + Sync>,
}

#[cfg(feature = "test-support")]
impl HookWatch {
    /// `None` while no launch holds a token.
    pub fn current(&self) -> Option<HookEndpoint> {
        (self.launch)().map(|launch| launch.hook)
    }

    /// Where that launch's model calls EVY's own tools.
    pub fn tools(&self) -> Option<ToolEndpoint> {
        (self.launch)()?.tools
    }

    /// How many calls arrived that the engine has not taken yet.
    pub fn queued(&self) -> usize {
        (self.queued)()
    }

    /// From now on a call arrives as one of the launch and the turn that many places from those that
    /// run, as when it waited while they ended. The opposite undoes it.
    pub fn shift_stamp(&self, launch: i64, turn: i64) {
        (self.shift)(launch, turn);
    }
}

#[cfg(feature = "test-support")]
impl std::fmt::Debug for HookWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookWatch").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::browser_state::BROWSER;
    use crate::runtime::browser::idle_target;

    /// Only where the owner's own browsers are meant does EVY look for one, or install it.
    #[test]
    fn the_browsers_of_the_owner_are_looked_for_only_when_they_are_meant() {
        let home = tempfile::tempdir().unwrap();
        let owner = HostEnvironment::from_vars([("HOME".into(), home.path().into())]);
        for (target, expected) in [
            (BrowserTarget::Owners, &[BROWSER][..]),
            (idle_target(home.path()), &[]),
        ] {
            let config = HostConfig::new("browsers", home.path(), target);
            let settings = &config.settings.engine().store;
            let store = Arc::new(Store::open(&config.layout().db(), settings).unwrap());
            let parts = EngineParts::for_owner(&config, &store, &owner).unwrap();
            let needs: Vec<&str> = (parts.hooks.needs.iter()).map(|need| &*need.tool).collect();
            assert_eq!(needs, *expected);
        }
    }
}
