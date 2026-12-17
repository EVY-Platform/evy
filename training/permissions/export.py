"""Export a CatBoost permission bundle and verify that it reloads."""

import argparse
import hashlib
import json
from pathlib import Path

import calibrate
import corpus
import features
import io_util
import train

ROOT = Path(__file__).resolve().parent
POLICY = features.REPO / "config" / "contracts" / "permissions.json"
FIXTURES = features.REPO / "config" / "fixtures" / "host" / "permission-features.json"
EXPERIMENT = ROOT / "experiment.json"
HEADS = tuple(corpus.TARGETS)


GOLDEN = {"all": {"train", "validation"}, "validation": {"validation"}}


def development_rows(splits=GOLDEN["all"]):
    selected = [row for row in corpus.load() if row["split"] in splits]
    return sorted(selected, key=lambda row: row["id"])


def fixture_rows():
    document = json.loads(FIXTURES.read_text(encoding="utf-8"))
    return [
        {"id": f"fixture:{example['name']}", "source": "fixture", "features": example["features"]}
        for example in document["examples"]
    ]


def contract_record():
    contract = features.load_contract()
    policy = json.loads(POLICY.read_text(encoding="utf-8"))
    return {
        "features": {"version": contract["version"], "sha256": io_util.file_sha256(features.CONTRACT)},
        "policy": {"version": policy["policy_version"], "sha256": io_util.file_sha256(POLICY)},
    }


def _head_entries(heads):
    if isinstance(heads, list):
        return heads
    return [{"name": name, **head} for name, head in heads.items()]


def policy_document(heads):
    document = {}
    for head in _head_entries(heads):
        document[head["name"]] = {
            "abstain_classes": list(head.get("abstain_classes") or []),
            "classes": list(head["classes"]),
            "margin": head.get("margin", head.get("frozen_margin")),
            "mode": head["mode"],
            "threshold": head.get("threshold"),
        }
    return document


