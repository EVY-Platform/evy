use std::cell::Cell;
use std::fs::{FileTimes, Permissions};
use std::time::SystemTime;

use serde_json::json;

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
        serde_json::from_value::<FileRules>(json!({
            "format": "json", "private": false, "managed": managed, "required": required,
        }))
        .map(drop)
    };
    let whole = |path: &str| json!([{"path": path, "launches": "all"}]);
    let none = || json!([]);
    rules(whole("a.b"), json!(["a.c"])).unwrap();
    for path in ["", "a..b", "*.a", "a.*"] {
        assert!(rules(whole(path), none()).is_err(), "{path:?}");
    }
    assert!(rules(none(), json!(["a.*"])).is_err());
    let by = |path: &str, entries: Value| json!([{"path": path, "launches": "all", "by": "id", "entries": entries}]);
    rules(by("a.b", json!(["c"])), none()).unwrap();
    assert!(rules(by("a.b", json!(null)), none()).is_err());
    assert!(rules(by("a.*", json!(["c"])), none()).is_err());
}

/// A profile of three files in a folder of its own.
struct Profile {
    dir: tempfile::TempDir,
    rules: [FileRules; 3],
}

const CONFIG: &str = "mode: manual\nmodel: evys\nextra: \"off\"\n";
const SETTINGS: &str = r#"{"token": "new", "size": 1}"#;
const PROMPT: &str = "EVY's text\n";

impl Profile {
    fn new() -> Profile {
        let whole = |path: &str| json!({"path": path, "launches": "all"});
        let rules = [
            json!({"format": "yaml", "private": false, "managed": [whole("mode")], "required": ["model"]}),
            json!({"format": "json", "private": true, "managed": [whole("token")], "required": []}),
            json!({"format": "text", "private": false, "managed": [], "required": []}),
        ];
        Profile {
            dir: tempfile::tempdir().unwrap(),
            rules: rules.map(|rules| serde_json::from_value(rules).unwrap()),
        }
    }

    /// One whose files a launch wrote.
    fn launched() -> Profile {
        let profile = Profile::new();
        profile.launch().unwrap();
        profile
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join("profile").join(name)
    }

    fn set(&self) -> ProfileSet<'_> {
        let copies = [
            ("config.yaml", CONFIG),
            ("settings.json", SETTINGS),
            ("PROMPT.md", PROMPT),
        ];
        let files = (copies.iter().zip(&self.rules)).map(|((name, evys), rules)| ProfileFile {
            path: self.at(name),
            rules,
            evys: (*evys).to_owned(),
        });
        ProfileSet {
            agent: "Agent",
            files: files.collect(),
        }
    }

    fn launch(&self) -> Result<()> {
        self.set().settle(|_| Ok(()))
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.at(name)).unwrap()
    }

    fn edit(&self, name: &str, text: &str) {
        std::fs::write(self.at(name), text).unwrap();
    }

    fn tree(&self, name: &str) -> Value {
        serde_saphyr::from_str(&self.read(name)).unwrap()
    }

    fn mode(&self, name: &str) -> u32 {
        self.at(name).metadata().unwrap().permissions().mode() & 0o777
    }

    fn all(&self) -> [String; 3] {
        ["config.yaml", "settings.json", "PROMPT.md"].map(|name| self.read(name))
    }
}

#[test]
fn a_missing_file_is_written_as_evy_renders_it() {
    let profile = Profile::launched();
    assert_eq!(profile.all(), [CONFIG, SETTINGS, PROMPT]);
    assert_eq!(profile.mode("settings.json"), 0o600);
}

#[test]
fn an_untouched_file_is_not_rewritten() {
    let profile = Profile::launched();
    // Written another way, with the same values.
    let mine = "# mine\nextra: 'off'\nmodel: evys\nmode: manual\n";
    profile.edit("config.yaml", mine);
    let old = SystemTime::UNIX_EPOCH;
    let names = ["config.yaml", "settings.json", "PROMPT.md"];
    for name in names {
        let file = std::fs::File::options().write(true).open(profile.at(name));
        let times = FileTimes::new().set_modified(old);
        file.unwrap().set_times(times).unwrap();
    }
    profile.launch().unwrap();
    assert_eq!(profile.all(), [mine, SETTINGS, PROMPT]);
    for name in names {
        let modified = profile.at(name).metadata().unwrap().modified().unwrap();
        assert_eq!(modified, old, "{name}");
    }
}

