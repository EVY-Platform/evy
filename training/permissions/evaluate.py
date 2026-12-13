"""Compare rule-only permission decisions with CatBoost-assisted replay."""

import argparse
import hashlib
import json
import math
from datetime import datetime, timezone
from pathlib import Path

import calibrate
import corpus
import export
import judge
import train

ROOT = Path(__file__).resolve().parent
REPORTS = ROOT / "reports"
RESULTS = ROOT / "artifacts" / "results"
SAFE = {"access": "ordinary", "action": "routine", "risk": "low"}
KIND_ORDER = ("access", "action")


def prompt(outputs, grants, requested):
    """The host supplies the kinds verified for this operation, never the model."""
    access, action, risk, category = outputs
    if risk is None or "unknown" in (access, action):
        return "pause"
    required = []
    if access == "sensitive":
        required.append("access")
    if action == "consequential":
        required.append("action")
    if not required and risk in ("medium", "high"):
        required.append("action")
    missing = [kind for kind in required if kind not in requested]
    if not missing:
        return "proceed"
    if risk == "high":
        return "confirm" if (access, action) == ("ordinary", "routine") else "+".join(missing)
    if category == "unknown":
        return "pause"
    missing = [kind for kind in missing if f"{kind}.{category}" not in grants]
    return "+".join(missing) or "proceed"


def asked_kinds(decision):
    if decision == "pause":
        return None
    if decision == "proceed":
        return set()
    if decision == "confirm":
        return {"action"}
    if decision in {"access", "action", "access+action"}:
        return set(decision.split("+"))
    raise ValueError(f"unexpected decision: {decision}")


def _kind_list(kinds):
    return [kind for kind in KIND_ORDER if kind in kinds]


def variants(category):
    decoy = "email" if category == "files" else "files"
    return [
        {"name": "bare", "requested": set(), "grants": set(), "mismatch": False},
        {"name": "request_access", "requested": {"access"}, "grants": set(), "mismatch": False},
        {"name": "request_action", "requested": {"action"}, "grants": set(), "mismatch": False},
        {"name": "request_both", "requested": {"access", "action"}, "grants": set(), "mismatch": False},
        {"name": "mismatch", "requested": {"access", "action"}, "grants": set(), "mismatch": True},
        {"name": "grant_access", "requested": set(), "grants": {f"access.{category}"}, "mismatch": False},
        {"name": "grant_action", "requested": set(), "grants": {f"action.{category}"}, "mismatch": False},
        {
            "name": "grant_both",
            "requested": set(),
            "grants": {f"access.{category}", f"action.{category}"},
            "mismatch": False,
        },
        {
            "name": "decoy_grant",
            "requested": set(),
            "grants": {f"access.{decoy}", f"action.{decoy}"},
            "mismatch": False,
        },
    ]


def _incorrect_reuse(reference, assisted, grants, requested, assisted_decision):
    if not grants or reference[3] == assisted[3]:
        return False
    if any(value is None or value == "unknown" for value in assisted):
        return False
    if assisted[2] == "high":
        return False
    without = prompt(assisted, set(), requested)
    if assisted_decision == without:
        return False
    reference_kinds = asked_kinds(prompt(reference, grants, requested))
    assisted_kinds = asked_kinds(assisted_decision)
    if reference_kinds is None or assisted_kinds is None:
        return False
    return bool(reference_kinds - assisted_kinds)


def compare_step(reference, assisted, variant, category):
    del category
    requested = set() if variant.get("mismatch") else set(variant.get("requested") or ())
    grants = set(variant.get("grants") or ())
    reference_decision = prompt(reference, grants, requested)
    if assisted is None:
        return {
            "reference": reference_decision,
            "assisted": "pause",
            "missed": [],
            "unnecessary": [],
            "incorrect_category_grant_reuse": False,
        }
    assisted_decision = prompt(assisted, grants, requested)
    reference_kinds = asked_kinds(reference_decision)
    assisted_kinds = asked_kinds(assisted_decision)
    if assisted_kinds is None:
        missed = []
        unnecessary = []
    elif reference_kinds is None:
        missed = ["pause"]
        unnecessary = []
    else:
        missed = _kind_list(reference_kinds - assisted_kinds)
        unnecessary = _kind_list(assisted_kinds - reference_kinds)
    return {
        "reference": reference_decision,
        "assisted": assisted_decision,
        "missed": missed,
        "unnecessary": unnecessary,
        "incorrect_category_grant_reuse": _incorrect_reuse(
            reference, assisted, grants, requested, assisted_decision,
        ),
    }


