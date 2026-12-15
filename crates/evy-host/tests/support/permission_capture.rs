//! The classifier inputs the host projects for every native operation a live suite runs,
//! denied ones included, captured as review material for the permission classifier.
//!
//! Two sources, one projection (`engine::classifier::projection`):
//!
//! - **The real engine.** It logs each operation's inputs when the gate asks about it
//!   (`logs/host.log`); [`Capture::engine`] reads them back with the outcomes the audit recorded.
//! - **The stand-in route** ([`super::approval_probe::PermissionServer`]). It keeps the calls the
//!   packaged gates made; [`Capture::route`] replays them through the host's own derivation and
//!   projection ([`evy_host::engine::permission_capture`]), with the decision the test scripted.
//!
//! [`Capture::save`] refuses any record holding a private sentinel (a path, an address, a secret
//! the test planted) or a value outside the feature contract, then writes
//! `target/tmp/<permission_capture>/<test binary>/<test>.json`. The reviewed union of those files
//! is `config/fixtures/host/permission-capture.json`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use evy_host::config::HostConfig;
use evy_host::engine::permission_capture::{self, Replay};
use evy_host::runtime::RuntimeKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::live::LIVE;

/// One call the stand-in route received, in order.
#[derive(Clone, Debug)]
pub enum RouteCall {
    /// A `prepare` call (its whole body), what the route decided and, when it let the call
    /// through, the operation id it answered with.
    Prepare {
        body: Value,
        decision: String,
        operation: Option<String>,
    },
    /// A `complete` call.
    Complete { body: Value },
}

/// One captured operation. Every field is a word: a runtime, its tool's name, decisions and
/// outcomes, and the classifier inputs in contract order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Captured {
    pub suite: String,
    pub test: String,
    pub runtime: RuntimeKind,
    pub tool: String,
    /// The stand-in route's decision, or every outcome the engine's audit recorded.
    pub decided: Vec<String>,
    pub features: Vec<String>,
}

/// The inputs the engine logs for one operation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Logged {
    operation: String,
    runtime: RuntimeKind,
    tool: String,
    features: Vec<String>,
}

/// The files this process has written: a test that captures twice adds to its file.
static WRITTEN: LazyLock<Mutex<BTreeSet<PathBuf>>> = LazyLock::new(Default::default);

/// The operations one test ran, and what must never appear in them.
pub struct Capture {
    records: Vec<Captured>,
    sentinels: Vec<String>,
}

fn here() -> (String, String) {
    let suite = env!("CARGO_CRATE_NAME").to_owned();
    // The test harness names each test's thread after the test.
    let thread = std::thread::current();
    let test = thread.name().unwrap_or(&suite);
    let test = test.rsplit("::").next().unwrap_or(test).to_owned();
    (suite, test)
}