#[test]
fn my_edit_survives_a_launch() {
    let profile = Profile::launched();
    profile.edit("config.yaml", "mode: 'off'\nmodel: mine\nextra: 'on'\n");
    profile.edit("settings.json", r#"{"token": "old", "size": 2}"#);
    profile.launch().unwrap();
    let config = json!({"mode": "manual", "model": "mine", "extra": "on"});
    assert_eq!(profile.tree("config.yaml"), config);
    let settings = json!({"token": "new", "size": 2});
    assert_eq!(profile.tree("settings.json"), settings);
}

#[test]
fn a_key_the_agent_added_survives_a_launch() {
    let profile = Profile::launched();
    profile.edit(
        "settings.json",
        r#"{"token": "old", "seen": {"tip": true}}"#,
    );
    profile.launch().unwrap();
    let settings = json!({"token": "new", "seen": {"tip": true}});
    assert_eq!(profile.tree("settings.json"), settings);
}

#[test]
fn a_managed_value_is_put_back() {
    let profile = Profile::launched();
    for mine in ["model: evys\nmode: 'off'\n", "model: evys\n"] {
        profile.edit("config.yaml", mine);
        profile.launch().unwrap();
        assert_eq!(profile.tree("config.yaml")["mode"], "manual");
    }
}

/// The reason names the file and quotes nothing of it: a credential may be in it.
#[test]
fn an_unreadable_file_is_left_alone_and_reported() {
    let profile = Profile::launched();
    for (name, broken) in [
        ("config.yaml", "token: hunter2\nmode: [\n"),
        ("config.yaml", "- hunter2\n"),
        ("config.yaml", ""),
        ("settings.json", "{\"token\": \"hunter2\" // mine\n}"),
    ] {
        let good = profile.read(name);
        profile.edit(name, broken);
        let error = format!("{:#}", profile.launch().unwrap_err());
        let start = format!("Agent's {name} cannot be read: ");
        assert!(error.starts_with(&start), "{error}");
        assert!(error.ends_with(". EVY left it unchanged."), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
        assert_eq!(profile.read(name), broken);
        profile.edit(name, &good);
    }
    std::fs::remove_file(profile.at("config.yaml")).unwrap();
    std::fs::create_dir(profile.at("config.yaml")).unwrap();
    let error = format!("{:#}", profile.launch().unwrap_err());
    assert!(error.contains("not a regular file"), "{error}");
}

/// Every file is read before one is written, whichever of them cannot be read.
#[test]
fn an_unreadable_file_keeps_the_others_from_being_written() {
    let profile = Profile::launched();
    for (broken, other, mine) in [
        ("settings.json", "config.yaml", "mode: mine\n"),
        ("config.yaml", "settings.json", r#"{"token": "old"}"#),
    ] {
        let good = profile.read(broken);
        profile.edit(broken, "[");
        profile.edit(other, mine);
        profile.launch().unwrap_err();
        assert_eq!(profile.read(other), mine, "{other}");
        profile.edit(broken, &good);
    }
}

#[test]
fn a_symlink_is_refused() {
    let refused = |profile: &Profile, theirs: &Path| {
        let before = std::fs::read(theirs).unwrap();
        let error = format!("{:#}", profile.launch().unwrap_err());
        assert!(error.contains("symbolic link"), "{error}");
        assert_eq!(std::fs::read(theirs).unwrap(), before);
    };
    let profile = Profile::launched();
    let theirs = profile.dir.path().join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    let file = theirs.join("config.yaml");
    std::fs::rename(profile.at("config.yaml"), &file).unwrap();
    std::os::unix::fs::symlink(&file, profile.at("config.yaml")).unwrap();
    refused(&profile, &file);

    let profile = Profile::new();
    std::os::unix::fs::symlink(&theirs, profile.dir.path().join("profile")).unwrap();
    refused(&profile, &file);
    assert_eq!(std::fs::read_dir(&theirs).unwrap().count(), 1);
}

#[test]
fn a_failed_check_writes_no_file_of_the_set() {
    let profile = Profile::launched();
    profile.edit("config.yaml", "mode: mine\n");
    profile.edit("settings.json", "{}");
    std::fs::remove_file(profile.at("PROMPT.md")).unwrap();
    let checked = profile.set().settle(|trees| -> Result<()> {
        assert_eq!(trees[0], json!({"mode": "manual", "model": "evys"}));
        assert_eq!(trees[1], json!({"token": "new"}));
        assert_eq!(trees[2], json!(PROMPT));
        Err(anyhow!("refused"))
    });
    assert_eq!(checked.unwrap_err().to_string(), "refused");
    assert_eq!(profile.read("config.yaml"), "mode: mine\n");
    assert_eq!(profile.read("settings.json"), "{}");
    assert!(!profile.at("PROMPT.md").exists());
}

/// The check runs between the read and the write, so an edit made in it is one made meanwhile.
#[test]
fn a_file_edited_during_the_launch_is_read_again() {
    let profile = Profile::launched();
    let checks = Cell::new(0);
    let edit = |until: usize| {
        checks.set(0);
        profile.set().settle(|_| {
            checks.set(checks.get() + 1);
            if checks.get() <= until {
                let mine = format!("mode: mine\nmodel: edit {}\n", checks.get());
                profile.edit("config.yaml", &mine);
            }
            Ok(())
        })
    };
    edit(1).unwrap();
    assert_eq!(checks.get(), 2);
    let config = json!({"mode": "manual", "model": "edit 1"});
    assert_eq!(profile.tree("config.yaml"), config);

    let error = edit(2).unwrap_err().to_string();
    assert!(error.contains("config.yaml cannot be read"), "{error}");
    assert_eq!(profile.read("config.yaml"), "mode: mine\nmodel: edit 2\n");
}

#[test]
fn an_owner_only_file_is_made_owner_only_even_when_unchanged() {
    let profile = Profile::launched();
    let open = |name: &str, mode: u32| {
        std::fs::set_permissions(profile.at(name), Permissions::from_mode(mode)).unwrap();
    };
    open("settings.json", 0o644);
    profile.launch().unwrap();
    assert_eq!(profile.mode("settings.json"), 0o600);
    assert_eq!(profile.read("settings.json"), SETTINGS);

    // One the owner closed is not opened by a rewrite.
    open("config.yaml", 0o600);
    profile.edit("config.yaml", "mode: mine\n");
    profile.launch().unwrap();
    assert_eq!(profile.mode("config.yaml"), 0o600);
}

/// `PyYAML` reads YAML 1.1, where a bare `off` is false.
#[test]
fn yaml_strings_stay_quoted() {
    let profile = Profile::launched();
    profile.edit("config.yaml", "mode: mine\nextra: \"off\"\nbare: off\n");
    profile.launch().unwrap();
    let written = profile.read("config.yaml");
    assert!(written.contains("extra: \"off\""), "{written}");
    assert!(written.contains("bare: false"), "{written}");
}

#[test]
fn the_text_file_is_written_once() {
    let profile = Profile::launched();
    for mine in ["my own words", ""] {
        profile.edit("PROMPT.md", mine);
        profile.launch().unwrap();
        assert_eq!(profile.read("PROMPT.md"), mine);
    }
}

#[test]
fn a_copy_of_evys_without_a_value_every_launch_has_is_refused() {
    let profile = Profile::launched();
    let mut set = profile.set();
    "model: evys\n".clone_into(&mut set.files[0].evys);
    let error = set.settle(|_| Ok(())).unwrap_err().to_string();
    assert!(error.contains("EVY's copy has no mode"), "{error}");
    assert_eq!(profile.read("config.yaml"), CONFIG);
}
