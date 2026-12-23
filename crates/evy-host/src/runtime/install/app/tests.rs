//! The app install with a machine that records what it is asked and moves files instead of
//! downloading, attaching, checking or copying anything: `app_install` in
//! `config/fixtures/host/browser.json`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::*;
use crate::runtime::browser::macos_app;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    home: String,
    /// What the signature requirement names.
    requirement: Vec<String>,
    /// A file of the app.
    app_file: String,
    destination: String,
    staging_prefix: String,
    work: String,
    /// Each step as the machine is asked for it, its words separated by one space.
    steps: BTreeMap<String, String>,
    order: Vec<String>,
}

fn fixture() -> Fixture {
    let all: Value = serde_json::from_str(include_str!(
        "../../../../../../config/fixtures/host/browser.json"
    ))
    .unwrap();
    serde_json::from_value(all["app_install"].clone()).unwrap()
}

/// How a scripted step goes wrong.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trouble {
    Fails,
    /// Never ends.
    Hangs,
}

#[derive(Clone)]
struct Fake {
    bench: Arc<Bench>,
}

struct Bench {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    fixture: Fixture,
    asked: Mutex<Vec<String>>,
    trouble: Mutex<Option<(String, Trouble)>>,
}

impl Fake {
    fn new() -> Fake {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let fake = Fake {
            bench: Arc::new(Bench {
                _tmp: tmp,
                root,
                fixture: fixture(),
                asked: Mutex::default(),
                trouble: Mutex::default(),
            }),
        };
        std::fs::create_dir_all(fake.installs()).unwrap();
        std::fs::create_dir_all(fake.at(&fake.bench.fixture.home)).unwrap();
        fake
    }

    fn failing(step: &str, trouble: Trouble) -> Fake {
        let fake = Fake::new();
        *fake.bench.trouble.lock().unwrap() = Some((step.to_owned(), trouble));
        fake
    }

    fn at(&self, template: &str) -> PathBuf {
        PathBuf::from(fill(
            template,
            &[("root", self.bench.root.to_str().unwrap())],
        ))
    }

    fn work(&self) -> PathBuf {
        self.at(&self.bench.fixture.work)
    }

    fn installs(&self) -> PathBuf {
        self.work().parent().unwrap().to_path_buf()
    }

    fn destination(&self) -> PathBuf {
        self.at(&self.bench.fixture.destination)
    }

    /// The staging folder of this data folder.
    fn staging(&self) -> PathBuf {
        let mut id = sha256_hex(self.installs().to_str().unwrap().as_bytes());
        id.truncate(TOOLCHAIN.layout.identity_chars);
        let name = format!("{}{id}", self.bench.fixture.staging_prefix);
        self.destination().with_file_name(name)
    }

    /// The step `line` is, checked against the fixture word for word.
    fn step(&self, line: &str) -> String {
        let values = [
            ("work", self.work()),
            ("staging", self.staging()),
            ("requirement", PathBuf::from(&macos_app().requirement)),
        ];
        let values = values.each_ref().map(|(n, v)| (*n, v.to_str().unwrap()));
        let steps = &self.bench.fixture.steps;
        steps
            .iter()
            .find(|(_, step)| fill(step, &values) == line)
            .map_or_else(|| panic!("not a step: {line}"), |(name, _)| name.clone())
    }

    fn asked(&self) -> Vec<String> {
        self.bench.asked.lock().unwrap().clone()
    }

    async fn ask(&self, line: &str) -> Result<String> {
        let step = self.step(line);
        self.bench.asked.lock().unwrap().push(step.clone());
        let trouble = self.bench.trouble.lock().unwrap().clone();
        match trouble {
            Some((at, Trouble::Fails)) if at == step => bail!("{step} went wrong"),
            Some((at, Trouble::Hangs)) if at == step => std::future::pending().await,
            _ => Ok(step),
        }
    }

    async fn install(&self, progress: &ProgressSink) -> Result<()> {
        install(
            self,
            &self.installs(),
            macos_app(),
            "Chrome",
            &self.destination(),
            progress,
        )
        .await
    }

    fn assert_nothing_left(&self) {
        assert!(!self.work().exists(), "the work folder");
        assert!(!self.staging().exists(), "the staging folder");
    }

    fn app_file(&self, app: &Path) -> PathBuf {
        app.join(&self.bench.fixture.app_file)
    }
}

#[async_trait]
impl Machine for Fake {
    async fn download(&self, _name: &str, url: &str, file: &Path) -> Result<()> {
        self.ask(&format!("download {url} {}", file.display()))
            .await?;
        std::fs::write(file, "image")?;
        Ok(())
    }

    async fn run(&self, argv: &[String]) -> Result<()> {
        let step = self.ask(&argv.join(" ")).await?;
        let write = |app: &Path| {
            let file = self.app_file(app);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "new").unwrap();
        };
        match step.as_str() {
            "attach" => write(&self.work().join("mount").join(&macos_app().app)),
            "copy" => write(&self.staging().join(&macos_app().app)),
            _ => {}
        }
        Ok(())
    }

    fn run_now(&self, argv: &[String]) {
        let step = self.step(&argv.join(" "));
        self.bench.asked.lock().unwrap().push(step);
    }
}

