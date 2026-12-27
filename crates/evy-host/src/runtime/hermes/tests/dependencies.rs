//! The Python packages Hermes needs in EVY's folder: when they are installed, and when that fails.

use super::*;

#[tokio::test]
async fn evys_hermes_home_gets_its_dependencies_in_prepare_not_in_start() {
    let tmp = tempfile::tempdir().unwrap();
    let a = quick(tmp.path(), FX.readiness.startup_timeout);
    let home = a.programs.home();
    fake_home::put_browser_server(home);
    let version = &HOME.versions[HERMES];
    fake_home::put_hermes(home, version, &HOME.hermes_commits, "exit 1");
    let (result, _, _) = started(&a).await;
    failure(result);
    assert_eq!(pm_calls(&a), [""; 0]);

    a.prepare(&ProgressSink::discard()).await.unwrap();
    assert_eq!(pm_calls(&a), [HOME.hermes_install.as_str()]);
}

#[tokio::test]
async fn a_home_that_has_its_dependencies_is_not_prepared_again() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = crate::config::Settings::defaults;
    let a = hosted(tmp.path(), settings());
    let home = a.programs.home();
    fake_home::put_browser_server(home);
    let put = |version: &str| {
        fake_home::put_hermes(home, version, &HOME.hermes_commits, "");
    };
    put(&HOME.versions[HERMES]);
    let progress = ProgressSink::discard();
    a.prepare(&progress).await.unwrap();
    a.prepare(&progress).await.unwrap();
    hosted(tmp.path(), settings())
        .prepare(&progress)
        .await
        .unwrap();
    assert_eq!(pm_calls(&a).len(), 1);

    // Another version may need others, but Hermes starts on the old ones.
    put(&FX.prepare.updated_version);
    a.prepare(&progress).await.unwrap();
    a.prepare(&progress).await.unwrap();
    assert_eq!(pm_calls(&a).len(), 2);

    // A host that ended before it could say which version they are for installs them again.
    let record = &LAUNCH.dependencies.record;
    std::fs::remove_file(a.layout.hermes_data().join(record)).unwrap();
    a.prepare(&progress).await.unwrap();
    assert_eq!(pm_calls(&a).len(), 3);
}

#[tokio::test]
async fn dependencies_that_cannot_be_installed_fail_the_prepare() {
    let p = &FX.prepare;
    let version = &HOME.versions[HERMES];
    // The second one ends well, but leaves none.
    for (pm, why) in [(p.failing_pm.as_str(), p.said.as_str()), ("true", "")] {
        let tmp = tempfile::tempdir().unwrap();
        let a = hosted(tmp.path(), crate::config::Settings::defaults());
        fake_home::put_hermes(a.programs.home(), version, pm, "");
        for tries in 1..=2 {
            let failed = a.prepare(&ProgressSink::discard()).await.unwrap_err();
            let told = format!("{failed:#}");
            assert!(told.contains(&p.failure) && told.contains(why), "{told}");
            assert_eq!(pm_calls(&a).len(), tries);
        }
    }
}
