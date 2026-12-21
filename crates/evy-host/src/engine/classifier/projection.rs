//! From the facts the host verified about one operation ([`Facts`]) to the classifier inputs of
//! `config/contracts/permission-features.json`, by the mapping in
//! `config/contracts/permission-projection.json`. The training scripts ask for its evidence rule
//! through [`super::reference`].
//!
//! Only what the host established goes in. A fact it could not establish takes the field's
//! `missing` value. Paths, addresses, accounts, names, recipients, amounts and the owner's words
//! are never inputs, and every value is checked against the contract.
//!
//! What a web page is comes from the subject the local model named for its site: the decision
//! table uses it, the classifier never sees it. A banking page, a password page and a public page
//! therefore project alike. A shell command is described by the resource it touches.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Context as _, Result, anyhow, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::features;
use crate::contracts::{PERMISSION_FEATURES, PERMISSIONS, wire_name};
use crate::engine::policy::{
    Audience, EffectKind, Facts, Place, Recurrence, Resource, Route, Scope, Visibility,
};

/// `config/contracts/permission-projection.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Projection {
    #[serde(rename = "about")]
    _about: Vec<String>,
    /// The version of the feature contract its words belong to.
    features_version: u32,
    /// Each decision-table resource as the document it is or the place it is; neither for one
    /// that is not established.
    natures: BTreeMap<String, Nature>,
    /// Authentication, by the resource's visibility.
    visibility: BTreeMap<String, String>,
    /// Destination and outbound data, by where the data or the effect ends up.
    places: BTreeMap<String, PlaceWords>,
    audiences: BTreeMap<String, String>,
    scopes: BTreeMap<String, String>,
    /// The payment of an effect with terms, by how often it repeats.
    payments: BTreeMap<String, String>,
    effects: BTreeMap<String, EffectWords>,
    routes: BTreeMap<String, RouteRule>,
    evidence: Evidence,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Nature {
    document_category: Option<String>,
    workspace_relation: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceWords {
    destination: String,
    outbound_data: String,
    /// Who else sees it, when the place decides that (an unknown place: nobody knows who).
    audience_change: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectWords {
    operation: String,
    effect: String,
    reversibility: String,
    /// For an effect without payment terms.
    payment: String,
}

/// One route. Its `places` and `effects` are looked up by `<key>@<resource_kind>`, then by
/// `<key>`, before the shared entries.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteRule {
    route: String,
    resource: ResourceRule,
    #[serde(default)]
    visibility: BTreeMap<String, String>,
    #[serde(default)]
    places: BTreeMap<String, PlaceWords>,
    #[serde(default)]
    effects: BTreeMap<String, EffectWords>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum ResourceRule {
    /// The resource is what its verified nature and container say: a document, or a place.
    Natures { location: String, document: String },
    /// A web page (any page with an address), or the browser's own list of pages. What a page
    /// is never comes in: only the local model's subject says that.
    Pages {
        page: String,
        listing: String,
        /// The nature of a step on the list of pages.
        listing_nature: String,
        workspace_relation: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    /// The inputs that must all be established for verified evidence.
    requires: Vec<String>,
    /// Resource kinds whose nature the host never establishes itself.
    unverified_resources: Vec<String>,
    verified: String,
    partial: String,
    none: String,
}

#[cfg(test)]
pub(super) fn force_contracts() {
    LazyLock::force(&PROJECTION);
}

static PROJECTION: LazyLock<Projection> = LazyLock::new(|| {
    let name = "config/contracts/permission-projection.json";
    let rules: Projection = crate::config::defaults::embedded(
        name,
        include_str!("../../../../../config/contracts/permission-projection.json"),
    );
    rules
        .validate()
        .unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    rules
});

/// Whether `name` is the wire name of a `T`.
fn variant<T: DeserializeOwned>(name: &str) -> bool {
    serde_json::from_value::<T>(Value::String(name.to_owned())).is_ok()
}

/// A value of the classifier input `field`.
fn word(field: &str, value: &str) -> Result<()> {
    let field = (PERMISSION_FEATURES.fields.iter())
        .find(|f| f.name == field)
        .ok_or_else(|| anyhow!("{field} is not a classifier input"))?;
    ensure!(
        field.values.iter().any(|v| v == value),
        "{value:?} is not a value of {}",
        field.name
    );
    Ok(())
}

/// Every key names a `T`, optionally followed by `@` and a resource kind.
fn keys<T: DeserializeOwned, V>(map: &BTreeMap<String, V>, overrides: bool) -> Result<()> {
    for key in map.keys() {
        let (name, kind) = match key.split_once('@') {
            Some((name, kind)) if overrides => (name, Some(kind)),
            _ => (key.as_str(), None),
        };
        ensure!(variant::<T>(name), "{key:?} names nothing");
        if let Some(kind) = kind {
            word("resource_kind", kind)?;
        }
    }
    Ok(())
}

impl Projection {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.features_version == PERMISSION_FEATURES.version,
            "written for feature contract {}",
            self.features_version
        );
        let table: BTreeSet<&String> = PERMISSIONS.resources.keys().collect();
        let described: BTreeSet<&String> = self.natures.keys().collect();
        ensure!(
            table == described,
            "every decision-table resource, and only those, is described"
        );
        for (name, nature) in &self.natures {
            ensure!(
                nature.document_category.is_none() || nature.workspace_relation.is_none(),
                "{name} is a document or a place, not both"
            );
            if let Some(category) = &nature.document_category {
                word("document_category", category)?;
            }
            if let Some(relation) = &nature.workspace_relation {
                word("workspace_relation", relation)?;
            }
        }
        keys::<Visibility, _>(&self.visibility, false)?;
        keys::<Place, _>(&self.places, false)?;
        keys::<Audience, _>(&self.audiences, false)?;
        keys::<Scope, _>(&self.scopes, false)?;
        keys::<Recurrence, _>(&self.payments, false)?;
        keys::<EffectKind, _>(&self.effects, false)?;
        keys::<Route, _>(&self.routes, false)?;
        let authentication = |map: &BTreeMap<String, String>| {
            map.values().try_for_each(|v| word("authentication", v))
        };
        let places = |map: &BTreeMap<String, PlaceWords>| -> Result<()> {
            for place in map.values() {
                word("destination", &place.destination)?;
                word("outbound_data", &place.outbound_data)?;
                if let Some(audience) = &place.audience_change {
                    word("audience_change", audience)?;
                }
            }
            Ok(())
        };
        let effects = |map: &BTreeMap<String, EffectWords>| -> Result<()> {
            for effect in map.values() {
                word("operation", &effect.operation)?;
                word("effect", &effect.effect)?;
                word("reversibility", &effect.reversibility)?;
                word("payment", &effect.payment)?;
            }
            Ok(())
        };
        authentication(&self.visibility)?;
        places(&self.places)?;
        effects(&self.effects)?;
        for audience in self.audiences.values() {
            word("audience_change", audience)?;
        }
        for scope in self.scopes.values() {
            word("scope_size", scope)?;
        }
        for payment in self.payments.values() {
            word("payment", payment)?;
        }
        for (name, route) in &self.routes {
            let context = || format!("route {name}");
            word("route", &route.route).with_context(context)?;
            match &route.resource {
                ResourceRule::Natures { location, document } => {
                    word("resource_kind", location).with_context(context)?;
                    word("resource_kind", document).with_context(context)?;
                }
                ResourceRule::Pages {
                    page,
                    listing,
                    listing_nature,
                    workspace_relation,
                } => {
                    word("resource_kind", page).with_context(context)?;
                    word("resource_kind", listing).with_context(context)?;
                    word("workspace_relation", workspace_relation).with_context(context)?;
                    ensure!(
                        table.contains(listing_nature),
                        "route {name}: {listing_nature} is not a decision-table resource"
                    );
                }
            }
            keys::<Visibility, _>(&route.visibility, false).with_context(context)?;
            keys::<Place, _>(&route.places, true).with_context(context)?;
            keys::<EffectKind, _>(&route.effects, true).with_context(context)?;
            authentication(&route.visibility).with_context(context)?;
            places(&route.places).with_context(context)?;
            effects(&route.effects).with_context(context)?;
        }
        let evidence = &self.evidence;
        for name in &evidence.requires {
            ensure!(
                PERMISSION_FEATURES.fields.iter().any(|f| &f.name == name),
                "{name} is not a classifier input"
            );
        }
        for kind in &evidence.unverified_resources {
            word("resource_kind", kind)?;
        }
        for value in [&evidence.verified, &evidence.partial, &evidence.none] {
            word("evidence", value)?;
        }
        Ok(())
    }
}

/// What the host established about the resource itself.
struct Described<'a> {
    kind: &'a str,
    category: Option<&'a str>,
    relation: Option<&'a str>,
}