#[test]
fn the_requirement_names_the_maker_and_the_app() {
    for part in &fixture().requirement {
        assert!(macos_app().requirement.contains(part), "{part}");
    }
}

/// The recipe's commands, in order, with the image and the copy both checked; then the app is
/// in place and nothing else is left.
#[tokio::test]
async fn an_app_is_checked_copied_and_published() {
    let fake = Fake::new();
    let steps = Arc::new(Mutex::new(Vec::new()));
    let seen = steps.clone();
    let progress = ProgressSink::new(move |step| seen.lock().unwrap().push(step));
    fake.install(&progress).await.unwrap();
    assert_eq!(fake.asked(), fake.bench.fixture.order);
    assert!(fake.app_file(&fake.destination()).is_file());
    fake.assert_nothing_left();
    let told = &macos_app().progress;
    assert_eq!(
        *steps.lock().unwrap(),
        [&told.download, &told.check, &told.copy].map(String::as_str)
    );

    // Already there: nothing is asked again.
    fake.install(&ProgressSink::discard()).await.unwrap();
    assert_eq!(fake.asked().len(), fake.bench.fixture.order.len());
}

/// Whichever step fails, no later one runs (a bad signature stops before the copy), the image
/// is detached, both folders are removed and no app is published.
#[tokio::test]
async fn a_failed_step_ends_the_install_and_cleans_up() {
    let order = fixture().order;
    for (index, step) in order.iter().enumerate().take(order.len() - 1) {
        let fake = Fake::failing(step, Trouble::Fails);
        let error = fake.install(&ProgressSink::discard()).await.unwrap_err();
        assert!(format!("{error:#}").contains(step.as_str()), "{error:#}");
        let mut asked = order[..=index].to_vec();
        asked.push("detach".to_owned());
        assert_eq!(fake.asked(), asked);
        assert!(!fake.destination().exists(), "{step}");
        fake.assert_nothing_left();
    }
}

/// An install that is dropped (EVY quits) cleans up as a failed one does.
#[tokio::test]
async fn a_dropped_install_cleans_up() {
    for step in ["download", "attach", "copy"] {
        let fake = Fake::failing(step, Trouble::Hangs);
        let progress = ProgressSink::discard();
        {
            let install = fake.install(&progress);
            tokio::pin!(install);
            tokio::select! {
                _ = &mut install => panic!("{step} never ends"),
                () = async {
                    while fake.asked().last().is_none_or(|asked| asked != step) {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
            assert!(fake.work().exists());
        }
        assert_eq!(fake.asked().last().unwrap(), "detach");
        assert!(!fake.destination().exists());
        fake.assert_nothing_left();
    }
}

/// What a killed install left is detached and removed first.
#[tokio::test]
async fn a_killed_install_is_cleaned_up_by_the_next() {
    let fake = Fake::new();
    let stray = fake.work().join("mount/stray");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::create_dir_all(fake.staging().join("stray")).unwrap();
    fake.install(&ProgressSink::discard()).await.unwrap();
    assert_eq!(fake.asked()[0], "detach");
    assert_eq!(fake.asked()[1..], fake.bench.fixture.order);
    fake.assert_nothing_left();
}

/// A link at the destination, even one that leads nowhere, stops the install before it
/// downloads; an app there is left as it is.
#[tokio::test]
async fn a_destination_that_is_taken_is_never_replaced() {
    let fake = Fake::new();
    let destination = fake.destination();
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(fake.bench.root.join("nowhere"), &destination).unwrap();
    let error = fake.install(&ProgressSink::discard()).await.unwrap_err();
    let path = destination.to_str().unwrap();
    assert_eq!(
        error.to_string(),
        fill(&macos_app().linked, &[("destination", path)])
    );
    assert!(destination.is_symlink());
    assert!(fake.asked().is_empty());

    std::fs::remove_file(&destination).unwrap();
    let file = fake.app_file(&destination);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "theirs").unwrap();
    fake.install(&ProgressSink::discard()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs");
    assert!(fake.asked().is_empty());
}

/// A recipe with an address that is not https, a program found by name or a check that leaves
/// out the requirement does not load.
#[test]
fn a_recipe_that_could_not_be_trusted_is_refused() {
    let all: Value = serde_json::from_str(include_str!(
        "../../../../../../config/runtimes/browser.json"
    ))
    .unwrap();
    let recipe = &all["app_install"]["macos"]["app"];
    let load = |recipe: &Value| {
        serde_json::from_value::<AppRecipe>(recipe.clone())
            .unwrap()
            .validate()
    };
    load(recipe).unwrap();
    let mut plain = recipe.clone();
    plain["url"] = Value::from(recipe["url"].as_str().unwrap().replace("https", "http"));
    assert!(load(&plain).is_err());
    let mut found = recipe.clone();
    found["commands"]["copy"][0] = Value::from("ditto");
    assert!(load(&found).is_err());
    for check in ["check_image", "check_copy"] {
        let mut unchecked = recipe.clone();
        unchecked["commands"][check] = recipe["commands"]["copy"].clone();
        assert!(load(&unchecked).is_err(), "{check}");
    }
}
