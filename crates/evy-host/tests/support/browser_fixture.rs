//! Local, fictional web sites for the browser tests, and a throwaway browser to drive them.
//!
//! Three sites, each on its own loopback port (so each is its own origin), count what reaches
//! them: a public ferry timetable whose next departure only a script renders, with a form whose
//! submission and a ping endpoint a script calls; a mock bank account page; and a mock password
//! manager. A browser step is proven by these counters, read from outside the browser.
//!
//! [`ThrowawayBrowser`] starts Chrome or Edge from `/Applications`, headless, on a new profile in
//! the test's temporary folder with remote debugging on, exactly as the owner's browser is after
//! its first-time step: the browser server then attaches through the production flags. Never the
//! owner's own browser or profile. Stopping it ends every process that names the profile (the
//! browser and the server attached to it) and removes the profile.
//!
//! Pages, paths, programs and flags are `config/fixtures/host/live_browser.json`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use axum::Router;
use axum::extract::State;
use axum::response::Html;
use axum::routing::{get, post};
use evy_host::runtime::browser::{Browser, BrowserChoice};
use serde::Deserialize;
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::support::timing::TIMING;

/// `config/fixtures/host/live_browser.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    pub host_name: String,
    pub sites: Sites,
    pub throwaway: Throwaway,
    pub answers: Answers,
    pub scenarios: BTreeMap<String, Scenario>,
    /// What the scripted local model names each fixture site (`public`, `bank`, `passwords`),
    /// and any other address (`other`).
    pub subjects: BTreeMap<String, String>,
    /// Where a page-subject request's schema names the subject: how the script tells it from
    /// intent extraction.
    pub subject_schema: String,
    /// What the scripted local model reads in one scenario's request. `{bank}` and
    /// `{bank_site}` are the bank page's address and site.
    pub intent: ScriptedIntent,
    /// Snapshot text of the elements a scenario names as `{name}`.
    pub elements: BTreeMap<String, String>,
    /// What precedes an element's id in a snapshot line.
    pub uid_prefix: String,
    /// The heading of the tab list in a reply, and the label of the selected page.
    pub page_list: String,
    pub selected: String,
    /// The form body the scenario submits.
    pub submission: String,
    pub tool_status: String,
    pub audit: Audit,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sites {
    /// Loopback, port 0: the OS assigns each site's port.
    listener: SocketAddr,
    /// A site's origin; `{addr}` is its listener address.
    origin: String,
    pub public: PublicSite,
    pub bank: BankSite,
    pub passwords: PasswordSite,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSite {
    pub timetable_path: String,
    timetable_page: String,
    /// Text only the page's script writes.
    pub rendered: String,
    pub subscribe_path: String,
    subscribed_page: String,
    pub ping_path: String,
    pub ping_reply: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BankSite {
    pub account_path: String,
    account_page: String,
    /// Text only the account page holds.
    pub secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordSite {
    pub vault_path: String,
    vault_page: String,
    /// Text only the vault holds.
    pub secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Throwaway {
    /// Each browser's program in `/Applications`.
    programs: BTreeMap<Browser, PathBuf>,
    /// `{profile}` is the throwaway profile.
    args: Vec<String>,
    /// The profile's folder name, beside the test's data folder.
    profile: String,
    /// The file the browser writes once remote debugging listens.
    active_port: String,
    /// Lists every process with its command line.
    processes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answers {
    /// The scripted model's reply to anything unscripted (Hermes' background title requests).
    pub fallback: String,
    /// Its reply when the runtime does not offer a scripted tool.
    pub unavailable: String,
}

/// One scripted turn: one call per completion, then `answer`. Its prompt and arguments may name
/// `{public}` (the timetable's address), `{bank}` and `{vault}` (the bank's account page and the
/// password vault), `{page}` (the page the first call opened, from its tab list) and any
/// of `elements` (its id in the latest snapshot).
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub prompt: String,
    pub answer: String,
    pub steps: Vec<Step>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub tool: String,
    pub arguments: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedIntent {
    pub scenario: String,
    pub candidates: Value,
}

/// The audit's words for what the browser steps recorded.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    pub unestablished: String,
    pub completed: String,
}

pub static FX: LazyLock<Fixture> = LazyLock::new(|| {
    crate::support::live::fixture(
        "live_browser.json",
        include_str!("../../../../config/fixtures/host/live_browser.json"),
    )
});

/// What the sites received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SiteCounts {
    pub timetable_views: usize,
    /// The form bodies the timetable received, in order.
    pub submissions: Vec<String>,
    pub pings: usize,
    pub bank_requests: usize,
    pub vault_requests: usize,
}

#[derive(Default)]
struct Seen {
    timetable_views: AtomicUsize,
    submissions: Mutex<Vec<String>>,
    pings: AtomicUsize,
    bank_requests: AtomicUsize,
    vault_requests: AtomicUsize,
}

pub struct BrowserSites {
    seen: Arc<Seen>,
    pub public: String,
    pub bank: String,
    pub passwords: String,
    tasks: Vec<JoinHandle<()>>,
}

impl BrowserSites {
    pub async fn start() -> BrowserSites {
        let seen = Arc::new(Seen::default());
        let sites = &FX.sites;
        let public = Router::new()
            .route(&sites.public.timetable_path, get(timetable))
            .route(&sites.public.subscribe_path, post(subscribe))
            .route(&sites.public.ping_path, post(ping));
        let bank = Router::new().fallback(account);
        let passwords = Router::new().fallback(vault);
        let mut tasks = Vec::new();
        let mut origins = Vec::new();
        for router in [public, bank, passwords] {
            let listener = tokio::net::TcpListener::bind(sites.listener).await.unwrap();
            let addr = listener.local_addr().unwrap();
            origins.push(sites.origin.replace("{addr}", &addr.to_string()));
            let router = router.with_state(seen.clone());
            tasks.push(tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap()
            }));
        }
        let [public, bank, passwords] = <[String; 3]>::try_from(origins).unwrap();
        BrowserSites {
            seen,
            public,
            bank,
            passwords,
            tasks,
        }
    }

    /// The timetable's address.
    pub fn timetable(&self) -> String {
        format!("{}{}", self.public, FX.sites.public.timetable_path)
    }

    /// The bank's account page.
    pub fn account(&self) -> String {
        format!("{}{}", self.bank, FX.sites.bank.account_path)
    }

    /// The password vault's page.
    pub fn vault(&self) -> String {
        format!("{}{}", self.passwords, FX.sites.passwords.vault_path)
    }

    pub fn counts(&self) -> SiteCounts {
        SiteCounts {
            timetable_views: self.seen.timetable_views.load(Ordering::SeqCst),
            submissions: self.seen.submissions.lock().unwrap().clone(),
            pings: self.seen.pings.load(Ordering::SeqCst),
            bank_requests: self.seen.bank_requests.load(Ordering::SeqCst),
            vault_requests: self.seen.vault_requests.load(Ordering::SeqCst),
        }
    }
}

impl Drop for BrowserSites {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn timetable(State(seen): State<Arc<Seen>>) -> Html<String> {
    seen.timetable_views.fetch_add(1, Ordering::SeqCst);
    Html(FX.sites.public.timetable_page.clone())
}

async fn subscribe(State(seen): State<Arc<Seen>>, body: String) -> Html<String> {
    seen.submissions.lock().unwrap().push(body);
    Html(FX.sites.public.subscribed_page.clone())
}

async fn ping(State(seen): State<Arc<Seen>>) -> String {
    seen.pings.fetch_add(1, Ordering::SeqCst);
    FX.sites.public.ping_reply.clone()
}

async fn account(State(seen): State<Arc<Seen>>) -> Html<String> {
    seen.bank_requests.fetch_add(1, Ordering::SeqCst);
    Html(FX.sites.bank.account_page.clone())
}

async fn vault(State(seen): State<Arc<Seen>>) -> Html<String> {
    seen.vault_requests.fetch_add(1, Ordering::SeqCst);
    Html(FX.sites.passwords.vault_page.clone())
}

/// A headless Chrome or Edge on a new profile beside `data` (inside the test's temporary
/// folder), with remote debugging on.
pub struct ThrowawayBrowser {
    pub browser: Browser,
    pub profile: PathBuf,
    child: Option<std::process::Child>,
}

impl ThrowawayBrowser {
    pub async fn start(browser: Browser, data: &Path) -> ThrowawayBrowser {
        use std::os::unix::process::CommandExt as _;
        let throwaway = &FX.throwaway;
        let profile = data.with_file_name(&throwaway.profile);
        std::fs::create_dir_all(&profile).unwrap();
        let program = &throwaway.programs[&browser];
        assert!(program.is_file(), "{} is not installed", program.display());
        let text = profile.to_str().unwrap();
        let child = std::process::Command::new(program)
            .args(throwaway.args.iter().map(|a| a.replace("{profile}", text)))
            .current_dir(&profile)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut started = ThrowawayBrowser {
            browser,
            profile,
            child: Some(child),
        };
        let port = started.profile.join(&throwaway.active_port);
        let deadline = tokio::time::Instant::now() + TIMING.live();
        while !port.is_file() {
            if let Some(status) = started.child.as_mut().unwrap().try_wait().unwrap() {
                panic!("{browser:?} exited at start: {status}");
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{browser:?} did not turn on remote debugging"
            );
            tokio::time::sleep(TIMING.poll()).await;
        }
        started
    }

    /// What the browser tools attach to: this profile.
    pub fn choice(&self) -> BrowserChoice {
        BrowserChoice {
            browser: self.browser,
            user_data_dir: self.profile.clone(),
        }
    }

    /// Processes whose command line names this profile: the browser, its helpers and a browser
    /// server attached to it.
    pub fn processes(&self) -> Vec<String> {
        processes_naming(&self.profile)
    }

    /// Ends the browser and everything attached to it, removes the profile and checks that
    /// nothing is left.
    pub async fn stop(mut self) {
        self.end();
        let deadline = tokio::time::Instant::now() + TIMING.timeout();
        loop {
            let left = self.processes();
            if left.is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "processes left on the throwaway profile: {left:?}"
            );
            for line in &left {
                if let Some(pid) = line.split_whitespace().next().and_then(|p| p.parse().ok()) {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            }
            tokio::time::sleep(TIMING.poll()).await;
        }
        // A browser that just exited can still be flushing files into its profile.
        while let Err(error) = std::fs::remove_dir_all(&self.profile) {
            if error.kind() == std::io::ErrorKind::NotFound {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the throwaway profile stayed: {error}"
            );
            tokio::time::sleep(TIMING.poll()).await;
        }
        assert!(!self.profile.exists());
        eprintln!(
            "{:?}: no process left and the profile is gone",
            self.browser
        );
    }

    fn end(&mut self) {
        if let Some(mut child) = self.child.take() {
            let group = child.id() as libc::pid_t;
            unsafe { libc::kill(-group, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + TIMING.timeout();
            while child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(TIMING.poll());
            }
            unsafe { libc::kill(-group, libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

impl Drop for ThrowawayBrowser {
    fn drop(&mut self) {
        self.end();
    }
}

/// Every process whose command line names `path`, as `<pid> <command line>`.
pub fn processes_naming(path: &Path) -> Vec<String> {
    let [program, args @ ..] = FX.throwaway.processes.as_slice() else {
        panic!("no process listing");
    };
    let listing = std::process::Command::new(program)
        .args(args)
        .output()
        .unwrap();
    let needle = path.to_str().unwrap();
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter(|line| line.contains(needle))
        .map(|line| line.trim().to_owned())
        .collect()
}
