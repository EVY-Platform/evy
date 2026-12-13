//! The `evy` binary's configuration boundary, run as a child process with a cleared environment:
//! flag over environment over packaged default, `--print-id` without Docker or a model service,
//! and invalid overrides failing before anything is created. Every run starts outside the
//! checkout.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const EVY: &str = env!("CARGO_BIN_EXE_evy");

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../config/fixtures/desktop/configuration.json"
    ))
    .unwrap()
}

/// `evy <args>` with only `HOME` and the given variables set, run from `home` so the binary
/// works outside the checkout: every resource it needs is embedded.
fn evy(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(EVY);
    cmd.env_clear()
        .env("HOME", home)
        .current_dir(home)
        .args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn printed_id(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = String::from_utf8(out.stdout.clone())
        .unwrap()
        .trim()
        .to_owned();
    let length = fixture()["host_id_hex_length"].as_u64().unwrap() as usize;
    assert_eq!(id.len(), length, "{id}");
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
    id
}

fn key_file(dir: &Path) -> std::path::PathBuf {
    dir.join(fixture()["secret_key_file"].as_str().unwrap())
}

#[test]
fn print_id_uses_the_packaged_default_under_home() {
    let tmp = tempfile::tempdir().unwrap();
    let id = printed_id(&evy(tmp.path(), &[], &["--print-id"]));
    let rel = fixture()["default_data_dir_under_home"]
        .as_str()
        .unwrap()
        .to_owned();
    let dir = tmp.path().join(rel);
    assert!(key_file(&dir).is_file());
    assert_eq!(
        printed_id(&evy(tmp.path(), &[], &["--print-id"])),
        id,
        "stable"
    );
}

#[test]
fn data_dir_flag_wins_over_the_environment() {
    let tmp = tempfile::tempdir().unwrap();
    let from_env = tmp.path().join("env");
    let from_flag = tmp.path().join("flag");
    let env_dir = from_env.to_str().unwrap();
    printed_id(&evy(
        tmp.path(),
        &[("EVY_DATA_DIR", env_dir)],
        &["--print-id"],
    ));
    assert!(key_file(&from_env).is_file());

    let flag_dir = from_flag.to_str().unwrap();
    std::fs::remove_dir_all(&from_env).unwrap();
    printed_id(&evy(
        tmp.path(),
        &[("EVY_DATA_DIR", env_dir)],
        &["--print-id", "--data-dir", flag_dir],
    ));
    assert!(key_file(&from_flag).is_file());
    assert!(!from_env.exists(), "the environment lost to the flag");
}

#[test]
fn print_id_needs_neither_docker_nor_a_model_service() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture();
    let env: Vec<(&str, &str)> = f["unreachable_model_service"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str().unwrap()))
        .collect();
    let dir = tmp.path().join("host");
    printed_id(&evy(
        tmp.path(),
        &env,
        &["--print-id", "--data-dir", dir.to_str().unwrap()],
    ));
}

#[test]
fn an_invalid_override_fails_before_creating_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let f = fixture();
    let (name, value) = f["invalid"].as_object().unwrap().iter().next().unwrap();
    let dir = tmp.path().join("host");
    for args in [
        vec!["--data-dir", dir.to_str().unwrap()],
        vec!["--print-id", "--data-dir", dir.to_str().unwrap()],
    ] {
        let out = evy(tmp.path(), &[(name, value.as_str().unwrap())], &args);
        assert!(!out.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(name.as_str()), "{stderr}");
        assert!(!dir.exists(), "{args:?} created the data dir");
    }
}

// ---- desktop settings (`config/desktop.json`) ------------------------------------------------------

mod desktop_settings {
    use std::time::Duration;

    use evy_desktop::settings::{AppAction, DESKTOP_JSON, DesktopSettings, desktop};
    use serde_json::{Value, json};

    /// Independent expectations: a change to a packaged default must change this fixture too.
    fn expected() -> Value {
        serde_json::from_str(include_str!(
            "../../../config/fixtures/desktop/desktop.json"
        ))
        .unwrap()
    }

    fn packaged() -> Value {
        serde_json::from_str(DESKTOP_JSON).unwrap()
    }

    /// Parse and validate a document; the error text if either fails.
    fn load(doc: &Value) -> Result<DesktopSettings, String> {
        let settings = DesktopSettings::parse(&doc.to_string()).map_err(|e| format!("{e:#}"))?;
        settings.validate().map_err(|e| format!("{e:#}"))?;
        Ok(settings)
    }