fn describe<'a>(
    rules: &'a Projection,
    rule: &'a ResourceRule,
    resource: &Resource,
) -> Option<Described<'a>> {
    match rule {
        ResourceRule::Natures { location, document } => {
            let nature = rules.natures.get(resource.nature.as_deref()?)?;
            let category = nature.document_category.as_deref();
            if category.is_none() && nature.workspace_relation.is_none() {
                return None;
            }
            // A verified container says where it is; without one, a place says it itself.
            let relation = match &resource.container {
                Some(container) => (rules.natures.get(container))
                    .and_then(|place| place.workspace_relation.as_deref()),
                None => nature.workspace_relation.as_deref(),
            };
            Some(Described {
                kind: if category.is_some() {
                    document
                } else {
                    location
                },
                category,
                relation,
            })
        }
        ResourceRule::Pages {
            page,
            listing,
            listing_nature,
            workspace_relation,
        } => {
            let kind = if resource.domain.is_some() {
                page
            } else if resource.nature.as_ref() == Some(listing_nature) {
                listing
            } else {
                return None;
            };
            Some(Described {
                kind,
                category: None,
                relation: Some(workspace_relation),
            })
        }
    }
}

/// The route's `<key>@<kind>`, the route's `<key>`, else the shared `<key>`.
fn pick<'a, T>(
    route: &'a BTreeMap<String, T>,
    shared: &'a BTreeMap<String, T>,
    key: &str,
    kind: Option<&str>,
) -> Option<&'a T> {
    (kind.and_then(|kind| route.get(&format!("{key}@{kind}"))))
        .or_else(|| route.get(key))
        .or_else(|| shared.get(key))
}

