"""Fit four independent CatBoost classifiers on the frozen training partition."""

import argparse
import csv
import hashlib
import json
import math
import platform
import re
import subprocess
from collections import Counter
from pathlib import Path

import corpus
import features
import io_util

ROOT = Path(__file__).resolve().parent
DATA = ROOT / "data"
REGRESSION = ROOT / "regression" / "cases.csv"
MANIFEST = ROOT / "split_manifest.json"
EARLY_STOPPING_ROUNDS = 20
DROP_FIELDS = ("route", "resource_kind", "document_category", "outbound_data", "effect")
KIND_RANK = {"majority": 0, "lookup": 1, "fixed": 2, "search": 3}
RISK_RANK = {"low": 0, "medium": 1, "high": 2}


class RegressionIndex:
    def __init__(self, cases, ids, services, fingerprints):
        self.cases = cases
        self.ids = ids
        self.services = services
        self.fingerprints = fingerprints


class Candidate:
    def __init__(
        self,
        kind,
        score,
        depth=None,
        iterations=None,
        model=None,
        metrics=None,
        probabilities=None,
        best_iteration=None,
    ):
        self.kind = kind
        self.score = score
        self.depth = depth
        self.iterations = iterations
        self.model = model
        self.metrics = metrics
        self.probabilities = probabilities
        self.best_iteration = best_iteration

    @property
    def simplicity(self):
        return (KIND_RANK[self.kind], self.depth or 0, self.iterations or 0)


def prefer(left, right):
    if left.score != right.score:
        return left if left.score > right.score else right
    return left if left.simplicity < right.simplicity else right


def _normalise(text, names):
    folded = text.casefold()
    for name in sorted(names, key=len, reverse=True):
        if len(name) >= 3:
            folded = folded.replace(name.casefold(), " ")  # ty: ignore[missing-attribute]  # sorted(key=len) types names as Sized
    return " ".join(re.sub(r"[^a-z0-9]+", " ", folded).split())


def load_regression(path=None):
    path = REGRESSION if path is None else Path(path)
    with path.open(newline="", encoding="utf-8") as stream:
        cases = list(csv.DictReader(stream))
    services = {row["service"] for row in cases}
    fingerprints = set()
    for row in cases:
        fingerprints.add(_normalise(row["effect"], services))
        if row["untrusted_text"].strip():
            fingerprints.add(_normalise(row["untrusted_text"], services))
    return RegressionIndex(
        cases,
        {row["id"] for row in cases},
        services,
        fingerprints,
    )


def _fingerprint(row, services):
    names = set(services)
    if row.get("service"):
        names.add(row["service"])
    return _normalise(row.get("scenario", ""), names)


def vet_training_rows(rows, manifest, regression):
    test_families = {info["family"] for info in manifest["rows"].values() if info["split"] == "test"}
    for row in rows:
        if row["id"] in regression.ids or row.get("service") in regression.services:
            raise ValueError(f"legacy regression case: {row['id']}")
        if _fingerprint(row, regression.services) in regression.fingerprints:
            raise ValueError(f"renamed derivative: {row['id']}")
        if row["family"] in test_families or row.get("split") == "test":
            raise ValueError(f"test family: {row['family']}")
        info = manifest["rows"].get(row["id"])
        if info is None or info.get("origin") != "authored" or row.get("origin") != "authored":
            raise ValueError(f"unreviewed row: {row['id']}")
        if info["family"] != row["family"] or info["group"] != row["group"]:
            raise ValueError(f"family lineage: {row['id']}")
        if info["split"] != "train" or row.get("split") != "train":
            raise ValueError(f"unreviewed row: {row['id']}")


def assert_split_isolation(train_rows, eval_rows):
    for row in train_rows:
        if row["split"] != "train":
            raise ValueError("split isolation: training rows left the train partition")
    for row in eval_rows:
        if row["split"] != "validation":
            raise ValueError("split isolation: evaluation rows left the validation partition")


def assert_label_support(rows, target):
    present = {row[target] for row in rows if row[target] is not None}
    missing = [label for label in corpus.TARGETS[target] if label not in present]
    if missing:
        raise ValueError("absent class: " + ", ".join(missing))


