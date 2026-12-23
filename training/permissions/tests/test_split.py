"""Grouped partitions stay whole, then freeze into a manifest."""

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import features
import split

ROOT = Path(__file__).resolve().parents[1]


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

    def test_shared_family_cannot_cross_partitions(self):
        rows = [
            make_row(1, family="one", split="train"),
            make_row(2, family="one", split="validation"),
        ]
        with self.assertRaisesRegex(ValueError, "shared family"):
            split.verify(rows, split.PROPORTIONS)

    def test_derived_family_cannot_leave_its_parents_partition(self):
        rows = [
            make_row(1, family="one", split="train"),
            make_row(2, family="two", parent="one", split="test"),
        ]
        with self.assertRaisesRegex(ValueError, "connected cases"):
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
                rows.append(
                    make_row(
                        index,
                        workflow=workflow,
                        family=f"{workflow}-family-{number}",
                        group=f"{workflow}-group-{number}",
                        service=f"{workflow}-service-{number}",
                    )
                )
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
    def test_a_fresh_freeze_equals_the_committed_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            fresh = split.freeze(ROOT / "experiment.json", Path(directory) / "split_manifest.json")
        self.assertEqual(fresh, json.loads(split.MANIFEST.read_text(encoding="utf-8")))
