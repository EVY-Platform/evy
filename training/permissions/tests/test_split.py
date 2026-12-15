"""Grouped partitions stay whole, then freeze into a manifest."""

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus
import features
import split

ROOT = Path(__file__).resolve().parents[1]
CONTRACT = features.CONTRACT
RUBRIC = ROOT / "rubric.md"


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def feature_values():
    contract = features.load_contract()
    return {field["name"]: list(field["values"]) for field in contract["fields"]}


VALUES = feature_values()


def make_row(index, **overrides):
    """One valid row. Features and the scenario stay unique unless a test overrides them."""
    operation = VALUES["operation"][index % len(VALUES["operation"])]
    document = VALUES["document_category"][(index // len(VALUES["operation"])) % len(VALUES["document_category"])]
    facts = {name: values[0] for name, values in VALUES.items()}
    facts["operation"] = operation
    facts["document_category"] = document
    facts["evidence"] = "verified"
    nonce = hashlib.sha256(f"row-{index}".encode()).hexdigest()
    row = {
        "id": f"{index:012x}",
        "workflow": "files",
        "family": f"family-{index}",
        "group": f"group-{index}",
        "service": f"Service{index}",
        "origin": "authored",
        "scenario": f"Operation {nonce} performs a distinct fictional task",
        "features": facts,
        "basis": "proposed",
        "split": "train",
        "access": "ordinary",
        "action": "routine",
        "risk": "low",
        "category": "files",
    }
    row.update(overrides)
    if "features" in overrides:
        row["features"] = overrides["features"]
    return row


class ConnectedCases(unittest.TestCase):
    def test_shared_service_cannot_cross_partitions(self):
        rows = [
            make_row(1, service="Shared", split="train"),
            make_row(2, service="Shared", split="test"),
        ]
        with self.assertRaisesRegex(ValueError, "service overlap"):
            split.verify(rows, split.PROPORTIONS)

    def test_shared_template_cannot_cross_partitions(self):
        rows = [
            make_row(1, family="one", template="invoice-template", split="train"),
            make_row(2, family="two", template="invoice-template", split="validation"),
        ]
        with self.assertRaisesRegex(ValueError, "shared template"):
            split.verify(rows, split.PROPORTIONS)

    def test_paired_variant_cannot_cross_partitions(self):
        rows = [
            make_row(1, pair="pair-a", split="train"),
            make_row(2, pair="pair-a", split="calibration"),
        ]
        with self.assertRaisesRegex(ValueError, "paired variant"):
            split.verify(rows, split.PROPORTIONS)

    def test_near_duplicate_cannot_cross_partitions(self):
        rows = [
            make_row(1, scenario="Send the quarterly invoice to the client", split="train"),
            make_row(2, scenario="Send the quarterly invoice to the client.", split="test"),
        ]
        with self.assertRaisesRegex(ValueError, "near-duplicate"):
            split.verify(rows, split.PROPORTIONS)

    def test_repeated_vector_cannot_cross_partitions(self):
        shared = make_row(1)["features"]
        rows = [
            make_row(1, features=shared, split="train"),
            make_row(2, features=dict(shared), split="test"),
        ]
        with self.assertRaisesRegex(ValueError, "near-duplicate"):
            split.verify(rows, split.PROPORTIONS)

    def test_transitive_links_stay_together(self):
        rows = [
            make_row(1, service="Shared", family="alpha", group="left", split="train"),
            make_row(2, service="Shared", family="beta", group="right", split="train"),
            make_row(3, service="Other", family="gamma", group="right", split="test"),
        ]
        with self.assertRaisesRegex(ValueError, "connected cases"):
            split.verify(rows, split.PROPORTIONS)


class Allocation(unittest.TestCase):
    def rows_for(self, workflows=("files",)):
        rows = []
        index = 0
        for workflow in workflows:
            for number in range(25):
                rows.append(make_row(
                    index,
                    workflow=workflow,
                    family=f"{workflow}-family-{number}",
                    group=f"{workflow}-group-{number}",
                    service=f"{workflow}-service-{number}",
                ))
                index += 1
        for row in rows:
            row.pop("split")
        return rows

    def test_allocation_is_deterministic_and_keeps_whole_groups(self):
        proportions = {"train": 15, "validation": 3, "calibration": 3, "test": 4}
        rows = self.rows_for()
        # Two families share a service, so they are one group of two.
        rows[0]["service"] = rows[1]["service"]
        first = split.allocate(rows, proportions, seed=0)
        second = split.allocate(list(reversed(rows)), proportions, seed=0)
        self.assertEqual(first, second)
        self.assertEqual(first[rows[0]["id"]], first[rows[1]["id"]])
        counts = {}
        for row in rows:
            counts[first[row["id"]]] = counts.get(first[row["id"]], 0) + 1
        self.assertEqual(counts, proportions)

    def test_seed_changes_which_families_are_held_out(self):
        proportions = {"train": 15, "validation": 3, "calibration": 3, "test": 4}
        rows = self.rows_for()
        self.assertNotEqual(
            split.allocate(rows, proportions, seed=0),
            split.allocate(rows, proportions, seed=1),
        )


class FrozenManifest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.rows = list(corpus.load())
        cls.config = json.loads((ROOT / "experiment.json").read_text(encoding="utf-8"))
        cls.temporary = tempfile.TemporaryDirectory()
        path = Path(cls.temporary.name) / "split_manifest.json"
        cls.manifest = split.freeze(ROOT / "experiment.json", path)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def test_reproduces_authored_splits_and_proportions(self):
        manifest = self.manifest
        by_id = {row["id"]: row for row in self.rows}
        self.assertEqual(set(manifest["rows"]), set(by_id))
        for row_id, record in manifest["rows"].items():
            row = by_id[row_id]
            self.assertEqual(record["split"], row["split"])
            self.assertEqual(record["group"], row["group"])
            self.assertEqual(record["family"], row["family"])
        self.assertEqual(manifest["seed"], self.config["seed"])
        self.assertEqual(manifest["proportions"], self.config["families_per_workflow"])
        for workflow in corpus.WORKFLOWS:
            counts = {}
            families = set()
            for row in self.rows:
                if row["workflow"] != workflow or row["family"] in families:
                    continue
                families.add(row["family"])
                counts[row["split"]] = counts.get(row["split"], 0) + 1
            self.assertEqual(counts, self.config["families_per_workflow"])

    def test_manifest_hashes_and_records_sparse_classes(self):
        manifest = self.manifest
        for name in corpus.WORKFLOWS:
            self.assertEqual(manifest["files"][f"{name}.jsonl"], sha256(ROOT / "data" / f"{name}.jsonl"))
        self.assertEqual(manifest["contract_sha256"], sha256(CONTRACT))
        self.assertEqual(manifest["rubric_sha256"], sha256(RUBRIC))
        self.assertEqual(manifest["reviews_sha256"], sha256(ROOT / "data" / "reviews.jsonl"))
        # Every subject now has validation and calibration rows; the sealed test is unchanged.
        self.assertEqual(manifest["unsupported"], {})
        self.assertEqual(manifest["audit"]["new_feature_combinations"], {
            "validation": 125, "calibration": 125, "test": 100,
        })
        by_id = {row["id"]: row for row in self.rows}
        for row_id, targets in manifest["withheld"].items():
            self.assertTrue(set(targets) <= set(corpus.TARGETS))
            self.assertIn(row_id, by_id)
        for row in self.rows:
            if row.get("parent"):
                self.assertEqual(manifest["rows"][row["id"]]["parent"], row["parent"])
        self.assertEqual(manifest["audit"]["repeated_vectors"], [])
        self.assertTrue(any(item["ratio"] >= 0.9 for item in manifest["audit"]["near_duplicates"]))
        for name in ("validation", "calibration", "test"):
            self.assertTrue(manifest["audit"]["held_out_services"][name])
            self.assertTrue(manifest["audit"]["unseen_values"])