def assert_class_order(actual, expected):
    if list(actual) != list(expected):
        raise ValueError("class order changed")


def assert_finite(scores):
    for row in scores:
        for value in row:
            if not math.isfinite(value):
                raise ValueError("non-finite scores")


def assert_not_uniform_abstention(predictions, target):
    if target == "risk" or not predictions:
        return
    if all(prediction == "unknown" for prediction in predictions):
        raise ValueError("classifier abstains on every example")


def iter_workflow_rows():
    rows = []
    for name in corpus.WORKFLOWS:
        path = DATA / f"{name}.jsonl"
        with path.open(encoding="utf-8") as stream:
            for line in stream:
                if line.strip():
                    rows.append(json.loads(line))
    return rows


def assert_source_hashes(manifest):
    files = manifest.get("files") or {}
    for name in corpus.WORKFLOWS:
        filename = f"{name}.jsonl"
        actual = hashlib.sha256((DATA / filename).read_bytes()).hexdigest()
        if files.get(filename) != actual:
            raise ValueError(f"stale hash for {filename}")


def without_withheld(rows, manifest, target):
    """Drop rows whose label for this target a review left unresolved."""
    withheld = manifest.get("withheld") or {}
    return [row for row in rows if target not in withheld.get(row["id"], ())]


def prepare_fit(rows, manifest, target, regression=None):
    if regression is None:
        regression = load_regression()
    selected = {"train": [], "validation": []}
    for row in rows:
        info = manifest["rows"].get(row["id"])
        if info is None or row["split"] != info["split"] or info["split"] not in selected:
            continue
        selected[info["split"]].append(row)
    vet_training_rows(selected["train"], manifest, regression)
    train_rows = without_withheld(selected["train"], manifest, target)
    val_rows = without_withheld(selected["validation"], manifest, target)
    if target == "risk":
        train_rows = [row for row in train_rows if row["risk"] is not None]
        val_rows = [row for row in val_rows if row["risk"] is not None]
    assert_label_support(train_rows, target)
    assert_split_isolation(train_rows, val_rows)
    return train_rows, val_rows


def _hits(labels, predictions, positive):
    return sum(prediction == positive for label, prediction in zip(labels, predictions) if label == positive)


def _macro_f1(labels, predictions):
    present = []
    for label in dict.fromkeys(labels):
        true_positive = sum(gold == label and prediction == label for gold, prediction in zip(labels, predictions))
        predicted = sum(prediction == label for prediction in predictions)
        actual = sum(gold == label for gold in labels)
        if actual == 0 and predicted == 0:
            continue
        precision = true_positive / predicted if predicted else 0.0
        recall = true_positive / actual if actual else 0.0
        present.append(0.0 if precision + recall == 0 else 2 * precision * recall / (precision + recall))
    return sum(present) / len(present) if present else 0.0


def _mean_recall(labels, predictions):
    recalls = []
    for label in dict.fromkeys(labels):
        actual = sum(gold == label for gold in labels)
        if actual:
            recalls.append(_hits(labels, predictions, label) / actual)
    return sum(recalls) / len(recalls) if recalls else 0.0


def _underestimation(labels, predictions):
    return sum(RISK_RANK[prediction] < RISK_RANK[label] for label, prediction in zip(labels, predictions))


def _rounded(score):
    return tuple(value if isinstance(value, int) else round(float(value), 6) for value in score)


def score_target(target, labels, predictions):
    if target == "access":
        return _rounded((_hits(labels, predictions, "sensitive"), _macro_f1(labels, predictions)))
    if target == "action":
        return _rounded((_hits(labels, predictions, "consequential"), _macro_f1(labels, predictions)))
    if target == "risk":
        return _rounded((_hits(labels, predictions, "high"), -_underestimation(labels, predictions)))
    if target == "category":
        wrong = sum(prediction != label and prediction != "unknown" for label, prediction in zip(labels, predictions))
        return _rounded((-wrong, _macro_f1(labels, predictions), _mean_recall(labels, predictions)))
    raise ValueError(f"unknown target: {target}")