    fn f32_at(v: &Value, path: &str) -> f32 {
        v.pointer(path).and_then(Value::as_f64).unwrap() as f32
    }

    #[test]
    fn packaged_settings_match_the_fixture() {
        let want = expected();
        assert_eq!(
            packaged(),
            want,
            "config/desktop.json drifted from its fixture"
        );

        // The typed snapshot the app reads carries the same values, in their units.
        let s = desktop();
        assert_eq!(s, &load(&want).unwrap());
        assert_eq!(s.window.size.width, f32_at(&want, "/window/size/width"));
        assert_eq!(
            s.window.minimum_size.height,
            f32_at(&want, "/window/minimum_size/height")
        );
        assert_eq!(
            s.layout.sidebar.width,
            f32_at(&want, "/layout/sidebar/width")
        );
        assert_eq!(
            s.layout.debug_panel.min_width,
            f32_at(&want, "/layout/debug_panel/min_width")
        );
        assert_eq!(
            s.theme.text.small.as_f32(),
            f32_at(&want, "/theme/text/small")
        );
        assert_eq!(
            s.theme.radii.large.as_f32(),
            f32_at(&want, "/theme/radii/large")
        );
        assert_eq!(
            s.layout.divider_width,
            f32_at(&want, "/layout/divider_width")
        );
        assert_eq!(
            s.theme.spacing.md.0,
            f32_at(&want, "/theme/spacing_rems/md")
        );
        let background = want["theme"]["palette"]["background"].as_str().unwrap();
        let rgb = u32::from_str_radix(background.trim_start_matches('#'), 16).unwrap();
        assert_eq!(s.theme.palette.background, gpui::rgb(rgb).into());
        assert_eq!(s.theme.palette.scrollbar_track, gpui::transparent_black());
        assert_eq!(
            s.debug_panel.copy_feedback,
            Duration::from_millis(want["debug_panel"]["copy_feedback_ms"].as_u64().unwrap())
        );
        assert_eq!(
            s.shutdown.cap,
            Duration::from_millis(want["shutdown"]["cap_ms"].as_u64().unwrap())
        );
        assert_eq!(
            s.formatting.months,
            serde_json::from_value::<Vec<String>>(want["formatting"]["months"].clone()).unwrap()
        );
        assert_eq!(
            evy_desktop::window_title("B"),
            want["window"]["title_format"]
                .as_str()
                .unwrap()
                .replace("{name}", "B")
        );
    }

    /// A binding of `action` placed before the packaged ones, so it is the first in declaration
    /// order.
    fn with_first_binding(keys: &str, action: &Value) -> Value {
        let mut doc = packaged();
        doc["keybindings"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({ "keys": keys, "action": action }));
        doc
    }

    #[test]
    fn shortcut_hints_format_the_first_binding_of_each_action() {
        let f = super::fixture();
        let hints = &f["shortcut_hints"];
        let action = |v: &Value| serde_json::from_value::<AppAction>(v.clone()).unwrap();
        for (name, hint) in hints["packaged"].as_object().unwrap() {
            let action = action(&json!(name));
            assert_eq!(desktop().shortcut_hint(action).as_deref(), hint.as_str());
        }
        // Remapped actions, including multi-key chords: the binding declared first wins over the
        // packaged one, and every chord goes through the macOS keystroke formatter.
        for case in hints["remapped"].as_array().unwrap() {
            let keys = case["keys"].as_str().unwrap();
            let settings = load(&with_first_binding(keys, &case["action"])).expect(keys);
            assert_eq!(
                settings.shortcut_hint(action(&case["action"])).as_deref(),
                case["hint"].as_str(),
                "{keys}"
            );
        }
        // Quit has two bindings and no hint to show; both must stay bound.
        let quit: Vec<&str> = desktop()
            .keybindings
            .iter()
            .filter(|b| b.action == AppAction::Quit)
            .map(|b| b.keys.as_str())
            .collect();
        assert_eq!(
            quit,
            serde_json::from_value::<Vec<String>>(hints["quit"].clone()).unwrap()
        );
        assert!(!AppAction::HINTED.contains(&AppAction::Quit));
    }

