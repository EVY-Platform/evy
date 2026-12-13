//! Runtime image definitions: `config/runtimes/<kind>/image.json` plus the Dockerfile template in
//! `runtimes/<kind>/Dockerfile`, both embedded in the host binary (no build context is ever read
//! from disk).
//!
//! The resource's `inputs` are the image's pins and paths. Each is passed to `docker build` as a
//! `--build-arg` and must be declared, without a default, as an `ARG` in the Dockerfile. A string
//! may refer to another input as `{NAME}` (or `{NAME|short}` for its first `commit_abbreviation`
//! characters, a Docker setting); a list is joined with spaces; an object is passed as compact
//! JSON. The `tag`, `executable`, `command`, `versions` and `container` sections use the same
//! references, so the adapters read their mount paths and the version they display from the same
//! values the image is built with. The `ENTRYPOINT` is the shared `entrypoint_prefix` (the init
//! process) followed by the image's `executable`.
//!
//! Identity: the build digest is SHA-256 over the normalised Dockerfile and the sorted build
//! arguments. When it equals the recorded `baseline_digest` the image keeps its descriptive tag
//! (`<repository>:<tag>`), so an unchanged image is found under the tag it was always built with;
//! any other input set appends the first `digest_abbreviation` digest characters (a Docker
//! setting shared by every image) to the tag and
//! therefore builds a new image. Change an input together with the descriptor (version, commit or
//! suffix in `tag`) and record the new digest; never record a new baseline under an old tag.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// A resolved runtime image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeImage<C> {
    /// `<repository>:<descriptor>[-<digest prefix>]`.
    pub tag: String,
    /// The Dockerfile sent to `docker build` on stdin.
    pub dockerfile: String,
    /// Every `--build-arg`, sorted by name.
    pub build_args: BTreeMap<String, String>,
    /// Hex SHA-256 of the normalised Dockerfile and the build arguments.
    pub digest: String,
    /// Shown in the debug panel.
    pub versions: BTreeMap<String, String>,
    /// Paths and commands the adapter uses inside the container.
    pub container: C,
}

/// What the Pi adapter needs from its image.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiContainer {
    /// Mount target of the Pi home (the profile and sessions live below it).
    pub home: String,
    /// Mount target of the workspace and the session cwd.
    pub workspace: String,
    /// Directory below the agent's `sessions/` that holds imported sessions.
    pub import_dir: String,
}

/// What the Hermes adapter needs from its image.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesContainer {
    /// Mount target of the Hermes data directory (the gateway's `HERMES_HOME`).
    pub data: String,
    /// Mount target of the workspace and the session cwd.
    pub workspace: String,
    /// The Python interpreter of the Hermes virtualenv (runs the import script).
    pub python: String,
    /// `PYTHONPATH` for the import script (the Hermes source tree).
    pub python_path: String,
    /// The Hermes profile EVY manages, below `<data>/profiles/`.
    pub profile: String,
    /// Directory below the data mount where import files are dropped.
    pub import_dir: String,
}

const PI_RESOURCE: &str = include_str!("../../../../config/runtimes/pi/image.json");
const PI_TEMPLATE: &str = include_str!("../../../../runtimes/pi/Dockerfile");
const HERMES_RESOURCE: &str = include_str!("../../../../config/runtimes/hermes/image.json");
const HERMES_TEMPLATE: &str = include_str!("../../../../runtimes/hermes/Dockerfile");

static PI: LazyLock<RuntimeImage<PiContainer>> = LazyLock::new(|| {
    RuntimeImage::from_resources(PI_RESOURCE, PI_TEMPLATE, &shared_inputs())
        .expect("packaged Pi image is valid")
});
static HERMES: LazyLock<RuntimeImage<HermesContainer>> = LazyLock::new(|| {
    RuntimeImage::from_resources(HERMES_RESOURCE, HERMES_TEMPLATE, &shared_inputs())
        .expect("packaged Hermes image is valid")
});

/// Container values shared by every runtime image (`config/docker.json` `container`), referred
/// to as `{docker.<name>}`.
pub(crate) fn shared_inputs() -> BTreeMap<String, String> {
    let container = &crate::config::defaults::DOCKER.container;
    BTreeMap::from([(
        format!("{}workspace", template_syntax().shared_prefix),
        container.workspace.clone(),
    )])
}

fn template_syntax() -> &'static crate::config::defaults::ImageTemplateResource {
    &crate::config::defaults::DOCKER.image_template
}