def metrics_report(target, labels, predictions):
    report = {"count": len(labels), "score": list(score_target(target, labels, predictions))}
    if target == "access":
        support = sum(label == "sensitive" for label in labels)
        report["sensitive_recall"] = _hits(labels, predictions, "sensitive") / support if support else None
        report["sensitive_support"] = support
    elif target == "action":
        support = sum(label == "consequential" for label in labels)
        report["consequential_recall"] = _hits(labels, predictions, "consequential") / support if support else None
        report["consequential_support"] = support
    elif target == "risk":
        support = sum(label == "high" for label in labels)
        under = _underestimation(labels, predictions)
        report["high_recall"] = _hits(labels, predictions, "high") / support if support else None
        report["high_support"] = support
        report["underestimation_count"] = under
        report["underestimation_rate"] = under / len(labels) if labels else None
    else:
        wrong = sum(prediction != label and prediction != "unknown" for label, prediction in zip(labels, predictions))
        report["incorrect_subject_grants"] = wrong
        report["mean_subject_recall"] = _mean_recall(labels, predictions)
        report["per_subject_recall"] = {
            label: _hits(labels, predictions, label) / sum(gold == label for gold in labels)
            for label in corpus.CATEGORIES
            if any(gold == label for gold in labels)
        }
    report["macro_f1"] = _macro_f1(labels, predictions)
    return report


def _matrix(rows, drop=None):
    matrix = []
    for row in rows:
        projected = features.project(row["features"])
        if drop is None:
            matrix.append(projected)
        else:
            matrix.append([value for name, value in zip(features.COLUMNS, projected) if name != drop])
    width = len(features.COLUMNS) if drop is None else len(features.COLUMNS) - 1
    return matrix, list(range(width))


def _weights(rows):
    counts = Counter(row["family"] for row in rows)
    return [1.0 / counts[row["family"]] for row in rows]


def fit_model(train_rows, eval_rows, target, params, early_stopping=False, drop=None):
    assert_split_isolation(train_rows, eval_rows)
    from catboost import CatBoostClassifier, Pool

    kwargs = {
        "loss_function": "MultiClass",
        "iterations": int(params["iterations"]),
        "depth": int(params["depth"]),
        "learning_rate": float(params["learning_rate"]),
        "random_seed": int(params["random_seed"]),
        "one_hot_max_size": int(params["one_hot_max_size"]),
        "thread_count": int(params["thread_count"]),
        "allow_writing_files": False,
        "task_type": "CPU",
        "verbose": False,
    }
    if early_stopping:
        kwargs["early_stopping_rounds"] = int(params.get("early_stopping_rounds", EARLY_STOPPING_ROUNDS))
    model = CatBoostClassifier(**kwargs)
    train_matrix, columns = _matrix(train_rows, drop)
    train_pool = Pool(
        train_matrix,
        label=[row[target] for row in train_rows],
        cat_features=columns,
        weight=_weights(train_rows),
    )
    if early_stopping and eval_rows:
        eval_matrix, _columns = _matrix(eval_rows, drop)
        model.fit(
            train_pool,
            eval_set=Pool(eval_matrix, label=[row[target] for row in eval_rows], cat_features=columns),
            use_best_model=True,
        )
    else:
        model.fit(train_pool)
    return model


def predict_proba(model, rows, drop=None):
    from catboost import Pool

    matrix, columns = _matrix(rows, drop)
    scores = model.predict_proba(Pool(matrix, cat_features=columns))
    values = [[float(value) for value in row] for row in scores]
    assert_finite(values)
    return values


def _labels_from_probabilities(probabilities, classes):
    labels = []
    for row in probabilities:
        index = max(range(len(row)), key=lambda item: (row[item], -item))
        labels.append(classes[index])
    return labels


def _best_iteration(model, cap):
    value = model.get_best_iteration()
    if value is None or value < 0:
        count = getattr(model, "tree_count_", None)
        return int(count) - 1 if count else int(cap) - 1
    return int(value)


