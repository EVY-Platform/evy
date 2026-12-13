//! The `evy` binary's configuration boundary, run as a child process with a cleared environment:
//! flag over environment over packaged default, `--print-id` without Docker or a model service,
//! and invalid overrides failing before anything is created.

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

/// `evy <args>` with only `HOME` and the given variables set.
fn evy(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(EVY);
    cmd.env_clear().env("HOME", home).args(args);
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
