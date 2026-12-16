"""Group connected cases and freeze the authored pilot split."""

import argparse
import hashlib
from collections import defaultdict
from difflib import SequenceMatcher
from pathlib import Path

import corpus
import features
import io_util
import judge

ROOT = Path(__file__).resolve().parent
DATA = ROOT / "data"
RUBRIC = ROOT / "rubric.md"
MANIFEST = ROOT / "split_manifest.json"
# Paraphrases at least this close share a group. The pilot's nearest
# cross-partition pair sits just below this line and is reported, not merged.
NEAR_DUPLICATE_RATIO = 0.93
AUDIT_NEAR_DUPLICATE_RATIO = 0.90


def load_config(path=None):
    path = ROOT / "experiment.json" if path is None else Path(path)
    return io_util.read_json(path)


PROPORTIONS = load_config()["families_per_workflow"]


def _find(parent, node):
    while parent[node] != node:
        parent[node] = parent[parent[node]]
        node = parent[node]
    return node


def _union(parent, left, right):
    left, right = _find(parent, left), _find(parent, right)
    if left == right:
        return
    if left < right:
        parent[right] = left
    else:
        parent[left] = right


def _scenario_pairs(rows, threshold):
    folded = [(row, row["scenario"].strip().casefold()) for row in rows]
    found = []
    for index, (left, left_text) in enumerate(folded):
        for right, right_text in folded[index + 1:]:
            total = len(left_text) + len(right_text)
            if total == 0 or 2 * min(len(left_text), len(right_text)) / total < threshold:
                continue
            ratio = SequenceMatcher(None, left_text, right_text).ratio()
            if ratio >= threshold:
                found.append((left, right, ratio))
    return found


def _link(parent, key_owner, key, row_id):
    if key in key_owner:
        _union(parent, key_owner[key], row_id)
    else:
        key_owner[key] = row_id


def components(rows, pairs=None):
    parent = {row["id"]: row["id"] for row in rows}
    owners = {}
    for row in rows:
        _link(parent, owners, ("service", row["service"]), row["id"])
        _link(parent, owners, ("family", row["family"]), row["id"])
        _link(parent, owners, ("group", row["group"]), row["id"])
        if row.get("template"):
            _link(parent, owners, ("template", row["template"]), row["id"])
        if row.get("pair"):
            _link(parent, owners, ("pair", row["pair"]), row["id"])
        if row.get("parent"):
            _link(parent, owners, ("family", row["parent"]), row["id"])
        if "features" in row:
            vector = tuple(features.project(row["features"]))
            _link(parent, owners, ("vector", vector), row["id"])
    if pairs is None:
        pairs = _scenario_pairs(rows, NEAR_DUPLICATE_RATIO)
    for left, right, _ratio in pairs:
        _union(parent, left["id"], right["id"])
    grouped = defaultdict(list)
    for row in rows:
        grouped[_find(parent, row["id"])].append(row)
    return grouped


def _reject_key(rows, key, message):
    seen = {}
    for row in rows:
        value = key(row)
        if value in (None, ""):
            continue
        if value in seen and seen[value] != row["split"]:
            raise ValueError(message)
        seen[value] = row["split"]


def _reject_vectors(rows):
    seen = {}
    for row in rows:
        vector = tuple(features.project(row["features"]))
        previous = seen.get(vector)
        if previous is not None and previous != row["split"]:
            raise ValueError("near-duplicate across partitions")
        seen[vector] = row["split"]


def check_proportions(rows, proportions):
    families = {}
    for row in rows:
        key = (row["workflow"], row["family"])
        if families.setdefault(key, row["split"]) != row["split"]:
            raise ValueError("shared template")
    counts = defaultdict(lambda: defaultdict(int))
    for (workflow, _family), part in families.items():
        counts[workflow][part] += 1
    for workflow, actual in counts.items():
        if dict(actual) != dict(proportions):
            raise ValueError(f"{workflow} proportions are {dict(actual)}")


def verify(rows, proportions, pairs=None):
    _reject_key(rows, lambda row: row["service"], "service overlap")
    _reject_key(rows, lambda row: row["family"], "shared template")
    _reject_key(rows, lambda row: row.get("template"), "shared template")
    _reject_key(rows, lambda row: row.get("pair"), "paired variant")
    if pairs is None:
        pairs = _scenario_pairs(rows, NEAR_DUPLICATE_RATIO)
    else:
        pairs = [
            (left, right, ratio)
            for left, right, ratio in pairs
            if ratio >= NEAR_DUPLICATE_RATIO
        ]
    for left, right, _ratio in pairs:
        if left["split"] != right["split"]:
            raise ValueError("near-duplicate across partitions")
    _reject_vectors(rows)
    grouped = components(rows, pairs)
    for members in grouped.values():
        if len({row["split"] for row in members}) > 1:
            raise ValueError("connected cases cross partitions")
    check_proportions(rows, proportions)
    return grouped