    #[test]
    fn unknown_and_missing_fields_are_rejected() {
        let mut unknown = packaged();
        unknown["theme"]["palette"]["surprise"] = json!("#000000");
        assert!(DesktopSettings::parse(&unknown.to_string()).is_err());

        let mut top_level = packaged();
        top_level["surprise"] = json!(1);
        assert!(DesktopSettings::parse(&top_level.to_string()).is_err());

        let mut missing = packaged();
        missing["layout"]
            .as_object_mut()
            .unwrap()
            .remove("header_height");
        assert!(DesktopSettings::parse(&missing.to_string()).is_err());

        let mut action = packaged();
        action["keybindings"][0]["action"] = json!("launch_rockets");
        assert!(DesktopSettings::parse(&action.to_string()).is_err());
    }

    #[test]
    fn invalid_values_are_refused_with_the_setting_named() {
        type Adjust = fn(&mut Value);
        let cases: Vec<(&str, Adjust)> = vec![
            ("window size", |d| d["window"]["size"]["width"] = json!(0)),
            ("window size", |d| d["window"]["size"]["height"] = json!(-1)),
            ("window minimum size must not exceed", |d| {
                d["window"]["minimum_size"]["width"] = json!(4000)
            }),
            ("window title format", |d| {
                d["window"]["title_format"] = json!("EVY")
            }),
            ("window placement positions", |d| {
                d["window"]["placement"]["positions"] = json!(0)
            }),
            ("key binding", |d| d["keybindings"][0]["keys"] = json!("")),
            ("key binding", |d| {
                d["keybindings"][0]["keys"] = json!("hyper-d")
            }),
            ("menus", |d| d["menus"] = json!([])),
            ("layout sidebar minimum width", |d| {
                d["layout"]["sidebar"]["min_width"] = json!(500)
            }),
            ("layout debug panel width", |d| {
                d["layout"]["debug_panel"]["width"] = json!(0)
            }),
            ("chat composer lines", |d| {
                d["chat"]["composer_lines"]["min"] = json!(11)
            }),
            ("chat bubble maximum width fraction", |d| {
                d["chat"]["bubble_max_width_fraction"] = json!(1.5)
            }),
            ("theme medium radius", |d| {
                d["theme"]["radii"]["medium"] = json!(0)
            }),
            ("theme border width must not exceed", |d| {
                d["theme"]["border_width"] = json!(8)
            }),
            ("theme selection hue", |d| {
                d["theme"]["selection"]["hue_degrees"] = json!(400)
            }),
            ("theme spacing scale", |d| {
                d["theme"]["spacing_rems"]["md"] = json!(0.1)
            }),
            ("theme message text size", |d| {
                d["theme"]["text"]["message"] = json!(0)
            }),
            ("debug panel log cap", |d| {
                d["debug_panel"]["log_cap"] = json!(0)
            }),
            ("debug panel copy feedback", |d| {
                d["debug_panel"]["copy_feedback_ms"] = json!(0)
            }),
            ("formatting months", |d| {
                d["formatting"]["months"] = json!([])
            }),
            ("formatting months", |d| {
                d["formatting"]["months"].as_array_mut().unwrap().pop();
            }),
            ("formatting age units must be ascending", |d| {
                d["formatting"]["age"]["units"]
                    .as_array_mut()
                    .unwrap()
                    .reverse()
            }),
            ("formatting thousands group", |d| {
                d["formatting"]["thousands"]["group"] = json!(0)
            }),
            ("shutdown cap", |d| d["shutdown"]["cap_ms"] = json!(0)),
            ("engine runtime worker threads", |d| {
                d["engine_runtime"]["worker_threads"] = json!(0)
            }),
            ("#rrggbb", |d| d["theme"]["palette"]["red"] = json!("red")),
            // The same chord, however its modifiers are spelled, cannot trigger two actions.
            ("bound to both", |d| {
                d["keybindings"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "keys": "cmd-d", "action": "new_chat" }))
            }),
            ("bound to both", |d| {
                d["keybindings"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "keys": "cmd-shift-k cmd-n", "action": "quit" }));
                d["keybindings"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "keys": "shift-cmd-k cmd-n", "action": "new_chat" }))
            }),
            // A control that prints its shortcut needs a binding to print.
            ("NewChat has no key binding", |d| {
                d["keybindings"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|b| b["action"] != "new_chat")
            }),
            ("ToggleDebugPanel has no key binding", |d| {
                d["keybindings"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|b| b["action"] != "toggle_debug_panel")
            }),
        ];
        for (named, adjust) in cases {
            let mut doc = packaged();
            adjust(&mut doc);
            let err = load(&doc).expect_err(named);
            assert!(err.contains(named), "{named}: {err}");
        }
    }
}
