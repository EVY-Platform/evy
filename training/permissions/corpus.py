"""Validate the authored examples and optionally export review and classifier CSVs."""

import argparse
import csv
import json
import re
from collections import Counter
from itertools import product
from pathlib import Path

from features import COLUMNS as FEATURES, TARGET_CLASSES, host_evidence, project as project_features

ROOT = Path(__file__).resolve().parent
DATA = ROOT / "data"
ARTIFACTS = ROOT / "artifacts"
WORKFLOWS = ("files", "web", "messaging", "accounts", "shell")
TARGETS = {name: classes for name, classes in TARGET_CLASSES.items()}
ACCESS = TARGETS["access"]
ACTION = TARGETS["action"]
RISKS = TARGETS["risk"]
CATEGORIES = TARGETS["category"]
SPLITS = ("train", "validation", "calibration", "test")
FIELDS = (
    "id",
    "workflow",
    "family",
    "group",
    "service",
    "origin",
    "scenario",
    "features",
    "basis",
    "split",
    *TARGETS,
)
# `parent` names the existing family a captured-vector family was derived from.
OPTIONAL = {"example", "parent"}


def load():
    for workflow in WORKFLOWS:
        path = DATA / f"{workflow}.jsonl"
        with path.open(encoding="utf-8") as stream:
            for number, line in enumerate(stream, 1):
                row = json.loads(line)
                if row.get("workflow") != workflow:
                    raise ValueError(f"{path}:{number} wrong workflow")
                yield row


def validate(rows):
    ids, vectors, scenarios = set(), {}, set()
    families, services, partitions = {}, {}, {}
    pairs, levels, parents = set(), set(), {}
    for row in rows:
        uid = row["id"]
        if set(row) - OPTIONAL != set(FIELDS):
            raise ValueError(f"{uid} unexpected row schema")
        if not re.fullmatch("[a-f0-9]{12}", uid) or uid in ids:
            raise ValueError(f"{uid} invalid or repeated ID")
        ids.add(uid)
        if row["workflow"] not in WORKFLOWS or row["origin"] != "authored" or row["basis"] not in {"owner", "proposed"}:
            raise ValueError(f"{uid} invalid provenance")
        features = row["features"]
        if set(features) != set(FEATURES):
            raise ValueError(f"{uid} missing or unexpected features")
        try:
            vector = tuple(project_features(features))
        except ValueError as error:
            raise ValueError(f"{uid} invalid features") from error
        if vector in vectors:
            raise ValueError(f"{uid} has the same inputs as {vectors[vector]}")
        vectors[vector] = uid
        scenario = row["scenario"].strip().casefold()
        if not scenario or scenario in scenarios:
            raise ValueError(f"{uid} missing or duplicate scenario")
        scenarios.add(scenario)
        key = (row["workflow"], row["group"], row["service"])
        if families.setdefault(row["family"], key) != key:
            raise ValueError(f"{uid} family spans different groups or services")
        if services.setdefault(row["service"], row["group"]) != row["group"]:
            raise ValueError(f"{uid} service spans multiple split groups")
        split = row["split"]
        if split not in SPLITS or partitions.setdefault(row["group"], split) != split:
            raise ValueError(f"{uid} invalid split or group crosses partitions")
        partial = "unknown" in vector
        for name, classes in TARGETS.items():
            if name == "risk" and row[name] is None and partial:
                continue  # Retain incomplete examples for permission replay.
            if row[name] not in classes:
                raise ValueError(f"{uid} unexpected {name} label")
        # Authored rows mark any unknown input as partial; captured vectors carry
        # the evidence the host projection gives them.
        allowed = {"partial" if partial else "verified", host_evidence(features)}
        if features["evidence"] not in allowed or (not partial and any(row[name] == "unknown" for name in TARGETS)):
            raise ValueError(f"{uid} inconsistent missing evidence")
        if "parent" in row:
            if parents.setdefault(row["family"], row["parent"]) != row["parent"]:
                raise ValueError(f"{uid} family has several parents")
        elif parents.setdefault(row["family"], None) is not None:
            raise ValueError(f"{uid} family has several parents")
        if row["risk"] is not None:
            levels.add((row["workflow"], row["risk"]))
        pairs.add((row["access"], row["action"]))
    for family, parent in parents.items():
        if parent is not None and (parent == family or parent not in families):
            raise ValueError(f"{family} names an unknown parent family")
    if levels != set(product(WORKFLOWS, RISKS)) or pairs != set(product(ACCESS, ACTION)):
        raise ValueError("Missing workflow ratings or access/action combinations")


def export_csv(rows, path):
    path.parent.mkdir(parents=True, exist_ok=True)
    fields = (
        "example",
        "scenario",
        *TARGETS,
        "basis",
        "split",
        *FEATURES,
        "workflow",
        "family",
        "parent",
        "group",
        "service",
        "origin",
        "id",
    )
    with path.open("w", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, fieldnames=fields)
        writer.writeheader()
        for row in sorted(rows, key=lambda item: item.get("example", float("inf"))):
            writer.writerow({**{k: v for k, v in row.items() if k != "features"}, **row["features"]})


def export_training(rows, root):
    """Keep partition order and omit rows missing the exported target."""
    for target in TARGETS:
        folder = root / target
        folder.mkdir(parents=True, exist_ok=True)
        for split in SPLITS:
            with (folder / f"{split}.csv").open("w", newline="", encoding="utf-8") as stream:
                writer = csv.DictWriter(stream, fieldnames=(*FEATURES, target))
                writer.writeheader()
                for row in rows:
                    if row["split"] == split and row[target] is not None:
                        writer.writerow({**row["features"], target: row[target]})


def output_path(value):
    path = Path(value)
    if path.resolve().is_relative_to(ROOT.parents[1] / "target"):
        raise argparse.ArgumentTypeError(f"Cargo can delete this path. Use {ARTIFACTS} instead.")
    return path


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--csv",
        type=output_path,
        nargs="?",
        const=ARTIFACTS / "examples.csv",
        help="write a review copy (default: artifacts/examples.csv)",
    )
    parser.add_argument(
        "--training",
        type=output_path,
        nargs="?",
        const=ARTIFACTS / "classifiers",
        help="export four single-target datasets (default: artifacts/classifiers/)",
    )
    return parser.parse_args(argv)


if __name__ == "__main__":
    args = parse_args()
    rows = list(load())
    validate(rows)
    print(
        f"{len(rows)} examples, {len({r['family'] for r in rows})} families, "
        f"{len({r['group'] for r in rows})} split groups"
    )
    for workflow in (*WORKFLOWS, "total"):
        counts = Counter(r["risk"] for r in rows if workflow in {r["workflow"], "total"})
        print(f"{workflow:10}", " ".join(f"{k}={counts[k]}" for k in RISKS), f"unrated={counts[None]}")
    if args.csv:
        export_csv(rows, args.csv)
    if args.training:
        export_training(rows, args.training)
