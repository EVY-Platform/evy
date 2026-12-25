use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    /// Absent: there is no file.
    mine: Option<Value>,
    evys: Value,
    rules: FileRules,
    expected: Value,
}

fn cases() -> Vec<Case> {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/profile_rules.json"
    ))
    .unwrap()
}

/// Compared as text, so that the order of the keys counts.
#[test]
fn every_fixture_case_gives_the_recorded_tree() {
    for case in cases() {
        let tree = apply(case.mine.as_ref(), &case.evys, &case.rules);
        assert_eq!(tree.to_string(), case.expected.to_string(), "{}", case.name);
    }
}

#[test]
fn applying_twice_changes_nothing() {
    for case in cases() {
        let once = apply(case.mine.as_ref(), &case.evys, &case.rules);
        let twice = apply(Some(&once), &case.evys, &case.rules);
        assert_eq!(twice.to_string(), once.to_string(), "{}", case.name);
    }
}

#[test]
fn a_rule_that_cannot_be_applied_is_refused() {
    let rules = |managed: Value, required: Value| {
        serde_json::from_value::<FileRules>(serde_json::json!({
            "format": "json", "private": false, "managed": managed, "required": required,
        }))
        .map(drop)
    };
    let whole = |path: &str| serde_json::json!([{"path": path, "launches": "all"}]);
    let none = || serde_json::json!([]);
    rules(whole("a.b"), serde_json::json!(["a.c"])).unwrap();
    for path in ["", "a..b", "*.a", "a.*"] {
        assert!(rules(whole(path), none()).is_err(), "{path:?}");
    }
    assert!(rules(none(), serde_json::json!(["a.*"])).is_err());
}