/// The packaged Pi image.
pub fn pi() -> &'static RuntimeImage<PiContainer> {
    &PI
}

/// The packaged Hermes image.
pub fn hermes() -> &'static RuntimeImage<HermesContainer> {
    &HERMES
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageResource<C> {
    repository: String,
    tag: String,
    baseline_digest: String,
    /// Resolved before this struct is read; kept for strictness.
    #[allow(dead_code)]
    inputs: BTreeMap<String, Value>,
    /// Appended to the shared `entrypoint_prefix`.
    executable: String,
    command: Vec<String>,
    versions: BTreeMap<String, String>,
    container: C,
}

impl<C: DeserializeOwned> RuntimeImage<C> {
    /// Resolve `resource` (image.json) against `template` (the Dockerfile).
    pub fn from_resources(
        resource: &str,
        template: &str,
        shared: &BTreeMap<String, String>,
    ) -> Result<RuntimeImage<C>> {
        let mut raw: Value =
            serde_json::from_str(resource).context("parsing the image resource")?;
        let object = raw
            .as_object_mut()
            .ok_or_else(|| anyhow!("the image resource must be an object"))?;
        let syntax = template_syntax();
        let abbreviation = syntax.commit_abbreviation;
        if abbreviation == 0 {
            bail!("commit_abbreviation must be positive");
        }
        if syntax.digest_abbreviation == 0 || syntax.digest_abbreviation > 64 {
            bail!("digest_abbreviation must be between 1 and 64");
        }
        let inputs: BTreeMap<String, Value> = serde_json::from_value(
            object
                .get("inputs")
                .cloned()
                .ok_or_else(|| anyhow!("the image resource has no inputs"))?,
        )
        .context("reading the image inputs")?;
        let build_args = resolve_inputs(&inputs, shared, abbreviation)?;
        for key in ["tag", "executable", "command", "versions", "container"] {
            if let Some(section) = object.get_mut(key) {
                interpolate_tree(section, &build_args, shared, abbreviation)
                    .with_context(|| format!("resolving the image {key}"))?;
            }
        }
        let resource: ImageResource<C> =
            serde_json::from_value(raw).context("reading the image resource")?;

        if resource.repository.is_empty() || resource.tag.is_empty() {
            bail!("the image repository and tag must not be empty");
        }
        if resource.executable.is_empty() {
            bail!("the image needs an executable");
        }
        if !is_hex(&resource.baseline_digest, 64) {
            bail!("baseline_digest must be 64 lowercase hex characters");
        }
        check_declared_args(template, &build_args)?;
        let entrypoint: Vec<String> = syntax
            .entrypoint_prefix
            .iter()
            .cloned()
            .chain([resource.executable])
            .collect();
        let dockerfile = render_template(template, &entrypoint, &resource.command)?;
        let digest = build_digest(&dockerfile, &build_args);
        let descriptor = if digest == resource.baseline_digest {
            resource.tag
        } else {
            format!("{}-{}", resource.tag, &digest[..syntax.digest_abbreviation])
        };
        Ok(RuntimeImage {
            tag: format!("{}:{descriptor}", resource.repository),
            dockerfile,
            build_args,
            digest,
            versions: resource.versions,
            container: resource.container,
        })
    }
}

/// Every input as its build-argument string, references resolved.
fn resolve_inputs(
    inputs: &BTreeMap<String, Value>,
    shared: &BTreeMap<String, String>,
    abbreviation: usize,
) -> Result<BTreeMap<String, String>> {
    let mut resolved = BTreeMap::new();
    for name in inputs.keys() {
        let context = Inputs {
            inputs,
            shared,
            abbreviation,
        };
        resolve_input(name, &context, &mut resolved, &mut Vec::new())?;
    }
    Ok(resolved)
}

struct Inputs<'a> {
    inputs: &'a BTreeMap<String, Value>,
    shared: &'a BTreeMap<String, String>,
    abbreviation: usize,
}

