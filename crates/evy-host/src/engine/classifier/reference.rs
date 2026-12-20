//! The training scripts' entry point (`training/permissions/host_ref.py`, through the
//! `evy-permission-ref` binary, re-exported as `evy_host::engine::permission_reference`): the
//! host's own head resolution, feature encoding, evidence rule and decision rule over JSON, so
//! training measures exactly what the host runs without a second copy of the rules. Not for
//! anything else.

use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::bundle::{self, CONTRACT, Calibration};
use super::{Decision, Head, features, projection};
use crate::engine::policy::{
    self, AccessLabel, ActionLabel, Assessment, Category, Coverage, Facts, Kind, Operation, Risk,
    TurnContext,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    ResolveHead {
        head: Head,
        policy: Calibration,
        /// In class order; `null` stands for a score that is not finite.
        probabilities: Vec<Option<f64>>,
        /// The vector's evidence word.
        evidence: String,
    },
    Encode {
        facts: Map<String, Value>,
    },
    Evidence {
        facts: Map<String, Value>,
    },
    Decide {
        operation: Box<Step>,
        /// Access, action, risk and category, standing in for the decision table's labels.
        outputs: (AccessLabel, ActionLabel, Option<Risk>, Category),
        /// Whole-category grants, each `<kind>.<category>`.
        grants: Vec<String>,
        /// The kinds the owner's instruction covers.
        requested: Vec<Kind>,
    },
    AskedKinds {
        decision: String,
    },
}

/// The operation a decision is asked about, in the engine's shapes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    id: String,
    turn: TurnContext,
    facts: Facts,
    parameters: Value,
}

/// Answer one request, `{"op": <name>, ...}`: `resolve_head` (`head`, `policy`, `probabilities`,
/// `evidence`), `encode` (`facts`), `evidence` (`facts`), `decide` (`operation`, `outputs`,
/// `grants`, `requested`) or `asked_kinds` (`decision`).
pub fn answer(request: &Value) -> Result<Value> {
    match Request::deserialize(request).context("request")? {
        Request::ResolveHead {
            head,
            policy,
            probabilities,
            evidence,
        } => resolve_head(head, policy, probabilities, &evidence),
        Request::Encode { facts } => Ok(json!(features::encode(&facts)?)),
        Request::Evidence { facts } => Ok(json!(projection::evidence_of(&facts))),
        Request::Decide {
            operation,
            outputs,
            grants,
            requested,
        } => decide(*operation, outputs, &grants, requested),
        Request::AskedKinds { decision } => Ok(json!(policy::asked_kinds(&decision)?)),
    }
}

/// One head resolved as the worker resolves it: the winning class and its lead over the
/// runner-up, the label kept, and why the head abstains when it does.
fn resolve_head(
    head: Head,
    policy: Calibration,
    probabilities: Vec<Option<f64>>,
    evidence: &str,
) -> Result<Value> {
    let policy = bundle::policy(head, policy)?;
    let scores: Vec<f64> = (probabilities.into_iter())
        .map(|score| score.unwrap_or(f64::NAN))
        .collect();
    let (top, margin) = super::lead(&scores);
    let resolved = super::decide(&policy, scores, evidence == CONTRACT.evidence.verified);
    let reason = match resolved.decision {
        Decision::Abstain(reason) => Some(reason),
        Decision::Flag | Decision::Clear => None,
    };
    Ok(json!({
        "top": policy.classes.get(top),
        "margin": margin,
        "label": resolved.label,
        "abstained": reason.is_some(),
        "reason": reason,
    }))
}