def policy_sha256(heads):
    document = json.loads(json.dumps(policy_document(heads), sort_keys=True))
    payload = json.dumps(document, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(payload).hexdigest()


def load_model(path):
    from catboost import CatBoostClassifier

    model = CatBoostClassifier()
    model.load_model(str(path))
    return model


def _feature_count(model):
    names = list(model.feature_names_ or [])
    if names:
        return len(names)
    return int(getattr(model, "n_features_in_", 0) or 0)


def export_bundle(run, out, golden="all"):
    """`golden="validation"` keeps the tracked bundle small: validation rows and fixtures only."""
    run = Path(run)
    out = Path(out)
    selected = [
        {"id": row["id"], "source": row["split"], "features": row["features"]}
        for row in development_rows(GOLDEN[golden])
    ]
    selected.extend(fixture_rows())
    out.mkdir(parents=True, exist_ok=True)
    models = {}
    heads = []
    for target in HEADS:
        source = run / target / "model.cbm"
        model = load_model(source)
        recorded_path = run / target / "classes.json"
        order = [str(label) for label in model.classes_]
        if recorded_path.exists():
            recorded = json.loads(recorded_path.read_text(encoding="utf-8"))
            train.assert_class_order(order, recorded)
        destination = out / f"{target}.cbm"
        model.save_model(str(destination), format="cbm")
        model = load_model(destination)
        order = [str(label) for label in model.classes_]
        models[target] = model
        calibration = json.loads((run / target / "calibration.json").read_text(encoding="utf-8"))
        if calibration.get("mode") not in {"threshold", "shadow_only"}:
            raise ValueError(f"invalid mode for {target}")
        heads.append(
            {
                "abstain_classes": list(calibration.get("abstain_classes") or []),
                "classes": order,
                "margin": calibration.get("frozen_margin", calibration.get("margin")),
                "mode": calibration["mode"],
                "model_sha256": io_util.file_sha256(destination),
                "name": target,
                "threshold": calibration.get("threshold"),
            }
        )
    contract = features.load_contract()
    scored = {target: train.predict_proba(models[target], selected) for target in HEADS}
    golden = []
    for index, row in enumerate(selected):
        golden.append(
            {
                "id": row["id"],
                "probabilities": {target: scored[target][index] for target in HEADS},
                "source": row["source"],
                "vector": features.project(row["features"]),
            }
        )
    manifest = {
        "contracts": contract_record(),
        "features": [{"name": field["name"], "type": field["type"]} for field in contract["fields"]],
        "golden": golden,
        "heads": heads,
        "policy_sha256": policy_sha256(heads),
        "split_manifest_sha256": io_util.file_sha256(train.MANIFEST),
    }
    io_util.write_json(out / "manifest.json", manifest)
    return out


def _assert_contracts(manifest):
    current = contract_record()
    recorded = manifest.get("contracts") or {}
    for name in ("features", "policy"):
        got = recorded.get(name) or {}
        if got.get("version") != current[name]["version"] or got.get("sha256") != current[name]["sha256"]:
            raise ValueError("stale contract")


def _assert_features(manifest):
    declared = manifest.get("features")
    contract = features.load_contract()["fields"]
    if not isinstance(declared, list) or len(declared) != len(contract):
        raise ValueError("feature dimension")
    for field, live in zip(declared, contract):
        if field.get("name") != live["name"] or field.get("type") != live["type"]:
            raise ValueError("stale contract")


def _assert_policy(manifest):
    if manifest.get("policy_sha256") != policy_sha256(manifest["heads"]):
        raise ValueError("altered threshold")
    for head in manifest["heads"]:
        if head.get("mode") not in {"threshold", "shadow_only"}:
            raise ValueError("altered threshold")
        # Only a head with a class to flag has a threshold; category is gated by its margin.
        flags = head.get("name") in calibrate.POSITIVE
        if head["mode"] == "threshold" and flags and not isinstance(head.get("threshold"), (int, float)):
            raise ValueError("altered threshold")
        if not flags and head.get("threshold") is not None:
            raise ValueError("altered threshold")
        if head["mode"] == "threshold" and not isinstance(head.get("margin"), (int, float)):
            raise ValueError("altered threshold")


def _assert_checksums(bundle, manifest):
    for head in manifest["heads"]:
        path = bundle / f"{head['name']}.cbm"
        if not path.is_file() or io_util.file_sha256(path) != head.get("model_sha256"):
            raise ValueError("invalid checksum")
    if manifest.get("split_manifest_sha256") != io_util.file_sha256(train.MANIFEST):
        raise ValueError("invalid checksum")


def _assert_golden(manifest, models):
    allowed = {field["name"]: set(field["values"]) for field in features.load_contract()["fields"]}
    split_rows = json.loads(train.MANIFEST.read_text(encoding="utf-8"))["rows"]
    width = len(features.COLUMNS)
    prepared = []
    declared = {head["name"]: head for head in manifest["heads"]}
    for item in manifest["golden"]:
        vector = item["vector"]
        if len(vector) != width:
            raise ValueError("feature dimension")
        for name, value in zip(features.COLUMNS, vector):
            if value not in allowed[name]:
                raise ValueError(f"unknown enum: {name}")
        info = split_rows.get(item["id"])
        if item.get("source") == "test" or (info and info["split"] == "test"):
            raise ValueError(f"sealed test row in golden vectors: {item['id']}")
        if item.get("source") == "fixture":
            if not str(item["id"]).startswith("fixture:"):
                raise ValueError(f"unexpected golden row: {item['id']}")
        elif info is None or info["split"] not in {"train", "validation"} or info["split"] != item.get("source"):
            raise ValueError(f"unexpected golden row: {item['id']}")
        for name in HEADS:
            if len(item["probabilities"][name]) != len(declared[name]["classes"]):
                raise ValueError("class order")
        prepared.append({"id": item["id"], "features": dict(zip(features.COLUMNS, vector))})
    tolerance = json.loads(EXPERIMENT.read_text(encoding="utf-8"))["probability_parity_tolerance"]
    for name, model in models.items():
        scored = train.predict_proba(model, prepared)
        if [str(label) for label in model.classes_] != declared[name]["classes"]:
            raise ValueError("class order")
        for item, scores in zip(manifest["golden"], scored):
            for expected, got in zip(item["probabilities"][name], scores):
                if abs(float(expected) - got) > tolerance:
                    raise ValueError(f"golden vector {item['id']} {name} does not reproduce")


def load_verified(bundle):
    bundle = Path(bundle)
    manifest = io_util.read_json(bundle / "manifest.json")
    names = [head.get("name") for head in manifest.get("heads") or []]
    if names != list(HEADS):
        raise ValueError("swapped head")
    _assert_contracts(manifest)
    _assert_features(manifest)
    _assert_policy(manifest)
    _assert_checksums(bundle, manifest)
    models = {}
    declared = {head["name"]: head["classes"] for head in manifest["heads"]}
    for head in manifest["heads"]:
        model = load_model(bundle / f"{head['name']}.cbm")
        loaded = [str(label) for label in model.classes_]
        if loaded != declared[head["name"]]:
            if loaded in declared.values():
                raise ValueError("swapped head")
            raise ValueError("class order")
        if _feature_count(model) != len(manifest["features"]):
            raise ValueError("feature dimension")
        models[head["name"]] = model
    _assert_golden(manifest, models)
    return manifest, models


def verify(bundle):
    manifest, _models = load_verified(bundle)
    names = [head.get("name") for head in manifest.get("heads") or []]
    return {"heads": names, "golden": len(manifest["golden"])}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    parser.add_argument(
        "--golden",
        choices=sorted(GOLDEN),
        default="all",
        help="rows whose probabilities the bundle records for parity checks",
    )
    args = parser.parse_args(argv)
    bundle = export_bundle(args.run, args.out or Path(args.run) / "bundle", args.golden)
    summary = verify(bundle)
    digest = io_util.file_sha256(bundle / "manifest.json")
    print(f"verified {bundle} {digest} golden={summary['golden']}")


if __name__ == "__main__":
    main()