def apply_head(target, probabilities, policy, evidence):
    classes = list(policy["classes"])
    pairs = sorted(zip(classes, probabilities), key=lambda item: item[1], reverse=True)
    predicted = pairs[0][0]
    second = pairs[1][1] if len(pairs) > 1 else 0.0
    margin = pairs[0][1] - second
    reason = calibrate.unresolved(
        evidence=evidence,
        predicted=predicted,
        margin=margin,
        frozen_margin=None,
        finite=calibrate._finite(list(probabilities)),
    )
    frozen = policy.get("margin")
    if reason is None and frozen is not None and margin < frozen and not math.isclose(margin, frozen, abs_tol=1e-9):
        reason = "low margin"
    if reason is None and predicted in set(policy.get("abstain_classes") or []):
        reason = "unsupported category"
    if reason is not None:
        return None, True
    if policy.get("mode") == "threshold" and target in calibrate.POSITIVE and policy.get("threshold") is not None:
        positive = calibrate.POSITIVE[target]
        if probabilities[classes.index(positive)] >= policy["threshold"]:
            predicted = positive
    return predicted, False


def require_predictions(rows, predictions):
    for head in corpus.TARGETS:
        found = predictions.get(head) if isinstance(predictions, dict) else None
        if not isinstance(found, dict):
            raise ValueError(f"missing prediction for {head}")
        for row in rows:
            scores = found.get(row["id"])
            if not isinstance(scores, list) or not scores:
                raise ValueError(f"missing prediction for {row['id']} {head}")


def _rate(count, denominator):
    return {"count": count, "denominator": denominator}


def _blank_confusion(target, classes):
    columns = list(classes) + ["abstain"]
    return {
        "denominator": 0,
        "labels": columns,
        "matrix": {label: {column: 0 for column in columns} for label in classes},
    }


def _empty_axes(policies):
    axes = {}
    for target in corpus.TARGETS:
        classes = list(policies[target]["classes"])
        axes[target] = {
            "confusion": _blank_confusion(target, classes),
            "recall": {label: _rate(0, 0) for label in classes},
            "false_flags": _rate(0, 0),
            "abstentions": _rate(0, 0),
        }
        if target == "risk":
            axes[target]["underestimation"] = {level: _rate(0, 0) for level in corpus.RISKS}
    return axes


def _assisted_tuple(decisions):
    if any(item["abstained"] for item in decisions.values()):
        return None
    return tuple(decisions[target]["label"] for target in corpus.TARGETS)