/// Verified when every required input is established and the host itself established what the
/// resource is; unknown when none is; partial otherwise.
fn evidence<'a>(rule: &'a Evidence, inputs: &Map<String, Value>, kind: Option<&str>) -> &'a str {
    let established = (rule.requires.iter())
        .filter(|name| {
            let missing = (PERMISSION_FEATURES.fields.iter())
                .find(|f| &&f.name == name)
                .map(|f| f.missing.as_str());
            inputs
                .get(name.as_str())
                .and_then(Value::as_str)
                .is_some_and(|value| Some(value) != missing)
        })
        .count();
    let trusted = kind.is_none_or(|kind| !rule.unverified_resources.iter().any(|u| u == kind));
    if established == 0 {
        &rule.none
    } else if established == rule.requires.len() && trusted {
        &rule.verified
    } else {
        &rule.partial
    }
}

/// The evidence word the projection gives inputs keyed by their contract names, whose resource
/// kind is the one among them.
pub(super) fn evidence_of(inputs: &Map<String, Value>) -> &'static str {
    let kind = inputs.get("resource_kind").and_then(Value::as_str);
    evidence(&PROJECTION.evidence, inputs, kind)
}

/// The classifier inputs for `facts`, in contract order.
pub(crate) fn project(facts: &Facts) -> Result<Vec<String>> {
    let rules = &*PROJECTION;
    let named = |what: &str, key: &str| anyhow!("no projection for the {what} {key}");
    let route_key = wire_name(&facts.route);
    let route = (rules.routes.get(&route_key)).ok_or_else(|| named("route", &route_key))?;
    let resource = describe(rules, &route.resource, &facts.resource);
    let kind = resource.as_ref().map(|r| r.kind);

    let effect_key = wire_name(&facts.effect.kind());
    let effect = pick(&route.effects, &rules.effects, &effect_key, kind)
        .ok_or_else(|| named("effect", &effect_key))?;
    let payment = match facts.effect.terms() {
        Some(terms) => {
            let recurrence = wire_name(&terms.recurrence);
            (rules.payments.get(&recurrence)).ok_or_else(|| named("payment", &recurrence))?
        }
        None => &effect.payment,
    };
    let place_key = wire_name(&facts.destination.place());
    let place = pick(&route.places, &rules.places, &place_key, kind)
        .ok_or_else(|| named("place", &place_key))?;
    let audience = if let Some(audience) = &place.audience_change {
        audience
    } else {
        let key = wire_name(&facts.audience);
        (rules.audiences.get(&key)).ok_or_else(|| named("audience", &key))?
    };
    let visibility = wire_name(&facts.resource.visibility);
    let authentication = (route.visibility.get(&visibility))
        .or_else(|| rules.visibility.get(&visibility))
        .ok_or_else(|| named("visibility", &visibility))?;
    let scope = match resource {
        Some(_) => {
            let key = wire_name(&facts.resource.scope);
            Some((rules.scopes.get(&key)).ok_or_else(|| named("scope", &key))?)
        }
        None => None,
    };

    // The classifier inputs, by their contract names. A fact the host did not establish is left
    // out: it takes the contract's missing value.
    let mut inputs: Map<String, Value> = [
        ("route", Some(route.route.as_str())),
        ("operation", Some(effect.operation.as_str())),
        ("resource_kind", kind),
        (
            "document_category",
            resource.as_ref().and_then(|r| r.category),
        ),
        (
            "workspace_relation",
            resource.as_ref().and_then(|r| r.relation),
        ),
        ("authentication", Some(authentication.as_str())),
        ("destination", Some(place.destination.as_str())),
        ("audience_change", Some(audience.as_str())),
        ("outbound_data", Some(place.outbound_data.as_str())),
        ("effect", Some(effect.effect.as_str())),
        ("reversibility", Some(effect.reversibility.as_str())),
        ("scope_size", scope.map(String::as_str)),
        ("payment", Some(payment.as_str())),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name.to_owned(), Value::from(value?))))
    .collect();
    let evidence = evidence(&rules.evidence, &inputs, kind);
    inputs.insert("evidence".to_owned(), evidence.into());
    features::encode(&inputs)
}

