//! The address and the model I choose: which are used, and what a change of them does.

use evy_host::api::model::ModelPair;
use evy_host::config::Environment;
use evy_host::store::settings_keys;

use super::*;

/// The pair of the fixture, on another computer.
fn elsewhere() -> ModelPair {
    ModelPair {
        address: FX.model_change.remote.clone(),
        model: FX.model_change.model.clone(),
    }
}

/// The pair of a host that nothing was changed of.
fn packaged() -> ModelPair {
    let settings = Settings::defaults();
    ModelPair {
        address: settings.model().ollama().base(),
        model: settings.model().base().to_owned(),
    }
}

#[tokio::test]
async fn a_set_variable_wins_and_fixes_the_field() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    assert_eq!(host.snap().model_use.pair, packaged());
    let saved = elsewhere();
    let written = serde_json::to_string(&saved).unwrap();
    (host
        .store
        .set_setting(settings_keys::model_pair(), &written))
    .unwrap();
    host.shutdown().await;

    let case = &FX.model_change;
    let (named, address) = ("evy-test/named:1b", case.other_remote.as_str());
    let (model, url) = (case.variable.as_str(), case.address_variable.as_str());
    for variables in [vec![], vec![(model, named)], vec![(url, address)]] {
        let settings = Settings::resolve(&Environment::from_pairs(variables.clone())).unwrap();
        let opts = Opts {
            settings: Some(settings),
            ..Opts::default()
        };
        let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
        host.wait_ready(RuntimeKind::Pi).await;
        let snap = host.snap();
        let shown = |variable| {
            let set = variables.iter().find(|(name, _)| *name == variable);
            set.map(|(name, value)| (*name, (*value).to_owned()))
        };
        let (by_model, by_url) = (shown(model), shown(url));
        assert_eq!(
            snap.model_use.set_by.model,
            by_model.as_ref().map(|by| by.0)
        );
        assert_eq!(
            snap.model_use.set_by.address,
            by_url.as_ref().map(|by| by.0)
        );
        let used = ModelPair {
            address: by_url.map_or(saved.address.clone(), |by| by.1),
            model: by_model.map_or(saved.model.clone(), |by| by.1),
        };
        assert_eq!(snap.model_use.pair, used);
        // On another computer the model itself is called, by EVY and by a profile it writes.
        let evys = snap.runtime.other_model.unwrap().evys;
        assert_eq!(evys.model, used.model);
        assert!(evys.address.unwrap().starts_with(&used.address));
        host.shutdown().await;
    }
}