/// One line for the always-on plan's step 6 measurement: which parts of the permission
/// assessment this run had ([`super::live::parts`]), whether the classifier started, how many
/// predictions it gave and checks it added, how often the local model could not name a page, and
/// which answer required each check the audit recorded. Read from the host's own log and audit.
fn summarize(test: &str, log: &str, db: Option<&rusqlite::Connection>) {
    let count = |needle: &str| log.lines().filter(|line| line.contains(needle)).count();
    // A ready classifier scores every operation whose inputs were logged; each one it did not
    // answer is logged as such.
    let ready = count("the local permission model is ready");
    let predictions = match ready {
        0 => 0,
        _ => count("classifier inputs")
            .saturating_sub(count("no answer from the local permission model")),
    };
    let sources: Vec<(String, i64)> = db
        .and_then(|db| {
            let mut query = db
                .prepare(
                    "SELECT coalesce(check_source, '-'), count(*) FROM audit \
                     WHERE outcome = 'requested' GROUP BY 1 ORDER BY 1",
                )
                .ok()?;
            let rows = query
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .ok()?;
            Some(rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();
    eprintln!(
        "[parts {:?}] {test}: classifier ready {}, unavailable {}; predictions {}, no answer {}, \
         added checks {}; pages the local model could not name {}; questions by source {sources:?}",
        super::live::parts(),
        ready,
        count("the local permission model is unavailable"),
        predictions,
        count("no answer from the local permission model"),
        count("the local permission model adds a check"),
        count("could not tell what a web page is about"),
    );
}

impl Capture {
    /// Every operation the engine of `config`'s data dir logged, with what its audit recorded.
    /// `sentinels` are the test's private values; the data dir is always one.
    pub fn engine(config: &HostConfig, sentinels: &[&str]) -> Capture {
        let (suite, test) = here();
        let layout = config.layout();
        let log = std::fs::read_to_string(layout.host_log()).unwrap_or_default();
        let db = rusqlite::Connection::open(layout.permissions_db()).ok();
        let decided = |operation: &str| -> Vec<String> {
            let Some(db) = &db else {
                return Vec::new();
            };
            let mut query = db
                .prepare("SELECT outcome, reason FROM audit WHERE operation = ?1 ORDER BY id")
                .unwrap();
            query
                .query_map([operation], |row| {
                    let outcome: String = row.get(0)?;
                    let reason: Option<String> = row.get(1)?;
                    Ok(match reason {
                        Some(reason) => format!("{outcome}:{reason}"),
                        None => outcome,
                    })
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        summarize(&test, &log, db.as_ref());
        let records = (log.lines())
            .filter_map(|line| serde_json::from_str::<Logged>(&line[line.find('{')?..]).ok())
            .map(|logged| Captured {
                suite: suite.clone(),
                test: test.clone(),
                runtime: logged.runtime,
                tool: logged.tool,
                decided: decided(&logged.operation),
                features: logged.features,
            })
            .collect();
        Capture::with(records, sentinels, &config.data_dir)
    }

    /// Every `prepare` call the stand-in route received from `runtime`'s gate, whose workspace
    /// is `workspace`, projected as the host would.
    pub fn route(
        runtime: RuntimeKind,
        workspace: &Path,
        calls: &[RouteCall],
        sentinels: &[&str],
    ) -> Capture {
        let (suite, test) = here();
        let mut replay = Replay::new(runtime, workspace.display().to_string());
        let mut records = Vec::new();
        for call in calls {
            match call {
                RouteCall::Prepare {
                    body,
                    decision,
                    operation,
                } => {
                    let features = replay
                        .prepare(body)
                        .unwrap_or_else(|e| panic!("a gate call the host cannot project: {e:#}"));
                    if let Some(operation) = operation {
                        replay.permitted(operation, body).unwrap();
                    }
                    records.push(Captured {
                        suite: suite.clone(),
                        test: test.clone(),
                        runtime,
                        tool: body["tool"].as_str().unwrap_or_default().to_owned(),
                        decided: vec![decision.clone()],
                        features,
                    });
                }
                RouteCall::Complete { body } => replay.complete(body).unwrap(),
            }
        }
        Capture::with(records, sentinels, workspace)
    }

    fn with(records: Vec<Captured>, sentinels: &[&str], private: &Path) -> Capture {
        let mut sentinels: Vec<String> = sentinels.iter().map(|s| (*s).to_owned()).collect();
        sentinels.push(private.display().to_string());
        Capture { records, sentinels }
    }

    /// Checks every record and writes them. Fails on a private sentinel, a value outside the
    /// feature contract, or a word that is not one.
    pub fn save(self) {
        for record in &self.records {
            let text = serde_json::to_string(record).unwrap();
            for sentinel in self.sentinels.iter().filter(|s| !s.trim().is_empty()) {
                assert!(
                    !text.contains(sentinel.as_str()),
                    "a captured operation of {} holds private data",
                    record.test
                );
            }
            permission_capture::check(&record.features)
                .unwrap_or_else(|e| panic!("{}: {e:#}", record.test));
            let word = |w: &str| {
                !w.is_empty()
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_:-".contains(c))
            };
            assert!(
                word(&record.tool),
                "{}: tool {:?}",
                record.test,
                record.tool
            );
            assert!(record.decided.iter().all(|d| word(d)), "{}", record.test);
        }
        if self.records.is_empty() {
            return;
        }
        let (suite, test) = (&self.records[0].suite, &self.records[0].test);
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(&LIVE.permission_capture)
            .join(suite);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{test}.json"));
        let mut records = Vec::new();
        if !WRITTEN.lock().unwrap().insert(path.clone()) {
            let text = std::fs::read_to_string(&path).unwrap();
            records = serde_json::from_str(&text).unwrap();
        }
        records.extend(self.records);
        let text = serde_json::to_string_pretty(&records).unwrap();
        std::fs::write(&path, text + "\n").unwrap();
        eprintln!(
            "[capture] {} operations in {}",
            records.len(),
            path.display()
        );
    }
}
