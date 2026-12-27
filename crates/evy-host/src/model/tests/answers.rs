//! What is read out of the server's own answers, recorded from a real one, and out of names and addresses.

use super::*;
use crate::model::answers::{PsStatus, same_model};

#[test]
fn parses_real_ps_output() {
    let ps: PsResponse = serde_json::from_str(REAL_PS).unwrap();
    assert_eq!(
        ps.status_of(&FX.real.model, None),
        PsStatus {
            loaded: true,
            runner: Some(FX.real.runner.clone()),
            context_length: Some(FX.real.context_length),
        }
    );
    assert_eq!(
        ps.status_of(&FX.real.other_model, None),
        PsStatus::default()
    );
    let empty: PsResponse = serde_json::from_value(FX.real.empty_ps.clone()).unwrap();
    assert_eq!(empty.status_of(&FX.real.model, None), PsStatus::default());
}

#[test]
fn parses_real_tags_output() {
    let tags: TagsResponse = serde_json::from_str(REAL_TAGS).unwrap();
    let m = tags.find(&FX.real.model).unwrap();
    assert_eq!(
        m.details.as_ref().unwrap().runner.as_deref(),
        Some(FX.real.runner.as_str())
    );
    assert!(tags.find(&FX.real.absent_model).is_none());
}

#[test]
fn model_names_and_endpoints() {
    for (a, b) in &FX.names.same {
        assert!(same_model(a, b), "{a} = {b}");
    }
    for (a, b) in &FX.names.different {
        assert!(!same_model(a, b), "{a} != {b}");
    }
    for case in &FX.names.host_ports {
        assert_eq!(
            origin(&case.url).host_port(),
            case.host_port,
            "{}",
            case.url
        );
    }
}