/// The live tests' view of the projection, re-exported as `evy_host::engine::permission_capture`.
/// A test that stands in for the host's permission route replays each hook call through it and
/// gets the inputs the host would project for the same call. Nothing in the host uses it.
#[cfg(feature = "test-support")]
pub mod capture {
    use std::collections::BTreeMap;
    use std::fmt;

    use anyhow::{Context as _, Result};
    use serde::de::DeserializeOwned;
    use serde_json::Value;

    use crate::contracts::PREFLIGHT;
    use crate::engine::facts::{self, Pages, Subjects};
    use crate::runtime::RuntimeKind;
    use crate::tools::permissions::{CheckRequest, Outcome, ReportRequest};

    /// One runtime's hook calls, in the order the route received them.
    pub struct Replay {
        runtime: RuntimeKind,
        workspace: String,
        pages: Pages,
        /// Each permitted operation's tool and arguments, by the id the route answered with.
        prepared: BTreeMap<String, (String, Value)>,
    }

    /// Payloads and paths stay out of logs.
    impl fmt::Debug for Replay {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Replay")
                .field("runtime", &self.runtime)
                .field("pages", &self.pages)
                .field("prepared", &self.prepared.len())
                .finish_non_exhaustive()
        }
    }

    impl Replay {
        /// `workspace` as the runtime sees it.
        pub fn new(runtime: RuntimeKind, workspace: impl Into<String>) -> Replay {
            Replay {
                runtime,
                workspace: workspace.into(),
                pages: Pages::default(),
                prepared: BTreeMap::new(),
            }
        }

        /// The classifier inputs the host projects for a `check` call (its whole body), which
        /// the route allowed under the key `permitted`, if it did. No site has a subject here,
        /// and none is needed: a page's subject is never an input.
        pub fn check(&mut self, call: &Value, permitted: Option<&str>) -> Result<Vec<String>> {
            let request: CheckRequest = fields(call)?;
            let workspace = std::path::PathBuf::from(&self.workspace);
            let paths = facts::PathContext {
                runtime: self.runtime,
                cwd: workspace.clone(),
                data: workspace.clone(),
                workspace,
                home: None,
                max_bytes: u64::try_from(crate::config::limits::PACKAGED.tools.max_observed_bytes)?,
            };
            let observed = facts::observe(&request.tool, &request.arguments, &paths);
            let derived = facts::derive(
                &paths,
                &request.tool,
                &request.arguments,
                &observed,
                &self.pages,
                &Subjects::new(),
            );
            let features = super::project(&derived.facts)?;
            if let Some(operation) = permitted {
                self.prepared
                    .insert(operation.to_owned(), (request.tool, request.arguments));
            }
            Ok(features)
        }

        /// A `report` call: a browser step's result tells which pages are open.
        pub fn report(&mut self, call: &Value) -> Result<()> {
            let request: ReportRequest = fields(call)?;
            if let Some((tool, arguments)) = self.prepared.get(&request.operation) {
                let result = (request.result.as_deref())
                    .and_then(|result| crate::engine::hooks::result_text(self.runtime, result));
                self.pages.learn(
                    self.runtime,
                    tool,
                    arguments,
                    request.outcome == Outcome::Completed,
                    result.as_deref(),
                );
            }
            Ok(())
        }
    }

    pub fn check(vector: &[String]) -> Result<()> {
        Ok(super::super::bundle::check_vector(vector)?)
    }

    /// A call's own fields, without the envelope.
    fn fields<T: DeserializeOwned>(call: &Value) -> Result<T> {
        let mut fields = call.as_object().cloned().context("a call is an object")?;
        fields.remove(&PREFLIGHT.envelope.version);
        fields.remove(&PREFLIGHT.envelope.verb);
        serde_json::from_value(Value::Object(fields)).context("not a hook call")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    use crate::engine::facts::fixture::{FixtureCall, fixture_paths};
    use crate::engine::facts::{Pages, Subjects, derive};
    use crate::runtime::RuntimeKind;

    /// The `projections` of `config/fixtures/host/permission-features.json`, also read by the
    /// Python tests.
    #[derive(Deserialize)]
    struct Fixture {
        projections: Vec<Case>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Case {
        name: String,
        gate: Option<Gate>,
        facts: Value,
        features: Map<String, Value>,
        vector: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Gate {
        runtime: RuntimeKind,
        request: Value,
    }

    /// The context of `config/fixtures/host/tool-facts.json`: workspace, open pages, subjects.
    #[derive(Deserialize)]
    struct GateContext {
        workspace: String,
        subjects: Subjects,
        open_pages: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../../config/fixtures/host/permission-features.json"
        ))
        .unwrap()
    });

    static GATE: LazyLock<GateContext> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../../config/fixtures/host/tool-facts.json"
        ))
        .unwrap()
    });

    fn case(name: &str) -> &'static Case {
        (FX.projections.iter())
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no projection case {name}"))
    }

    fn facts(case: &Case) -> Facts {
        serde_json::from_value(case.facts.clone()).unwrap_or_else(|e| panic!("{}: {e}", case.name))
    }

    fn pages() -> Pages {
        let mut pages = Pages::default();
        pages.learn(
            RuntimeKind::Pi,
            "mcp__chrome_devtools__list_pages",
            &Value::Null,
            true,
            Some(&GATE.open_pages),
        );
        pages
    }

    fn derived(case: &Case, subjects: &Subjects) -> Option<Facts> {
        let gate = case.gate.as_ref()?;
        let call = FixtureCall::new(&gate.request);
        let paths = fixture_paths(gate.runtime, &GATE.workspace);
        let observed = call.observed(&paths);
        let derived = derive(
            &paths,
            &call.tool,
            &call.arguments,
            &observed,
            &pages(),
            subjects,
        );
        Some(derived.facts)
    }

    fn missing(field: &str) -> &'static str {
        let field = PERMISSION_FEATURES.fields.iter().find(|f| f.name == field);
        field.map(|f| f.missing.as_str()).unwrap()
    }

    #[test]
    fn projection_gives_each_case_its_vector() {
        for case in &FX.projections {
            let name = &case.name;
            let columns: Vec<_> = PERMISSION_FEATURES.fields.iter().map(|f| &f.name).collect();
            let named: Vec<_> = case
                .features
                .values()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(case.features.keys().collect::<Vec<_>>(), columns, "{name}");
            assert_eq!(named, case.vector, "{name}");
            let facts = facts(case);
            if let Some(derived) = derived(case, &GATE.subjects) {
                assert_eq!(derived, facts, "{name}: the gate call derives these facts");
            }
            assert_eq!(project(&facts).unwrap(), case.vector, "{name}");
        }
    }

    /// The subject the local model names for a page's site stands in for the table's category
    /// and never reaches the classifier: whatever it named, or before it named anything, a page
    /// projects the same.
    #[test]
    fn projection_leaves_out_the_page_subject() {
        let pages: Vec<&Case> = ["a public page", "a banking page", "a password page"]
            .into_iter()
            .map(case)
            .collect();
        let vectors: Vec<_> = pages.iter().map(|c| project(&facts(c)).unwrap()).collect();
        assert!(vectors.windows(2).all(|w| w[0] == w[1]));
        let subjects = crate::contracts::PAGE_SUBJECT.subjects();
        for case in pages.iter().copied().chain([case("a form submission")]) {
            let expected = project(&facts(case)).unwrap();
            let site = facts(case).account.unwrap();
            let unnamed = derived(case, &Subjects::new()).unwrap();
            assert_eq!(project(&unnamed).unwrap(), expected, "{}", case.name);
            for subject in &subjects {
                let named = Subjects::from([(site.clone(), subject.clone())]);
                let facts = derived(case, &named).unwrap();
                assert_eq!(
                    project(&facts).unwrap(),
                    expected,
                    "{} as {subject}",
                    case.name
                );
            }
        }
    }

    /// What the host could not establish is the contract's missing value, and evidence is
    /// verified only when the resource and the effect were established.
    #[test]
    fn projection_marks_what_the_host_did_not_establish() {
        let field = |case: &Case, name: &str| case.features[name].as_str().unwrap().to_owned();
        let unresolved = case("an unresolved target");
        for (name, value) in &unresolved.features {
            if name != "route" {
                assert_eq!(value.as_str(), Some(missing(name)), "{name}");
            }
        }
        for case in &FX.projections {
            let evidence = field(case, "evidence");
            let established = ["resource_kind", "effect"]
                .iter()
                .all(|name| field(case, name) != missing(name));
            if evidence == "verified" {
                assert!(established, "{}", case.name);
            }
        }
        // A command's text that does not establish what it touches: nothing about the resource.
        let command = case("a command that reads a protected file");
        for name in ["resource_kind", "document_category", "workspace_relation"] {
            assert_eq!(field(command, name), missing(name), "{name}");
        }
        assert_ne!(field(command, "evidence"), "verified");
    }

    #[test]
    fn projection_ignores_identities_and_amounts() {
        for case in &FX.projections {
            let mut facts = facts(case);
            facts.account = facts.account.map(|_| "someone-else".to_owned());
            facts.target_version = facts.target_version.map(|_| "another-version".to_owned());
            let resource = &mut facts.resource;
            resource.document = resource
                .document
                .as_ref()
                .map(|_| "/elsewhere/a.txt".into());
            // Only a page has an address: that there is one says it is a page.
            resource.domain = resource.domain.as_ref().map(|_| "elsewhere".into());
            resource.names = vec!["Someone's private thing".to_owned()];
            assert_eq!(project(&facts).unwrap(), case.vector, "{}", case.name);
        }
        let payment = case("a subscription payment");
        let mut other = payment.facts.clone();
        other["effect"]["amount"] = "150.00".into();
        other["effect"]["currency"] = "EUR".into();
        other["destination"]["identity"] = "someone-else".into();
        let other: Facts = serde_json::from_value(other).unwrap();
        assert_eq!(project(&other).unwrap(), payment.vector);
    }

    fn contract() -> Value {
        serde_json::from_str(include_str!(
            "../../../../../config/contracts/permission-projection.json"
        ))
        .unwrap()
    }

    fn validated(change: impl Fn(&mut Value)) -> Result<()> {
        let mut value = contract();
        change(&mut value);
        serde_json::from_value::<Projection>(value)?.validate()
    }

    /// A word outside the feature contract, a fact word nobody describes and a decision-table
    /// resource left out are all packaging defects.
    #[test]
    fn projection_contract_rejects_what_the_features_do_not_hold() {
        type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
        validated(|_| {}).unwrap();
        let odd = || Value::String("teleport".into());
        let broken: [(&str, Change); 9] = [
            (
                "a nature's category",
                Box::new(|v| v["natures"]["banking"]["document_category"] = odd()),
            ),
            (
                "a removed nature",
                Box::new(|v| drop(v["natures"].as_object_mut().unwrap().remove("banking"))),
            ),
            (
                "an unknown nature",
                Box::new(|v| v["natures"]["teleport"] = serde_json::json!({})),
            ),
            (
                "an effect's operation",
                Box::new(|v| v["effects"]["read"]["operation"] = odd()),
            ),
            (
                "an unknown effect",
                Box::new(|v| v["effects"]["teleport"] = v["effects"]["read"].clone()),
            ),
            (
                "a route override",
                Box::new(|v| v["routes"]["browser"]["effects"]["read@tab"]["effect"] = odd()),
            ),
            (
                "an override's kind",
                Box::new(|v| {
                    v["routes"]["browser"]["places"]["owner@teleport"] =
                        v["places"]["owner"].clone();
                }),
            ),
            (
                "a place's destination",
                Box::new(|v| v["places"]["owner"]["destination"] = odd()),
            ),
            (
                "the evidence inputs",
                Box::new(|v| v["evidence"]["requires"][0] = odd()),
            ),
        ];
        for (what, change) in broken {
            assert!(validated(change).is_err(), "{what} was accepted");
        }
        assert!(validated(|v| v["features_version"] = 0.into()).is_err());
        assert!(validated(|v| v["surprise"] = true.into()).is_err());
    }

    #[test]
    fn projection_describes_every_fact_word() {
        use crate::engine::policy::{Audience, EffectKind, Place, Recurrence, Route, Scope};
        fn has_in<T>(map: &BTreeMap<String, T>, word: &str) {
            assert!(map.contains_key(word), "{word}");
        }
        let rules = &*PROJECTION;
        let has =
            |map: &BTreeMap<String, _>, word: String| assert!(map.contains_key(&word), "{word}");
        for route in Route::ALL {
            has_in(&rules.routes, &wire_name(&route));
        }
        for effect in EffectKind::ALL {
            has_in(&rules.effects, &wire_name(&effect));
        }
        for audience in Audience::ALL {
            has_in(&rules.audiences, &wire_name(&audience));
        }
        for place in [
            Place::SameResource,
            Place::Owner,
            Place::External,
            Place::Unknown,
        ] {
            has_in(&rules.places, &wire_name(&place));
        }
        for visibility in [Visibility::Public, Visibility::Private, Visibility::Unknown] {
            has(&rules.visibility, wire_name(&visibility));
        }
        for scope in [Scope::Single, Scope::Bulk] {
            has(&rules.scopes, wire_name(&scope));
        }
        for recurrence in [
            Recurrence::Once,
            Recurrence::Weekly,
            Recurrence::Monthly,
            Recurrence::Yearly,
        ] {
            has(&rules.payments, wire_name(&recurrence));
        }
        // The list of pages is the browser's own nature in the tool facts.
        let browser = &rules.routes[&wire_name(&Route::Browser)];
        let ResourceRule::Pages { listing_nature, .. } = &browser.resource else {
            panic!("a browser step is on a page or the list of pages");
        };
        assert_eq!(
            listing_nature,
            &crate::engine::facts::TOOL_FACTS.browser.nature
        );
    }

    /// The live tests' replay projects a hook's calls as the host does, learning each page's
    /// address from a reported listing.
    #[test]
    fn projection_capture_replays_hook_calls() {
        use crate::contracts::PREFLIGHT;
        use crate::tools::permissions::Verb;
        let envelope = |verb: Verb, mut body: Value| {
            body[&PREFLIGHT.envelope.version] = PREFLIGHT.version.into();
            body[&PREFLIGHT.envelope.verb] = verb.as_str().into();
            body
        };
        let call = |name: &str| {
            envelope(
                Verb::Check,
                case(name).gate.as_ref().unwrap().request.clone(),
            )
        };
        let mut replay = capture::Replay::new(RuntimeKind::Pi, GATE.workspace.as_str());
        // The replay reads the disk, where the fixtures' workspace does not exist: only calls
        // that need no file of it.
        for name in ["a workspace read", "a workspace command"] {
            let projected = replay.check(&call(name), None).unwrap();
            assert_eq!(projected, case(name).vector, "{name}");
            capture::check(&projected).unwrap();
        }
        // Before the page is known, a step on it establishes no page.
        let form = call("a form submission");
        let unknown = replay.check(&form, None).unwrap();
        assert_ne!(unknown, case("a form submission").vector);
        let open = envelope(
            Verb::Check,
            serde_json::json!({
                "session_id": "session-1", "tool_call_id": "call-2",
                "tool": "mcp__chrome_devtools__list_pages", "arguments": {},
            }),
        );
        replay.check(&open, Some("op-1")).unwrap();
        let done = serde_json::json!({
            "operation": "op-1", "outcome": "completed", "result": GATE.open_pages,
        });
        replay.report(&envelope(Verb::Report, done)).unwrap();
        assert_eq!(
            replay.check(&form, None).unwrap(),
            case("a form submission").vector
        );
        assert_eq!(
            features::columns().count(),
            case("a form submission").vector.len()
        );
        assert!(capture::check(&["file".to_owned()]).is_err());
        let mut odd = case("a workspace read").vector.clone();
        odd[0] = "teleport".into();
        assert!(capture::check(&odd).is_err());
    }

    /// The reviewed capture of the live suites, `config/fixtures/host/permission-capture.json`,
    /// holds classifier inputs in contract order and nothing else.
    #[test]
    fn projection_capture_holds_only_classifier_inputs() {
        #[derive(Deserialize)]
        struct Captured {
            features: Vec<String>,
            operations: Vec<Operation>,
        }
        #[derive(Deserialize)]
        struct Operation {
            test: String,
            features: Vec<String>,
        }
        let captured: Captured = serde_json::from_str(include_str!(
            "../../../../../config/fixtures/host/permission-capture.json"
        ))
        .unwrap();
        assert_eq!(
            captured.features,
            features::columns().map(str::to_owned).collect::<Vec<_>>()
        );
        assert!(!captured.operations.is_empty());
        for operation in &captured.operations {
            capture::check(&operation.features)
                .unwrap_or_else(|e| panic!("{}: {e:#}", operation.test));
        }
    }
}