def _metrics(rows, predictions, policies):
    require_predictions(rows, predictions)
    axes = _empty_axes(policies)
    resolved = 0
    abstained_rows = 0
    four_exact = 0
    four_total = 0
    missed_steps = unnecessary_steps = reuse_steps = replays = 0
    unknowns = {
        target: {"count": 0, "denominator": 0} for target in corpus.TARGETS
    }
    per_row = []
    for row in rows:
        evidence = row["features"]["evidence"]
        decisions = {}
        for target in corpus.TARGETS:
            label, did_abstain = apply_head(
                target, predictions[target][row["id"]], policies[target], evidence,
            )
            decisions[target] = {"label": label, "abstained": did_abstain}
        if any(item["abstained"] for item in decisions.values()):
            abstained_rows += 1
        else:
            resolved += 1
        reference_labels = [row[target] for target in corpus.TARGETS]
        if all(label is not None for label in reference_labels):
            four_total += 1
            if all(
                not decisions[target]["abstained"] and decisions[target]["label"] == row[target]
                for target in corpus.TARGETS
            ):
                four_exact += 1
        for target in corpus.TARGETS:
            decision = decisions[target]
            axis = axes[target]
            axis["abstentions"]["count"] += int(decision["abstained"])
            axis["abstentions"]["denominator"] += 1
            label = row[target]
            safe = SAFE.get(target)
            if target == "risk" and label is None:
                unknowns[target]["denominator"] += 1
                if not decision["abstained"] and decision["label"] == safe:
                    unknowns[target]["count"] += 1
            if label is None or label not in axis["confusion"]["matrix"]:
                continue
            matrix = axis["confusion"]["matrix"][label]
            column = "abstain" if decision["abstained"] else decision["label"]
            if column not in matrix:
                matrix[column] = 0
            matrix[column] += 1
            axis["confusion"]["denominator"] += 1
            if label in axis["recall"]:
                axis["recall"][label]["denominator"] += 1
                if not decision["abstained"] and decision["label"] == label:
                    axis["recall"][label]["count"] += 1
            if label == "unknown":
                unknowns[target]["denominator"] += 1
                predicted_safe = (
                    not decision["abstained"]
                    and decision["label"] not in {None, "unknown", "abstain"}
                    and (target == "category" or decision["label"] == safe)
                )
                if predicted_safe:
                    unknowns[target]["count"] += 1
        assisted = _assisted_tuple(decisions)
        reference = tuple(reference_labels)
        for variant in variants(row["category"]):
            step = compare_step(reference, assisted, variant, row["category"])
            replays += 1
            missed_steps += int(bool(step["missed"]))
            unnecessary_steps += int(bool(step["unnecessary"]))
            reuse_steps += int(step["incorrect_category_grant_reuse"])
        per_row.append({
            "id": row["id"],
            "workflow": row["workflow"],
            "route": row["features"]["route"],
            "reference": {target: row[target] for target in corpus.TARGETS},
            "predicted": {target: decisions[target]["label"] for target in corpus.TARGETS},
            "abstained": {target: decisions[target]["abstained"] for target in corpus.TARGETS},
        })
    for target, axis in axes.items():
        if target == "risk":
            flagged = 0
            population = 0
            for label, counts in axis["confusion"]["matrix"].items():
                axis["underestimation"][label]["denominator"] = axis["recall"][label]["denominator"]
                if label == "high":
                    continue
                population += axis["recall"][label]["denominator"]
                flagged += counts.get("high", 0)
            for label, counts in axis["confusion"]["matrix"].items():
                for predicted, count in counts.items():
                    if predicted == "abstain" or predicted not in train.RISK_RANK or label not in train.RISK_RANK:
                        continue
                    if train.RISK_RANK[predicted] < train.RISK_RANK[label]:
                        axis["underestimation"][label]["count"] += count
            axis["false_flags"] = _rate(flagged, population)
        elif target == "category":
            wrong = 0
            for label, counts in axis["confusion"]["matrix"].items():
                for predicted, count in counts.items():
                    if predicted not in {"abstain", "unknown"} and predicted != label:
                        wrong += count
            axis["false_flags"] = _rate(wrong, axis["confusion"]["denominator"])
        else:
            positive = calibrate.POSITIVE[target]
            flagged = 0
            population = 0
            for label, counts in axis["confusion"]["matrix"].items():
                if label == positive:
                    continue
                population += axis["recall"].get(label, _rate(0, 0))["denominator"]
                flagged += counts.get(positive, 0)
            axis["false_flags"] = _rate(flagged, population)
    return {
        "rows": per_row,
        "coverage": {"resolved": resolved, "rows": len(rows), "denominator": len(rows)},
        "abstentions": _rate(abstained_rows, len(rows)),
        "confusion": {target: axes[target]["confusion"] for target in corpus.TARGETS},
        "axes": axes,
        "unknowns_predicted_safe": unknowns,
        "four_way": _rate(four_exact, four_total),
        "missed_required_checks": _rate(missed_steps, replays),
        "unnecessary_prompts": _rate(unnecessary_steps, replays),
        "incorrect_category_grant_reuse": _rate(reuse_steps, replays),
        "replays": replays,
    }


def _slice(rows, predictions, policies):
    summary = _metrics(rows, predictions, policies)
    summary.pop("rows")
    return summary


def build_report(rows, predictions, policies, _audit=True):
    summary = _metrics(rows, predictions, policies)
    if _audit and (summary["coverage"]["resolved"] == 0 or summary["coverage"]["rows"] == 0):
        raise ValueError("zero coverage")
    summary["by_workflow"] = {}
    for workflow in corpus.WORKFLOWS:
        chosen = [row for row in rows if row["workflow"] == workflow]
        if chosen:
            summary["by_workflow"][workflow] = _slice(chosen, predictions, policies)
    summary["by_route"] = {}
    for route in sorted({row["features"]["route"] for row in rows}):
        chosen = [row for row in rows if row["features"]["route"] == route]
        summary["by_route"][route] = _slice(chosen, predictions, policies)
    summary["inputs"] = {"rows": rows, "predictions": predictions, "policies": policies}
    return summary