def allocate(rows, proportions, seed):
    """Assign every connected group to one split. Larger groups are placed first."""
    records = []
    for root, members in components(rows).items():
        families = defaultdict(set)
        for row in members:
            families[row["workflow"]].add(row["family"])
        records.append({
            "root": root,
            "members": members,
            "families": families,
            "size": sum(len(names) for names in families.values()),
        })
    records.sort(key=lambda record: (
        -record["size"],
        hashlib.sha256(f"{seed}:{record['root']}".encode()).hexdigest(),
    ))
    remaining = {
        workflow: {part: proportions[part] for part in corpus.SPLITS}
        for workflow in {row["workflow"] for row in rows}
    }
    assigned = {}
    for record in records:
        placed = None
        for part in corpus.SPLITS:
            fits = all(
                remaining[workflow][part] >= len(names)
                for workflow, names in record["families"].items()
            )
            if fits:
                placed = part
                break
        if placed is None:
            raise ValueError(f"cannot place group {record['root']} without splitting it")
        for row in record["members"]:
            assigned[row["id"]] = placed
        for workflow, names in record["families"].items():
            remaining[workflow][placed] -= len(names)
    for workflow, counts in remaining.items():
        if any(left != 0 for left in counts.values()):
            raise ValueError(f"allocation for {workflow} missed the configured proportions")
    return assigned


def _unsupported(rows):
    unsupported = {}
    for target, classes in corpus.TARGETS.items():
        present = {
            row[target] for row in rows
            if row["split"] == "train" and row[target] is not None
        }
        missing = [label for label in classes if label not in present]
        if missing:
            raise ValueError("absent class in train: " + ", ".join(missing))
        for part in ("validation", "calibration", "test"):
            seen = {
                row[target] for row in rows
                if row["split"] == part and row[target] is not None
            }
            gap = [label for label in classes if label not in seen]
            if gap:
                unsupported.setdefault(target, {})[part] = gap
    return unsupported


def _audit(rows, pairs):
    by_split = {part: [] for part in corpus.SPLITS}
    for row in rows:
        by_split[row["split"]].append(row)
    train_vectors = {tuple(features.project(row["features"])) for row in by_split["train"]}
    train_values = {
        name: {row["features"][name] for row in by_split["train"]}
        for name in features.COLUMNS
    }
    train_services = {row["service"] for row in by_split["train"]}
    repeated = []
    vectors = defaultdict(list)
    for row in rows:
        vectors[tuple(features.project(row["features"]))].append(row["id"])
    for ids in vectors.values():
        if len(ids) > 1:
            repeated.append(sorted(ids))
    new_counts = {}
    unseen = {}
    held = {}
    for part in ("validation", "calibration", "test"):
        subset = by_split[part]
        new_counts[part] = sum(
            1 for row in subset
            if tuple(features.project(row["features"])) not in train_vectors
        )
        held[part] = sorted({row["service"] for row in subset} - train_services)
        for name in features.COLUMNS:
            extra = sorted({row["features"][name] for row in subset} - train_values[name])
            if extra:
                unseen.setdefault(name, {})[part] = extra
    duplicates = []
    for left, right, ratio in pairs:
        if left["split"] == right["split"]:
            continue
        duplicates.append({
            "id_a": min(left["id"], right["id"]),
            "id_b": max(left["id"], right["id"]),
            "ratio": round(ratio, 6),
            "splits": sorted({left["split"], right["split"]}),
        })
    duplicates.sort(key=lambda item: (-item["ratio"], item["id_a"], item["id_b"]))
    return {
        "repeated_vectors": repeated,
        "new_feature_combinations": new_counts,
        "unseen_values": unseen,
        "held_out_services": held,
        "near_duplicates": duplicates,
    }


def _report(unsupported):
    print("unsupported classes:")
    if not unsupported:
        print("  none")
        return
    for target, parts in unsupported.items():
        for part, classes in parts.items():
            print(f"  {target} {part}: {', '.join(classes)}")


def freeze(config_path=None, manifest_path=None):
    config = load_config(config_path)
    proportions = config["families_per_workflow"]
    rows = list(corpus.load())
    pairs = _scenario_pairs(rows, AUDIT_NEAR_DUPLICATE_RATIO)
    labels = {}
    for members in verify(rows, proportions, pairs).values():
        names = {row["group"] for row in members}
        label = names.pop() if len(names) == 1 else min(names)
        for row in members:
            labels[row["id"]] = label
    manifest = {
        "seed": config["seed"],
        "proportions": proportions,
        "files": {
            f"{name}.jsonl": io_util.file_sha256(DATA / f"{name}.jsonl")
            for name in corpus.WORKFLOWS
        },
        "contract_sha256": io_util.file_sha256(features.CONTRACT),
        "rubric_sha256": io_util.file_sha256(RUBRIC),
        "reviews_sha256": io_util.file_sha256(judge.REVIEWS),
        # Labels a review left unresolved: they neither train, calibrate nor score.
        "withheld": {
            key: sorted(targets)
            for key, targets in sorted(judge.withheld(judge.load_reviews(judge.REVIEWS)).items())
        },
        "rows": {
            row["id"]: {
                "split": row["split"],
                "group": labels[row["id"]],
                "family": row["family"],
                **({"parent": row["parent"]} if row.get("parent") else {}),
                "workflow": row["workflow"],
                "origin": row["origin"],
            }
            for row in rows
        },
        "unsupported": _unsupported(rows),
        "audit": _audit(rows, pairs),
    }
    path = MANIFEST if manifest_path is None else Path(manifest_path)
    path.parent.mkdir(parents=True, exist_ok=True)
    io_util.write_json(path, manifest)
    _report(manifest["unsupported"])
    return io_util.read_json(path)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=ROOT / "experiment.json")
    parser.add_argument("--manifest", type=Path, default=MANIFEST)
    args = parser.parse_args(argv)
    manifest = freeze(args.config, args.manifest)
    print(f"froze {len(manifest['rows'])} rows at {args.manifest}")


if __name__ == "__main__":
    main()