fn resolve_input(
    name: &str,
    context: &Inputs<'_>,
    resolved: &mut BTreeMap<String, String>,
    visiting: &mut Vec<String>,
) -> Result<String> {
    let Inputs {
        inputs,
        shared,
        abbreviation,
    } = *context;
    if let Some(done) = resolved.get(name) {
        return Ok(done.clone());
    }
    if let Some(value) = shared.get(name) {
        return Ok(value.clone());
    }
    if visiting.iter().any(|v| v == name) {
        bail!("image input {name} refers to itself");
    }
    let raw = inputs
        .get(name)
        .ok_or_else(|| anyhow!("unknown image input {name}"))?;
    visiting.push(name.to_string());
    let mut lookup = |reference: &str| -> Result<String> {
        resolve_input(reference, context, resolved, visiting)
    };
    let value = match raw {
        Value::String(text) => interpolate(text, abbreviation, &mut lookup)?,
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                let text = item
                    .as_str()
                    .ok_or_else(|| anyhow!("image input {name} must list strings"))?;
                parts.push(interpolate(text, abbreviation, &mut lookup)?);
            }
            parts.join(" ")
        }
        Value::Object(_) => {
            let mut tree = raw.clone();
            interpolate_value(&mut tree, abbreviation, &mut lookup)?;
            serde_json::to_string(&tree)?
        }
        _ => bail!("image input {name} must be a string, a list of strings or an object"),
    };
    visiting.pop();
    if value.is_empty() {
        bail!("image input {name} is empty");
    }
    resolved.insert(name.to_string(), value.clone());
    Ok(value)
}

/// Resolve references in every string of a resource section.
fn interpolate_tree(
    tree: &mut Value,
    build_args: &BTreeMap<String, String>,
    shared: &BTreeMap<String, String>,
    abbreviation: usize,
) -> Result<()> {
    let mut lookup = |reference: &str| -> Result<String> {
        build_args
            .get(reference)
            .or_else(|| shared.get(reference))
            .cloned()
            .ok_or_else(|| anyhow!("unknown image input {reference}"))
    };
    interpolate_value(tree, abbreviation, &mut lookup)
}