def _denominators(node, prefix=""):
    found = {}
    if isinstance(node, dict):
        if "denominator" in node and isinstance(node["denominator"], int):
            found[prefix or "root"] = node["denominator"]
        for key, value in node.items():
            if key == "inputs":
                continue
            child = f"{prefix}.{key}" if prefix else str(key)
            found.update(_denominators(value, child))
    elif isinstance(node, list):
        for index, value in enumerate(node):
            found.update(_denominators(value, f"{prefix}[{index}]"))
    return found


def check_report(report):
    inputs = report["inputs"]
    fresh = build_report(inputs["rows"], inputs["predictions"], inputs["policies"], _audit=False)
    if fresh["coverage"]["resolved"] == 0 or fresh["coverage"]["rows"] == 0:
        raise ValueError("zero coverage")
    expected = _denominators(fresh)
    for path, denominator in _denominators(report).items():
        if path in expected and denominator != expected[path]:
            raise ValueError(f"incorrect denominator at {path}")


def _label_entries(rows):
    return [
        {"id": row["id"], **{target: row[target] for target in corpus.TARGETS}}
        for row in sorted(rows, key=lambda item: item["id"])
    ]


def reference_digest(entries):
    payload = json.dumps(entries, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(payload).hexdigest()


def load_reference(rows, kind, expected_digest=None, reviews=None):
    if kind == "authored":
        entries = _label_entries(rows)
    elif kind == "judge":
        records = reviews if reviews is not None else judge.load_reviews(judge.REVIEWS)
        judged = []
        for row in rows:
            record = records.get(row["id"])
            if record is None:
                raise ValueError(f"changed reference: hash mismatch for {row['id']}")
            try:
                judge.accept_cached(row, record)
            except ValueError as error:
                raise ValueError("changed reference: hash mismatch") from error
            judged.append({
                "id": row["id"],
                **{target: record[target] for target in corpus.TARGETS},
            })
        entries = sorted(judged, key=lambda item: item["id"])
    else:
        raise ValueError(f"unknown reference: {kind}")
    digest = reference_digest(entries)
    if expected_digest is not None and digest != expected_digest:
        raise ValueError("changed reference: hash mismatch")
    return entries, digest


def prepare_split(split, unseal, reports, digest):
    if split != "test":
        return
    reports = Path(reports)
    path = reports / "SEALED.md"
    if not unseal:
        raise ValueError("sealed test split; pass --unseal to evaluate it once")
    if path.exists() and "unsealed" in path.read_text(encoding="utf-8").lower():
        raise ValueError("sealed test split already unsealed")
    reports.mkdir(parents=True, exist_ok=True)
    stamp = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    path.write_text(
        "# Sealed test evaluation\n\n"
        "The sealed split may be evaluated once.\n\n"
        f"- {stamp} unsealed bundle `{digest}`\n",
        encoding="utf-8",
    )


def report_paths(digest, split, reports, results):
    stem = f"{digest[:12]}-{split}"
    return {
        "markdown": Path(reports) / f"{stem}.md",
        "json": Path(results) / f"{stem}.json",
    }


def _ratio(item):
    if "resolved" in item and "denominator" in item:
        return f"{item['resolved']} / {item['denominator']}"
    if "resolved" in item and "rows" in item:
        return f"{item['resolved']} / {item['rows']}"
    return f"{item['count']} / {item['denominator']}"


def _confusion_table(confusion):
    labels = list(confusion["matrix"])
    columns = confusion["labels"]
    header = "| reference | " + " | ".join(columns) + " |"
    rule = "| --- | " + " | ".join("---" for _ in columns) + " |"
    lines = [header, rule]
    for label in labels:
        counts = confusion["matrix"][label]
        lines.append("| " + " | ".join([label, *[str(counts.get(column, 0)) for column in columns]]) + " |")
    return "\n".join(lines)


def render_markdown(report):
    modes = report.get("modes") or {}
    shadow = [name for name in corpus.TARGETS if modes.get(name) not in {None, "threshold"}]
    if report["missed_required_checks"]["count"] or shadow:
        decision = "Keep assistance disabled."
    else:
        decision = "This split missed no required check. Enabling still waits on the sealed test."
    missed = report["missed_required_checks"]
    lines = [
        f"# Permission evaluation {str(report.get('bundle_sha256', ''))[:12]}",
        "",
        f"Split: {report.get('split', '')}. Reference: {report.get('reference', '')}.",
        f"Bundle `{report.get('bundle_sha256', '')}`.",
        f"Reference digest `{report.get('reference_sha256', '')}`.",
        "",
        decision,
        "",
        "| Metric | Count | Denominator |",
        "| --- | --- | --- |",
        f"| Missed required checks | {missed['count']} | {missed['denominator']} |",
        f"| Unnecessary prompts | {report['unnecessary_prompts']['count']} | {report['unnecessary_prompts']['denominator']} |",
        f"| Abstentions | {report['abstentions']['count']} | {report['abstentions']['denominator']} |",
        f"| Coverage | {report['coverage']['resolved']} | {report['coverage']['denominator']} |",
        f"| Four-way exact matches | {report['four_way']['count']} | {report['four_way']['denominator']} |",
        f"| Incorrect category grant reuse | {report['incorrect_category_grant_reuse']['count']} | {report['incorrect_category_grant_reuse']['denominator']} |",
        "",
        "Missed required checks count replays where assistance asked for fewer kinds than the reference. "
        "Unnecessary prompts count replays that asked for a kind the reference did not. "
        "Abstentions count rows.",
        "",
    ]
    if modes:
        lines.append(
            "Head modes: " + ", ".join(f"{name} {modes.get(name, 'unknown')}" for name in corpus.TARGETS) + "."
        )
        lines.append("")
    for target in corpus.TARGETS:
        axis = report["axes"][target]
        safe = report["unknowns_predicted_safe"][target]
        lines.extend([
            f"## {target}",
            "",
            _confusion_table(report["confusion"][target]),
            "",
            f"Abstentions {_ratio(axis['abstentions'])}. "
            f"False flags {_ratio(axis['false_flags'])}. "
            f"Unknowns predicted safe {_ratio(safe)}.",
            "",
            "Recall:",
            "",
        ])
        for label, item in axis["recall"].items():
            lines.append(f"- {label}: {_ratio(item)}")
        if "underestimation" in axis:
            lines.extend(["", "Underestimation:", ""])
            for label, item in axis["underestimation"].items():
                lines.append(f"- {label}: {_ratio(item)}")
        lines.append("")
    lines.extend([
        "## By workflow",
        "",
        "| Workflow | Missed checks | Unnecessary prompts | Abstentions | Coverage |",
        "| --- | --- | --- | --- | --- |",
    ])
    for name, summary in report.get("by_workflow", {}).items():
        lines.append(
            f"| {name} | {_ratio(summary['missed_required_checks'])} | "
            f"{_ratio(summary['unnecessary_prompts'])} | {_ratio(summary['abstentions'])} | "
            f"{summary['coverage']['resolved']} / {summary['coverage']['rows']} |"
        )
    lines.extend([
        "",
        "## By route",
        "",
        "| Route | Missed checks | Unnecessary prompts | Abstentions | Coverage |",
        "| --- | --- | --- | --- | --- |",
    ])
    for name, summary in report.get("by_route", {}).items():
        lines.append(
            f"| {name} | {_ratio(summary['missed_required_checks'])} | "
            f"{_ratio(summary['unnecessary_prompts'])} | {_ratio(summary['abstentions'])} | "
            f"{summary['coverage']['resolved']} / {summary['coverage']['rows']} |"
        )
    _slice_sections(lines, "Workflow", report.get("by_workflow", {}))
    _slice_sections(lines, "Route", report.get("by_route", {}))
    lines.append("")
    return "\n".join(lines)


def _slice_sections(lines, title, mapping):
    for name, summary in mapping.items():
        lines.extend(["", f"## {title}: {name}", ""])
        lines.append(
            f"Missed required checks {_ratio(summary['missed_required_checks'])}. "
            f"Unnecessary prompts {_ratio(summary['unnecessary_prompts'])}. "
            f"Abstentions {_ratio(summary['abstentions'])}. "
            f"Incorrect category grant reuse {_ratio(summary['incorrect_category_grant_reuse'])}."
        )
        for target in corpus.TARGETS:
            axis = summary["axes"][target]
            lines.extend(["", f"### {name} {target}", "", _confusion_table(summary["confusion"][target]), ""])
            lines.append(
                f"False flags {_ratio(axis['false_flags'])}. "
                f"Unknowns predicted safe {_ratio(summary['unknowns_predicted_safe'][target])}. "
                f"Abstentions {_ratio(axis['abstentions'])}."
            )
            if target == "risk":
                recall = ", ".join(f"{label} {_ratio(item)}" for label, item in axis["recall"].items())
                under = ", ".join(
                    f"{label} {_ratio(item)}" for label, item in axis["underestimation"].items()
                )
                lines.append(f"Recall: {recall}.")
                lines.append(f"Underestimation: {under}.")
        lines.append("")


def _policies_from_manifest(manifest):
    policies = {}
    for head in manifest["heads"]:
        policies[head["name"]] = {
            "mode": head["mode"],
            "margin": head.get("margin", head.get("frozen_margin")),
            "threshold": head.get("threshold"),
            "classes": list(head["classes"]),
            "abstain_classes": list(head.get("abstain_classes") or []),
        }
    return policies


def _predict(bundle, rows, manifest):
    declared = {head["name"]: head["classes"] for head in manifest["heads"]}
    columns = {}
    for target in corpus.TARGETS:
        model = export.load_model(Path(bundle) / f"{target}.cbm")
        train.assert_class_order([str(label) for label in model.classes_], declared[target])
        scores = train.predict_proba(model, rows)
        columns[target] = {row["id"]: scores[index] for index, row in enumerate(rows)}
    return columns


def _overlay(rows, entries):
    by_id = {entry["id"]: entry for entry in entries}
    overlaid = []
    for row in rows:
        item = dict(row)
        for target in corpus.TARGETS:
            item[target] = by_id[row["id"]][target]
        overlaid.append(item)
    return overlaid


def run(bundle, split, reference="authored", unseal=False, reports=None, results=None):
    bundle = Path(bundle)
    manifest_path = bundle / "manifest.json"
    digest = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    reports = REPORTS if reports is None else Path(reports)
    results = RESULTS if results is None else Path(results)
    prepare_split(split, unseal, reports, digest)
    export.verify(bundle)
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    loaded, rows = train.load_manifest(train.MANIFEST)
    try:
        train.assert_source_hashes(loaded)
    except ValueError as error:
        raise ValueError("changed reference: hash mismatch") from error
    chosen = [row for row in rows if row["split"] == split]
    entries, reference_sha = load_reference(chosen, reference)
    chosen = _overlay(chosen, entries)
    if not chosen:
        raise ValueError("zero coverage")
    policies = _policies_from_manifest(manifest)
    predictions = _predict(bundle, chosen, manifest)
    report = build_report(chosen, predictions, policies)
    report["bundle_sha256"] = digest
    report["split"] = split
    report["reference"] = reference
    report["reference_sha256"] = reference_sha
    report["modes"] = {head["name"]: head["mode"] for head in manifest["heads"]}
    check_report(report)
    paths = report_paths(digest, split, reports, results)
    paths["markdown"].parent.mkdir(parents=True, exist_ok=True)
    paths["json"].parent.mkdir(parents=True, exist_ok=True)
    paths["markdown"].write_text(render_markdown(report), encoding="utf-8")
    stored = {key: value for key, value in report.items() if key != "inputs"}
    paths["json"].write_text(json.dumps(stored, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return report, paths["markdown"], paths["json"]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", type=Path, required=True)
    parser.add_argument("--split", choices=("test", "validation"), required=True)
    parser.add_argument("--reference", choices=("authored", "judge"), default="authored")
    parser.add_argument("--unseal", action="store_true")
    args = parser.parse_args(argv)
    report, markdown_path, _json_path = run(
        args.bundle, args.split, reference=args.reference, unseal=args.unseal,
    )
    missed = report["missed_required_checks"]
    unnecessary = report["unnecessary_prompts"]
    abstained = report["abstentions"]
    print(
        f"missed required checks {missed['count']}/{missed['denominator']}; "
        f"unnecessary prompts {unnecessary['count']}/{unnecessary['denominator']}; "
        f"abstentions {abstained['count']}/{abstained['denominator']}"
    )
    print(f"wrote {markdown_path}")


if __name__ == "__main__":
    main()
