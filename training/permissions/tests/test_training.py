"""The four classifiers share rows and group boundaries, never each other's targets."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus


class TrainingData(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.rows = list(corpus.load())

    def test_three_risk_levels(self):
        self.assertEqual(corpus.RISKS, ("low", "medium", "high"))
        first, *other = self.rows
        self.assertEqual(first["features"]["evidence"], "verified")
        for invalid in (None, "unknown", "other"):
            with self.assertRaisesRegex(ValueError, "unexpected risk label"):
                corpus.validate([dict(first, risk=invalid), *other])

    def test_owner_subjects_and_independent_unknowns(self):
        examples = {r["example"]: r for r in self.rows if "example" in r}
        self.assertEqual(
            [examples[i]["category"] for i in range(1, 12)],
            [
                "files",
                "banking",
                "credentials",
                "files",
                "banking",
                "banking",
                "dining",
                "dining",
                "email",
                "email",
                "email",
            ],
        )
        # An unresolved payment effect does not erase the known dining subject.
        self.assertTrue(
            any(
                r["category"] == "dining"
                and r["risk"] is None
                and r["action"] == "unknown"
                and r["access"] == "ordinary"
                for r in self.rows
            )
        )

    def test_reject_group_spanning_partitions(self):
        first, *other = self.rows
        changed = "validation" if first["split"] == "train" else "train"
        with self.assertRaisesRegex(ValueError, "group crosses partitions"):
            corpus.validate([dict(first, split=changed), *other])

    def test_reject_invalid_category_or_leaked_label(self):
        first, *other = self.rows
        for changed in (
            dict(first, category=""),
            dict(first, category="free_text"),
            dict(first, features={**first["features"], "category": "banking"}),
            dict(first, split="invalid"),
        ):
            with self.assertRaises(ValueError):
                corpus.validate([changed, *other])