fn interpolate_value(
    tree: &mut Value,
    abbreviation: usize,
    lookup: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<()> {
    match tree {
        Value::String(text) => *text = interpolate(text, abbreviation, lookup)?,
        Value::Array(items) => {
            for item in items {
                interpolate_value(item, abbreviation, lookup)?;
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                interpolate_value(item, abbreviation, lookup)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Replace `{NAME}` and `{NAME|short}` in `text`.
fn interpolate(
    text: &str,
    abbreviation: usize,
    lookup: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after
            .find('}')
            .ok_or_else(|| anyhow!("unclosed reference in {text:?}"))?;
        let reference = &after[..end];
        let (name, filter) = match reference.split_once('|') {
            Some((name, filter)) => (name, Some(filter)),
            None => (reference, None),
        };
        let value = lookup(name)?;
        match filter {
            None => out.push_str(&value),
            Some("short") => {
                let short = value
                    .get(..abbreviation)
                    .ok_or_else(|| anyhow!("{name} is shorter than the abbreviation"))?;
                out.push_str(short);
            }
            Some(other) => bail!("unknown filter {other:?} in {text:?}"),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The names of the Dockerfile's `ARG` instructions; an `ARG` with a default is an error.
pub(crate) fn declared_args(template: &str) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for line in template.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("ARG ") else {
            continue;
        };
        for item in rest.split_whitespace() {
            if item.contains('=') {
                bail!("Dockerfile ARG {item} has a default; supply it from the image resource");
            }
            names.insert(item.to_string());
        }
    }
    Ok(names)
}

fn check_declared_args(template: &str, build_args: &BTreeMap<String, String>) -> Result<()> {
    let declared = declared_args(template)?;
    let supplied: BTreeSet<String> = build_args.keys().cloned().collect();
    let missing: Vec<_> = declared.difference(&supplied).collect();
    let unused: Vec<_> = supplied.difference(&declared).collect();
    if !missing.is_empty() || !unused.is_empty() {
        bail!(
            "Dockerfile ARGs and image inputs differ (declared without a value: {missing:?}; \
             values never declared: {unused:?})"
        );
    }
    Ok(())
}

/// Fill in the exec-form `ENTRYPOINT` and `CMD`. Each marker must appear exactly when its
/// section has a value.
fn render_template(template: &str, entrypoint: &[String], command: &[String]) -> Result<String> {
    let mut out = template.to_string();
    let markers = template_syntax();
    for (marker, values) in [
        (&markers.entrypoint_marker, entrypoint),
        (&markers.command_marker, command),
    ] {
        let count = out.matches(marker).count();
        match (count, values.is_empty()) {
            (0, true) => {}
            (1, false) => out = out.replace(marker, &serde_json::to_string(values)?),
            _ => bail!("the Dockerfile must use {marker} once exactly when the resource sets it"),
        }
    }
    if out.contains("{{") {
        bail!("the Dockerfile has an unknown template marker");
    }
    Ok(out)
}

/// The Dockerfile with comments, blank lines and trailing whitespace removed. Parser directives
/// (`# syntax=…` and the like, before any instruction) are kept: they change the build.
fn normalise(dockerfile: &str) -> String {
    let mut out = Vec::new();
    let mut in_directives = true;
    for line in dockerfile.lines() {
        let line = line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(comment) = trimmed.strip_prefix('#') {
            let directive = comment
                .split_once('=')
                .is_some_and(|(key, _)| key.trim().chars().all(|c| c.is_ascii_alphabetic()));
            if in_directives && directive {
                out.push(trimmed);
            }
            continue;
        }
        in_directives = false;
        out.push(line);
    }
    out.join("\n")
}

/// SHA-256 over the normalised Dockerfile and the sorted build arguments.
pub(crate) fn build_digest(dockerfile: &str, build_args: &BTreeMap<String, String>) -> String {
    let canonical = serde_json::json!({
        "dockerfile": normalise(dockerfile),
        "build_args": build_args,
    });
    hex::encode(Sha256::digest(canonical.to_string().as_bytes()))
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

#[cfg(test)]
impl<C: DeserializeOwned> RuntimeImage<C> {
    fn from_resources_for_test(resource: &str, template: &str) -> Result<RuntimeImage<C>> {
        RuntimeImage::from_resources(resource, template, &shared_inputs())
    }
}

/// Expected image identities and container paths, independent of the resources.
#[cfg(test)]
pub(crate) fn expected_images() -> Value {
    serde_json::from_str(include_str!("../../../../config/fixtures/host/images.json")).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(raw: &str) -> Value {
        serde_json::from_str(raw).unwrap()
    }

    fn with_input(raw: &str, name: &str, value: &str) -> String {
        let mut v = resource(raw);
        v["inputs"][name] = Value::String(value.into());
        v.to_string()
    }

    fn expected() -> Value {
        expected_images()
    }

    #[test]
    #[ignore = "prints the digests to record as baseline_digest"]
    fn print_digests() {
        println!("pi {}", pi().digest);
        println!("hermes {}", hermes().digest);
    }

    #[test]
    fn packaged_images_keep_their_tags_versions_and_paths() {
        let want = expected();
        assert_eq!(pi().tag, want["pi"]["tag"]);
        assert_eq!(hermes().tag, want["hermes"]["tag"]);
        assert_eq!(
            serde_json::to_value(&pi().versions).unwrap(),
            want["pi"]["versions"]
        );
        assert_eq!(
            serde_json::to_value(&hermes().versions).unwrap(),
            want["hermes"]["versions"]
        );
        assert_eq!(pi().container.home, want["pi"]["home"]);
        assert_eq!(pi().container.workspace, want["pi"]["workspace"]);
        assert_eq!(hermes().container.data, want["hermes"]["data"]);
        assert_eq!(hermes().container.workspace, want["hermes"]["workspace"]);
        assert_eq!(hermes().container.python, want["hermes"]["python"]);
        assert_eq!(
            hermes().container.python_path,
            want["hermes"]["python_path"]
        );
        assert_eq!(hermes().container.profile, want["hermes"]["profile"]);
        assert_eq!(hermes().container.import_dir, want["hermes"]["import_dir"]);
        assert_eq!(pi().container.import_dir, want["pi"]["import_dir"]);
    }

    #[test]
    fn build_args_cover_every_declared_arg_without_defaults() {
        for (template, args) in [
            (PI_TEMPLATE, &pi().build_args),
            (HERMES_TEMPLATE, &hermes().build_args),
        ] {
            let declared = declared_args(template).unwrap();
            assert_eq!(
                declared,
                args.keys().cloned().collect::<BTreeSet<_>>(),
                "every ARG has a value and every value an ARG"
            );
            for (name, value) in args {
                // An object input is JSON; look inside its strings for unresolved references.
                let text = match serde_json::from_str::<Value>(value) {
                    Ok(Value::Object(map)) => Value::Object(map)
                        .to_string()
                        .trim_start_matches('{')
                        .trim_end_matches('}')
                        .to_string(),
                    _ => value.clone(),
                };
                assert!(!value.is_empty() && !text.contains('{'), "{name}={value}");
            }
        }
        // Derived inputs are resolved from the full ones.
        let want = expected();
        for (image, args) in [("pi", &pi().build_args), ("hermes", &hermes().build_args)] {
            assert_eq!(
                serde_json::to_value(args).unwrap(),
                want[image]["build_args"],
                "{image}"
            );
        }
        let stamp: Value =
            serde_json::from_str(&hermes().build_args["HERMES_INSTALL_STAMP"]).unwrap();
        assert_eq!(stamp, want["hermes"]["install_stamp"]);
    }

    /// The packaged images render exactly as recorded: Dockerfile bytes, build arguments,
    /// entrypoint, digest and tag. Any drift here rebuilds every user's image.
    #[test]
    fn packaged_images_render_byte_identically() {
        let want = expected();
        for (image, tag, dockerfile, args, digest) in [
            (
                "pi",
                &pi().tag,
                &pi().dockerfile,
                &pi().build_args,
                &pi().digest,
            ),
            (
                "hermes",
                &hermes().tag,
                &hermes().dockerfile,
                &hermes().build_args,
                &hermes().digest,
            ),
        ] {
            let recorded = &want[image];
            assert_eq!(tag, &recorded["tag"], "{image}");
            assert_eq!(digest, &recorded["digest"], "{image}");
            assert_eq!(
                hex::encode(Sha256::digest(dockerfile.as_bytes())),
                recorded["dockerfile_sha256"],
                "{image}"
            );
            assert_eq!(
                serde_json::to_value(args).unwrap(),
                recorded["build_args"],
                "{image}"
            );
            assert_eq!(&build_digest(dockerfile, args), digest, "{image}");
            let entrypoints: Vec<Value> = dockerfile
                .lines()
                .filter_map(|l| l.strip_prefix("ENTRYPOINT "))
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(entrypoints, [recorded["entrypoint"].clone()], "{image}");
        }
    }

    #[test]
    fn an_arg_with_a_default_or_without_a_value_is_refused() {
        let err = RuntimeImage::<PiContainer>::from_resources_for_test(
            PI_RESOURCE,
            &PI_TEMPLATE.replace("ARG PI_VERSION", "ARG PI_VERSION=9.9.9"),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("has a default"), "{err:#}");
        let err = RuntimeImage::<PiContainer>::from_resources_for_test(
            PI_RESOURCE,
            &PI_TEMPLATE.replace("ARG PI_VERSION", "ARG PI_VERSION\nARG PI_EXTRA"),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("PI_EXTRA"), "{err:#}");
        let mut unused = resource(PI_RESOURCE);
        unused["inputs"]["PI_UNUSED"] = Value::String("x".into());
        let err =
            RuntimeImage::<PiContainer>::from_resources_for_test(&unused.to_string(), PI_TEMPLATE)
                .unwrap_err();
        assert!(format!("{err:#}").contains("PI_UNUSED"), "{err:#}");
        // A reference to a missing or self-referring input.
        for (name, value) in [("PI_HOME", "{NOPE}/x"), ("PI_HOME", "{PI_AGENT_DIR}")] {
            assert!(
                RuntimeImage::<PiContainer>::from_resources_for_test(
                    &with_input(PI_RESOURCE, name, value),
                    PI_TEMPLATE
                )
                .is_err(),
                "{name}={value}"
            );
        }
    }

    #[test]
    fn the_rendered_dockerfile_carries_the_resource_entrypoint_and_command() {
        let want = expected();
        for (image, dockerfile) in [("pi", &pi().dockerfile), ("hermes", &hermes().dockerfile)] {
            assert!(!dockerfile.contains("{{"), "{image}");
            let entrypoint = format!("ENTRYPOINT {}", want[image]["entrypoint"]);
            assert!(dockerfile.contains(&entrypoint), "{image}: {entrypoint}");
        }
        assert!(
            hermes()
                .dockerfile
                .contains(&format!("CMD {}", want["hermes"]["command"]))
        );
        assert!(!pi().dockerfile.contains("\nCMD "));
    }

    /// The image instructions create and declare the paths the adapters mount.
    #[test]
    fn mounts_match_the_image_volumes_and_workdirs() {
        let expand = |text: &str, args: &BTreeMap<String, String>| {
            let mut out = text.to_string();
            for (k, v) in args {
                out = out.replace(&format!("${{{k}}}"), v);
            }
            out
        };
        let volumes: Vec<String> = pi()
            .dockerfile
            .lines()
            .filter_map(|l| l.strip_prefix("VOLUME "))
            .flat_map(|l| {
                expand(l, &pi().build_args)
                    .split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .collect();
        assert!(volumes.contains(&pi().container.home), "{volumes:?}");
        assert!(volumes.contains(&pi().container.workspace), "{volumes:?}");
        let workdirs: Vec<String> = hermes()
            .dockerfile
            .lines()
            .filter_map(|l| l.strip_prefix("WORKDIR "))
            .map(|l| expand(l, &hermes().build_args))
            .collect();
        assert!(workdirs.contains(&hermes().container.data), "{workdirs:?}");
        assert!(
            workdirs.contains(&hermes().container.python_path),
            "{workdirs:?}"
        );
        assert!(
            hermes()
                .container
                .python
                .starts_with(&hermes().build_args["HERMES_VENV_BIN"])
        );
    }

    #[test]
    fn pins_are_full_and_verified_by_the_build() {
        let want = expected();
        for (image, args, dockerfile) in [
            ("pi", &pi().build_args, &pi().dockerfile),
            ("hermes", &hermes().build_args, &hermes().dockerfile),
        ] {
            for name in want[image]["commits"].as_array().unwrap() {
                assert!(is_hex(&args[name.as_str().unwrap()], 40), "{image} {name}");
            }
            for name in want[image]["checksums"].as_array().unwrap() {
                let value = &args[name.as_str().unwrap()];
                let hash = value.rsplit(['@', ':']).next().unwrap();
                assert!(is_hex(hash, 64), "{image} {name}: {value}");
            }
            for check in want[image]["verifications"].as_array().unwrap() {
                assert!(
                    dockerfile.contains(check.as_str().unwrap()),
                    "{image} keeps {check}"
                );
            }
        }
    }

    #[test]
    fn identity_is_cached_while_inputs_are_unchanged_and_new_when_a_pin_changes() {
        let want = expected();
        let abbreviation = want["digest_abbreviation"].as_u64().unwrap() as usize;
        let bump = &want["variants"]["bumped_pin"];
        let moved_to = &want["variants"]["moved_workspace"];
        // Same inputs, same digest, baseline tag.
        let again =
            RuntimeImage::<PiContainer>::from_resources_for_test(PI_RESOURCE, PI_TEMPLATE).unwrap();
        assert_eq!(again.digest, pi().digest);
        assert_eq!(again.tag, pi().tag);
        assert!(!pi().tag.contains(&pi().digest[..abbreviation]));

        // A comment or blank line does not change the image.
        let commented = format!("{PI_TEMPLATE}\n# a note\n\n");
        let same =
            RuntimeImage::<PiContainer>::from_resources_for_test(PI_RESOURCE, &commented).unwrap();
        assert_eq!(same.tag, pi().tag);

        // A changed pin gets a new descriptor; a changed step under the same descriptor gets the
        // digest appended.
        let bumped_value = bump["value"].as_str().unwrap();
        let bumped = RuntimeImage::<PiContainer>::from_resources_for_test(
            &with_input(PI_RESOURCE, bump["input"].as_str().unwrap(), bumped_value),
            PI_TEMPLATE,
        )
        .unwrap();
        assert_ne!(bumped.digest, pi().digest);
        assert!(
            bumped.tag.starts_with(bump["tag_prefix"].as_str().unwrap()),
            "{}",
            bumped.tag
        );
        assert!(bumped.tag.ends_with(&bumped.digest[..abbreviation]));
        assert_eq!(
            bumped.versions[bump["version_key"].as_str().unwrap()],
            bumped_value
        );
        let stepped = RuntimeImage::<PiContainer>::from_resources_for_test(
            PI_RESOURCE,
            &PI_TEMPLATE.replace("--no-audit", "--no-audit --prefer-offline"),
        )
        .unwrap();
        assert_eq!(
            stepped.tag,
            format!("{}-{}", pi().tag, &stepped.digest[..abbreviation])
        );
        // A moved mount path changes the image as well as the adapter's mount.
        let moved_value = moved_to["value"].as_str().unwrap();
        let moved = RuntimeImage::<PiContainer>::from_resources_for_test(
            &with_input(
                PI_RESOURCE,
                moved_to["input"].as_str().unwrap(),
                moved_value,
            ),
            PI_TEMPLATE,
        )
        .unwrap();
        assert_ne!(moved.tag, pi().tag);
        assert_eq!(moved.container.workspace, moved_value);
    }

    #[test]
    fn the_digest_ignores_tag_and_baseline_fields() {
        let mut v = resource(PI_RESOURCE);
        v["baseline_digest"] = Value::String("f".repeat(64));
        v["tag"] = Value::String("other".into());
        let other =
            RuntimeImage::<PiContainer>::from_resources_for_test(&v.to_string(), PI_TEMPLATE)
                .unwrap();
        assert_eq!(other.digest, pi().digest);
    }
}