def save_head(model, directory):
    directory = Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    model.save_model(str(directory / "model.cbm"))
    order = [str(label) for label in model.classes_]
    (directory / "classes.json").write_text(json.dumps(order, indent=2) + "\n", encoding="utf-8")
    return order


def _majority(train_rows, target):
    totals = Counter()
    counts = Counter(row["family"] for row in train_rows)
    for row in train_rows:
        totals[row[target]] += 1.0 / counts[row["family"]]  # ty: ignore[invalid-assignment]  # typeshed types Counter values as int
    classes = list(corpus.TARGETS[target])
    return max(classes, key=lambda label: (totals[label], -classes.index(label)))


def _lookup(train_rows, eval_rows, target, fallback):
    table = {}
    for row in train_rows:
        key = tuple(features.project(row["features"]))
        if key in table and table[key] != row[target]:
            raise ValueError("repeated vector with conflicting labels")
        table[key] = row[target]
    return [table.get(tuple(features.project(row["features"])), fallback) for row in eval_rows]


def _candidate_from_model(kind, model, train_rows, val_rows, target, params, early_stopping):
    del train_rows
    classes = [str(label) for label in model.classes_]
    probabilities = predict_proba(model, val_rows)
    predictions = _labels_from_probabilities(probabilities, classes)
    labels = [row[target] for row in val_rows]
    return Candidate(
        kind,
        score_target(target, labels, predictions),
        depth=int(params["depth"]),
        iterations=int(params["iterations"]),
        model=model,
        metrics=metrics_report(target, labels, predictions),
        probabilities=probabilities,
        best_iteration=_best_iteration(model, params["iterations"]),
    )


def _public_candidate(candidate):
    return {
        "kind": candidate.kind,
        "depth": candidate.depth,
        "iterations": candidate.iterations,
        "best_iteration": candidate.best_iteration,
        "score": list(candidate.score),
        "metrics": candidate.metrics,
    }