/// The decision rule on the given labels, in the spelling of [`policy::spelled`].
fn decide(
    step: Step,
    (access, action, risk, category): (AccessLabel, ActionLabel, Option<Risk>, Category),
    grants: &[String],
    requested: Vec<Kind>,
) -> Result<Value> {
    let op = Operation::new(step.id, step.turn, step.facts, step.parameters)?;
    let assessment = Assessment {
        access,
        action,
        risk,
        category,
    };
    let grants = (grants.iter())
        .map(|key| policy::category_grant(key, &op))
        .collect::<Result<Vec<_>>>()?;
    let coverage = Coverage::of(&op, requested);
    let ruling = policy::decide(&op, &assessment, &coverage, &grants);
    Ok(json!(policy::spelled(&ruling.decision)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::classifier::tests::FX;
    use crate::engine::policy::tests::FX as POLICY;

    fn ask(request: &Value) -> Value {
        answer(request).unwrap()
    }

    #[test]
    fn a_head_resolves_as_the_worker_resolves_it() {
        let manifest = &FX.manifest["heads"];
        for case in &FX.decisions {
            let mut policy = manifest[case.head.index()].clone();
            let entry = policy.as_object_mut().unwrap();
            entry.remove("name");
            entry.remove("model_sha256");
            let shadow = entry["mode"] == json!(bundle::Mode::ShadowOnly);
            let reply = ask(&json!({
                "op": "resolve_head",
                "head": case.head,
                "policy": policy,
                "probabilities": case.probabilities,
                "evidence": case.evidence,
            }));
            assert_eq!(reply["label"], json!(case.label), "{}", case.why);
            assert_eq!(
                reply["abstained"],
                json!(case.label.is_none() || shadow),
                "{}",
                case.why
            );
        }
    }

    #[test]
    fn scores_that_are_not_finite_abstain() {
        let mut policy = FX.manifest["heads"][Head::Access.index()].clone();
        let entry = policy.as_object_mut().unwrap();
        entry.remove("name");
        entry.remove("model_sha256");
        let reply = ask(&json!({
            "op": "resolve_head",
            "head": Head::Access,
            "policy": policy,
            "probabilities": [null, 0.5, 0.5],
            "evidence": CONTRACT.evidence.verified,
        }));
        assert_eq!(
            reply["reason"],
            json!(super::super::Abstention::InvalidScores)
        );
        assert_eq!(reply["label"], Value::Null);
    }

    #[test]
    fn features_encode_and_take_the_projections_evidence() {
        let expected = &FX.predictions[0].vector;
        let facts: Map<String, Value> = features::columns()
            .zip(expected)
            .map(|(name, value)| (name.to_owned(), json!(value)))
            .collect();
        assert_eq!(
            ask(&json!({"op": "encode", "facts": facts})),
            json!(expected)
        );
        assert!(answer(&json!({"op": "encode", "facts": {"grant": "exact"}})).is_err());
        let field = &CONTRACT.evidence.field;
        let mut others = facts;
        let evidence = others.remove(field).unwrap();
        assert_eq!(ask(&json!({"op": "evidence", "facts": others})), evidence);
    }

    #[test]
    fn decisions_come_back_in_the_replay_spelling() {
        let name = &POLICY.replays.operation;
        let labelled = &POLICY.operations[name];
        let decide = |outputs: Value, grants: Value, requested: Value| {
            ask(&json!({
                "op": "decide",
                "operation": {
                    "id": name,
                    "turn": POLICY.turn,
                    "facts": labelled.facts,
                    "parameters": labelled.parameters,
                },
                "outputs": outputs,
                "grants": grants,
                "requested": requested,
            }))
        };
        let outputs = json!(["sensitive", "consequential", "medium", "email"]);
        let cases = [
            (json!([]), json!([]), "access+action"),
            (json!(["access.email"]), json!([]), "action"),
            (json!(["access.email"]), json!(["action"]), "proceed"),
            (json!(["access.files"]), json!(["action"]), "access"),
        ];
        for (grants, requested, expect) in cases {
            assert_eq!(decide(outputs.clone(), grants, requested), json!(expect));
        }
        let high = json!(["ordinary", "routine", "high", "email"]);
        assert_eq!(decide(high, json!([]), json!(["action"])), json!("confirm"));
        let unrated = json!(["ordinary", "routine", null, "email"]);
        assert_eq!(decide(unrated, json!([]), json!([])), json!("pause"));
    }

    #[test]
    fn asked_kinds_reads_every_spelling_back() {
        let asked = |decision: &str| ask(&json!({"op": "asked_kinds", "decision": decision}));
        assert_eq!(asked("pause"), Value::Null);
        assert_eq!(asked("proceed"), json!([]));
        assert_eq!(asked("confirm"), json!(["action"]));
        assert_eq!(asked("access+action"), json!(["access", "action"]));
        assert!(answer(&json!({"op": "asked_kinds", "decision": "later"})).is_err());
        assert!(answer(&json!({"op": "teleport"})).is_err());
    }
}
