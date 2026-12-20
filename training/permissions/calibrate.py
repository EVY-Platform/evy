"""Freeze a validation margin and measure calibration-set uncertainty."""

import argparse
import json
from collections import Counter
from pathlib import Path

import corpus
import features
import host_ref
import io_util
import train

_CLASSIFIER = io_util.read_json(features.REPO / "config/contracts/permission-classifier.json")
POSITIVE = {head["name"]: head["positive"] for head in _CLASSIFIER["heads"] if head["positive"] is not None}
UNKNOWN = _CLASSIFIER["unknown_class"]
# The host's reasons for a head whose scores or evidence cannot be used at all.
UNUSABLE = frozenset({"invalid_scores", "missing_evidence"})


def freeze_margin(rows):
    margins = [
        row["margin"]
        for row in rows
        if row["evidence_ok"] and row["predicted"] == row["label"] and row["predicted"] != UNKNOWN
    ]
    if not margins:
        raise ValueError("could not freeze a margin on validation")
    return min(margins)


def resolve(target, classes, scores, evidence, frozen_margin):
    """How the host resolves these scores before the head has a threshold.

    The head is asked as shadow only, so the answer carries the winning class, its lead and
    the host's reason for abstaining, with no threshold applied.
    """
    policy = {
        "classes": list(classes),
        "mode": "shadow_only",
        "margin": frozen_margin,
        "threshold": None,
        "abstain_classes": [],
    }
    return host_ref.resolve_head(target, policy, scores, evidence)


def unresolved(*, target, classes, scores, evidence, frozen_margin):
    """The host's reason these scores resolve nothing, or None when only a threshold is missing."""
    reason = resolve(target, classes, scores, evidence, frozen_margin)["reason"]
    return None if reason == "shadow_only" else reason


def choose_threshold(resolved, positive):
    positives = [row["probability"] for row in resolved if row["label"] == positive]
    if not positives:
        return {"mode": "shadow_only", "reason": f"no calibration support for {positive}"}
    threshold = min(positives)
    if resolved and all(row["probability"] >= threshold for row in resolved):
        return {
            "mode": "shadow_only",
            "reason": "only viable threshold flags everything",
            "threshold": threshold,
        }
    return {"mode": "threshold", "threshold": threshold}


def category_mode(present_labels, required):
    seen = set(present_labels)
    missing = [label for label in required if label not in seen]
    if missing:
        return {
            "mode": "shadow_only",
            "reason": "no calibration support for " + ", ".join(missing),
            "abstain_classes": missing,
        }
    return {"mode": "threshold", "abstain_classes": []}


def reliability(probabilities, outcomes):
    bins = []
    for index in range(10):
        lower = index / 10
        upper = lower + 0.1
        chosen = []
        for probability, outcome in zip(probabilities, outcomes):
            inside = lower <= probability < upper if index < 9 else lower <= probability <= upper
            if inside:
                chosen.append(outcome)
        bins.append(
            {
                "lower": lower,
                "upper": upper,
                "count": len(chosen),
                "positives": sum(1 for outcome in chosen if outcome),
            }
        )
    return bins


def _describe(model, rows, target, classes, frozen_margin):
    matrix = train.predict_proba(model, rows)
    described = []
    for row, scores in zip(rows, matrix):
        resolved = resolve(target, classes, scores, row["features"]["evidence"], frozen_margin)
        described.append(
            {
                "id": row["id"],
                "label": row[target],
                "predicted": resolved["top"],
                "margin": resolved["margin"],
                "probabilities": {label: score for label, score in zip(classes, scores)},
                "unresolved": None if resolved["reason"] == "shadow_only" else resolved["reason"],
            }
        )
    return described


def _confusion(labels, predictions, classes):
    matrix = {label: {predicted: 0 for predicted in classes} for label in classes}
    for label, prediction in zip(labels, predictions):
        if label in matrix and prediction in matrix[label]:
            matrix[label][prediction] += 1
    return matrix


def calibrate_target(model, classes, rows, target, manifest):
    rows = train.without_withheld(rows, manifest, target)
    validation = [row for row in rows if row["split"] == "validation" and row[target] is not None]
    calibration = [row for row in rows if row["split"] == "calibration" and row[target] is not None]
    probed = _describe(model, validation, target, classes, frozen_margin=None)
    try:
        frozen = freeze_margin(
            [
                {
                    "predicted": item["predicted"],
                    "label": item["label"],
                    "margin": item["margin"],
                    "evidence_ok": item["unresolved"] not in UNUSABLE,
                }
                for item in probed
            ]
        )
        margin_error = None
    except ValueError as error:
        frozen = None
        margin_error = str(error)
    described = _describe(model, calibration, target, classes, frozen)
    counts = Counter(item["unresolved"] or "resolved" for item in described)
    document = {
        "target": target,
        "frozen_margin": frozen,
        "margin_source": "validation_min_correct",
        "counts": {
            "calibration": len(described),
            "resolved": counts.get("resolved", 0),
            "unresolved": {key: value for key, value in sorted(counts.items()) if key != "resolved"},
        },
        "rows": [
            {
                "id": item["id"],
                "label": item["label"],
                "predicted": item["predicted"],
                "margin": item["margin"],
                "probabilities": item["probabilities"],
                "unresolved": item["unresolved"],
            }
            for item in described
        ],
    }
    if margin_error:
        document.update(mode="shadow_only", reason=margin_error)
        return document
    if target == "category":
        choice = category_mode([row[target] for row in calibration], corpus.CATEGORIES)
        document.update(choice)
        document["confusion"] = _confusion(
            [item["label"] for item in described],
            [item["predicted"] for item in described],
            list(corpus.CATEGORIES),
        )
        document["reliability"] = reliability(
            [max(item["probabilities"].values()) for item in described],
            [item["predicted"] == item["label"] for item in described],
        )
        return document
    positive = POSITIVE[target]
    resolved = [
        {"label": item["label"], "probability": item["probabilities"][positive]}
        for item in described
        if item["unresolved"] is None
    ]
    choice = choose_threshold(resolved, positive)
    document.update(choice)
    document["reliability"] = reliability(
        [item["probabilities"][positive] for item in described],
        [item["label"] == positive for item in described],
    )
    return document


def load_model(directory):
    from catboost import CatBoostClassifier

    directory = Path(directory)
    model = CatBoostClassifier()
    model.load_model(str(directory / "model.cbm"))
    classes = json.loads((directory / "classes.json").read_text(encoding="utf-8"))
    train.assert_class_order([str(label) for label in model.classes_], classes)
    return model, classes


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, default=train.MANIFEST)
    parser.add_argument("--target", choices=corpus.TARGETS.keys())
    args = parser.parse_args(argv)
    manifest, rows = train.load_manifest(args.manifest)
    targets = (args.target,) if args.target else tuple(corpus.TARGETS)
    for target in targets:
        model, classes = load_model(args.run / target)
        document = calibrate_target(model, classes, rows, target, manifest)
        path = args.run / target / "calibration.json"
        io_util.write_json(path, document)
        reason = document.get("reason", "")
        print(f"{target}: mode {document['mode']}" + (f" ({reason})" if reason else ""))


if __name__ == "__main__":
    main()