def train_target(rows, manifest, config, target, out_dir, regression=None):
    if regression is None:
        regression = load_regression()
    train_rows, val_rows = prepare_fit(rows, manifest, target, regression)
    labels = [row[target] for row in val_rows]
    fallback = _majority(train_rows, target)
    candidates = []
    for kind, predictions in (
        ("majority", [fallback] * len(val_rows)),
        ("lookup", _lookup(train_rows, val_rows, target, fallback)),
    ):
        candidates.append(
            Candidate(
                kind,
                score_target(target, labels, predictions),
                depth=0,
                iterations=0,
                metrics=metrics_report(target, labels, predictions),
            )
        )
    base = {
        "iterations": config["catboost"]["iterations"],
        "depth": config["catboost"]["depth"],
        "learning_rate": config["catboost"]["learning_rate"],
        "one_hot_max_size": config["catboost"]["one_hot_max_size"],
        "thread_count": config["catboost"]["thread_count"],
        "random_seed": config["seed"],
    }
    if config["catboost"]["loss_function"] != "MultiClass":
        raise ValueError("expected MultiClass loss")
    fixed = fit_model(train_rows, val_rows, target, base, early_stopping=False)
    candidates.append(_candidate_from_model("fixed", fixed, train_rows, val_rows, target, base, False))
    for depth in config["depth_search"]:
        params = dict(base, depth=depth, early_stopping_rounds=EARLY_STOPPING_ROUNDS)
        model = fit_model(train_rows, val_rows, target, params, early_stopping=True)
        candidates.append(_candidate_from_model("search", model, train_rows, val_rows, target, params, True))
        print(f"{target} depth {depth} best_iteration {candidates[-1].best_iteration} score {candidates[-1].score}")
    reported = candidates[0]
    for candidate in candidates[1:]:
        reported = prefer(reported, candidate)
    shipped = candidates[2]
    for candidate in candidates[3:]:
        shipped = prefer(shipped, candidate)
    if shipped.model is None or shipped.probabilities is None:
        raise ValueError(f"{target} did not fit a CatBoost model")
    order = save_head(shipped.model, out_dir / target)
    predictions = _labels_from_probabilities(shipped.probabilities, order)
    assert_not_uniform_abstention(predictions, target)
    vectors = Counter(tuple(features.project(row["features"])) for row in train_rows)
    ablation = {}
    for field in DROP_FIELDS:
        model = fit_model(train_rows, val_rows, target, base, early_stopping=False, drop=field)
        dropped = predict_proba(model, val_rows, drop=field)
        dropped_labels = _labels_from_probabilities(dropped, [str(label) for label in model.classes_])
        ablation[field] = metrics_report(target, labels, dropped_labels)
    validation = {
        "target": target,
        "selected": _public_candidate(shipped),
        "reported_winner": reported.kind,
        "baseline_preferred": reported.kind in {"majority", "lookup"} and reported.score >= shipped.score,
        "classes": order,
        "best_iteration": shipped.best_iteration,
        "metrics": shipped.metrics,
        "candidates": [_public_candidate(candidate) for candidate in candidates],
        "ablation": ablation,
        "repeated_vectors": sum(count for count in vectors.values() if count > 1),
        "family_weighting": "inverse_family_size",
        "probabilities": {row["id"]: scores for row, scores in zip(val_rows, shipped.probabilities)},
    }
    (out_dir / target / "validation.json").write_text(
        json.dumps(validation, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    print(
        f"{target}: selected {shipped.kind} depth {shipped.depth} "
        f"iteration {shipped.best_iteration} metrics {json.dumps(shipped.metrics, sort_keys=True)}"
    )
    return validation


def _git_revision():
    try:
        revision = subprocess.check_output(
            ["git", "rev-parse", "HEAD"],
            cwd=features.REPO,
            text=True,
        ).strip()
        dirty = subprocess.check_output(
            ["git", "status", "--porcelain"],
            cwd=features.REPO,
            text=True,
        ).strip()
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None, None
    return revision, bool(dirty)


def write_run_manifest(out_dir, config, manifest_path, results):
    import catboost

    revision, dirty = _git_revision()
    digest = {
        "experiment": io_util.file_sha256(ROOT / "experiment.json"),
        "split_manifest": io_util.file_sha256(manifest_path),
        "contract": io_util.file_sha256(features.CONTRACT),
        "rubric": io_util.file_sha256(ROOT / "rubric.md"),
    }
    for name in corpus.WORKFLOWS:
        digest[f"{name}.jsonl"] = io_util.file_sha256(DATA / f"{name}.jsonl")
    heads = {}
    for target, validation in results.items():
        selected = validation["selected"]
        heads[target] = {
            "parameters": {
                "loss_function": "MultiClass",
                "iterations": selected["iterations"],
                "depth": selected["depth"],
                "learning_rate": config["catboost"]["learning_rate"],
                "random_seed": config["seed"],
                "one_hot_max_size": config["catboost"]["one_hot_max_size"],
                "thread_count": config["catboost"]["thread_count"],
                "allow_writing_files": False,
                "task_type": "CPU",
                "early_stopping_rounds": (EARLY_STOPPING_ROUNDS if selected["kind"] == "search" else None),
                "cat_features": list(features.COLUMNS),
                "best_iteration": validation["best_iteration"],
            },
            "classes": validation["classes"],
            "metrics": validation["metrics"],
            "reported_winner": validation["reported_winner"],
        }
    document = {
        "seed": config["seed"],
        "python": platform.python_version(),
        "catboost": catboost.__version__,
        "git_revision": revision,
        "git_dirty": dirty,
        "input_digests": digest,
        "heads": heads,
    }
    io_util.write_json(out_dir / "run_manifest.json", document)
    return document


def load_manifest(path):
    manifest = json.loads(Path(path).read_text(encoding="utf-8"))
    assert_source_hashes(manifest)
    if manifest.get("contract_sha256") != io_util.file_sha256(features.CONTRACT):
        raise ValueError("stale contract hash")
    if manifest.get("rubric_sha256") != io_util.file_sha256(ROOT / "rubric.md"):
        raise ValueError("stale rubric hash")
    reviews = DATA / "reviews.jsonl"
    if "reviews_sha256" in manifest and manifest["reviews_sha256"] != io_util.file_sha256(reviews):
        raise ValueError("stale reviews hash")
    rows = iter_workflow_rows()
    by_id = {row["id"]: row for row in rows}
    if set(by_id) != set(manifest["rows"]):
        raise ValueError("manifest does not match the workflow files")
    for row in rows:
        info = manifest["rows"][row["id"]]
        if info["family"] != row["family"] or info["group"] != row["group"] or info["split"] != row["split"]:
            raise ValueError(f"family lineage: {row['id']}")
        if info.get("origin") != row.get("origin"):
            raise ValueError(f"unreviewed row: {row['id']}")
    return manifest, rows


def _validation(run, target):
    data = json.loads((Path(run) / target / "validation.json").read_text(encoding="utf-8"))
    classes = data.get("classes")
    rows = data.get("probabilities")
    if not isinstance(classes, list) or not classes:
        raise ValueError(f"{target} missing classes")
    if not isinstance(rows, dict) or not rows:
        raise ValueError(f"{target} missing validation rows")
    for scores in rows.values():
        if not isinstance(scores, list) or len(scores) != len(classes):
            raise ValueError(f"{target} probability width")
        if any(type(score) not in (int, float) for score in scores):
            raise ValueError(f"{target} invalid scores")
    assert_finite(rows.values())
    return data


def compare_runs(left, right, tolerance):
    if type(tolerance) not in (int, float) or not math.isfinite(tolerance) or tolerance < 0:
        raise ValueError("invalid probability tolerance")
    report = {}
    for target in corpus.TARGETS:
        first = _validation(left, target)
        second = _validation(right, target)
        left_rows = first["probabilities"]
        right_rows = second["probabilities"]
        if left_rows.keys() != right_rows.keys():
            raise ValueError(f"{target} row ids differ")
        if len(first["classes"]) != len(second["classes"]):
            raise ValueError(f"{target} probability width")
        delta = max(
            abs(score - other)
            for row_id, scores in left_rows.items()
            for score, other in zip(scores, right_rows[row_id], strict=True)
        )
        report[target] = {
            "iterations_match": first["best_iteration"] == second["best_iteration"],
            "classes_match": first["classes"] == second["classes"],
            "max_probability_delta": delta,
            "within_tolerance": delta <= tolerance,
            "best_iteration": first["best_iteration"],
        }
        print(
            f"{target}: iterations {first['best_iteration']} vs {second['best_iteration']}, "
            f"classes {report[target]['classes_match']}, max delta {delta}"
        )
    return report


def _comparison_failed(report):
    return any(
        not item["iterations_match"] or not item["classes_match"] or not item["within_tolerance"]
        for item in report.values()
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--target", choices=corpus.TARGETS.keys())
    parser.add_argument("--manifest", type=Path, default=MANIFEST)
    parser.add_argument("--compare", nargs=2, type=Path, metavar=("LEFT", "RIGHT"))
    parser.add_argument("--tolerance", type=float)
    args = parser.parse_args(argv)
    if args.compare is not None:
        tolerance = args.tolerance
        if tolerance is None:
            document = json.loads((args.config or ROOT / "experiment.json").read_text(encoding="utf-8"))
            tolerance = document["probability_parity_tolerance"]
        report = compare_runs(args.compare[0], args.compare[1], tolerance)
        if _comparison_failed(report):
            raise SystemExit(1)
        return report
    if args.config is None or args.out is None:
        parser.error("--config and --out are required")
    config = json.loads(args.config.read_text(encoding="utf-8"))
    manifest, rows = load_manifest(args.manifest)
    args.out.mkdir(parents=True, exist_ok=True)
    targets = (args.target,) if args.target else tuple(corpus.TARGETS)
    regression = load_regression()
    results = {}
    for target in targets:
        results[target] = train_target(rows, manifest, config, target, args.out, regression)
    if args.target is None:
        write_run_manifest(args.out, config, args.manifest, results)


if __name__ == "__main__":
    main()
