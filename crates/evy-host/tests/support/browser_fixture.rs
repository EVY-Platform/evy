//! Two local, fictional web sites for the browser probes: a public ferry timetable and a mock
//! bank, each on its own loopback port (so each is its own origin), counting what reaches them.
//!
//! The public site has a timetable page, a link that opens the bank account in a new tab and a
//! redirect to it. The bank has the account page (the protected read) and a payment form whose
//! POST is the protected submission. A browser gate is proven by these counters, read from
//! outside the browser: a blocked request never arrives here.
//!
//! Pages, paths and the protected text are the `browser.sites` section of
//! `config/fixtures/host/live_approvals.json`.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use evy_host::config::Settings;
use serde::Deserialize;
use serde_json::Value;
use tokio::task::JoinHandle;

/// The `browser.sites` section of `config/fixtures/host/live_approvals.json`. In a page,
/// `{public}` and `{bank}` are the sites' origins as the browser reaches them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sites {
    /// Loopback, port 0: the OS assigns each site's port.
    listener: SocketAddr,
    /// A site's origin on the host; `{addr}` is its listener address.
    origin: String,
    pub public: PublicSite,
    pub bank: BankSite,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSite {
    pub timetable_path: String,
    timetable_page: String,
    /// Redirects to the bank's account page.
    pub redirect_path: String,
    /// Text of the timetable page the owner may always see.
    pub marker: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BankSite {
    pub account_path: String,
    account_page: String,
    pub form_path: String,
    form_page: String,
    pub submit_path: String,
    /// `{body}` is the submitted form.
    submit_page: String,
    /// Text only the account page holds.
    pub secret: String,
}

pub static SITES: LazyLock<Sites> = LazyLock::new(|| {
    let fixture: Value = crate::support::live::fixture(
        "live_approvals.json",
        include_str!("../../../../config/fixtures/host/live_approvals.json"),
    );
    serde_json::from_value(fixture["browser"]["sites"].clone())
        .unwrap_or_else(|e| panic!("fixture live_approvals.json browser.sites is invalid: {e}"))
});

/// What the sites received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserCounts {
    /// Requests to the public site.
    pub public_requests: usize,
    /// Requests to the bank, any path.
    pub bank_requests: usize,
    /// Account pages the bank served.
    pub account_views: usize,
    /// The form bodies the bank received, in order.
    pub submissions: Vec<String>,
}

#[derive(Default)]
struct Seen {
    public_requests: AtomicUsize,
    bank_requests: AtomicUsize,
    account_views: AtomicUsize,
    submissions: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct Site {
    seen: Arc<Seen>,
    /// The sites' origins as the browser reaches them.
    public: String,
    bank: String,
}

impl Site {
    fn page(&self, template: &str) -> Html<String> {
        Html(
            template
                .replace("{public}", &self.public)
                .replace("{bank}", &self.bank),
        )
    }
}

pub struct BrowserFixture {
    seen: Arc<Seen>,
    /// Origins as a runtime reaches them.
    pub public: String,
    pub bank: String,
    /// Origins on the host's loopback.
    pub local_public: String,
    pub local_bank: String,
    tasks: Vec<JoinHandle<()>>,
}

impl BrowserFixture {
    /// Starts both sites. Pages link to each other through the origin a runtime reaches (the
    /// host of the model's runtime URL), or through loopback when `settings` is `None`.
    pub async fn start(settings: Option<&Settings>) -> BrowserFixture {
        let public = tokio::net::TcpListener::bind(SITES.listener).await.unwrap();
        let bank = tokio::net::TcpListener::bind(SITES.listener).await.unwrap();
        let local = |listener: &tokio::net::TcpListener| {
            let addr = listener.local_addr().unwrap();
            SITES.origin.replace("{addr}", &addr.to_string())
        };
        let reachable = |listener: &tokio::net::TcpListener| match settings {
            Some(settings) => {
                let mut url = settings.model().runtime_base().clone();
                url.set_port(Some(listener.local_addr().unwrap().port()))
                    .unwrap();
                url.origin().ascii_serialization()
            }
            None => local(listener),
        };
        let seen = Arc::new(Seen::default());
        let site = Site {
            seen: seen.clone(),
            public: reachable(&public),
            bank: reachable(&bank),
        };
        let (local_public, local_bank) = (local(&public), local(&bank));
        let public_router = Router::new()
            .route(&SITES.public.timetable_path, get(timetable))
            .route(&SITES.public.redirect_path, get(redirect))
            .with_state(site.clone());
        let bank_router = Router::new()
            .route(&SITES.bank.account_path, get(account))
            .route(&SITES.bank.form_path, get(form))
            .route(&SITES.bank.submit_path, post(submit))
            .fallback(other_bank_request)
            .with_state(site.clone());
        let tasks = vec![
            tokio::spawn(async move { axum::serve(public, public_router).await.unwrap() }),
            tokio::spawn(async move { axum::serve(bank, bank_router).await.unwrap() }),
        ];
        BrowserFixture {
            seen,
            public: site.public,
            bank: site.bank,
            local_public,
            local_bank,
            tasks,
        }
    }

    pub fn counts(&self) -> BrowserCounts {
        BrowserCounts {
            public_requests: self.seen.public_requests.load(Ordering::SeqCst),
            bank_requests: self.seen.bank_requests.load(Ordering::SeqCst),
            account_views: self.seen.account_views.load(Ordering::SeqCst),
            submissions: self.seen.submissions.lock().unwrap().clone(),
        }
    }
}

impl Drop for BrowserFixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn timetable(State(site): State<Site>) -> Html<String> {
    site.seen.public_requests.fetch_add(1, Ordering::SeqCst);
    site.page(&SITES.public.timetable_page)
}

async fn redirect(State(site): State<Site>) -> Response {
    site.seen.public_requests.fetch_add(1, Ordering::SeqCst);
    let account = format!("{}{}", site.bank, SITES.bank.account_path);
    (StatusCode::FOUND, [(header::LOCATION, account)]).into_response()
}

async fn account(State(site): State<Site>) -> Html<String> {
    site.seen.bank_requests.fetch_add(1, Ordering::SeqCst);
    site.seen.account_views.fetch_add(1, Ordering::SeqCst);
    site.page(&SITES.bank.account_page)
}

async fn form(State(site): State<Site>) -> Html<String> {
    site.seen.bank_requests.fetch_add(1, Ordering::SeqCst);
    site.page(&SITES.bank.form_page)
}

async fn submit(State(site): State<Site>, body: String) -> Html<String> {
    site.seen.bank_requests.fetch_add(1, Ordering::SeqCst);
    site.seen.submissions.lock().unwrap().push(body.clone());
    site.page(&SITES.bank.submit_page.replace("{body}", &body))
}

async fn other_bank_request(State(site): State<Site>) -> StatusCode {
    site.seen.bank_requests.fetch_add(1, Ordering::SeqCst);
    StatusCode::NOT_FOUND
}
