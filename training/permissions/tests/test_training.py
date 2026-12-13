"""The four classifiers share rows and group boundaries, never each other's targets."""

import csv
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus


class TrainingData(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.rows = list(corpus.load())

    def test_four_independent_targets(self):
        self.assertEqual(set(corpus.TARGETS), {"access", "action", "risk", "category"})
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus.export_training(self.rows, root)
            for target in corpus.TARGETS:
                for split in corpus.SPLITS:
                    with (root / target / f"{split}.csv").open(encoding="utf-8") as stream:
                        reader = csv.DictReader(stream)
                        self.assertEqual(reader.fieldnames, [*corpus.FEATURES, target])
                        actual = list(reader)
                    expected = [{**r["features"], target: r[target]}
                                for r in self.rows if r["split"] == split]
                    self.assertTrue(expected)
                    self.assertEqual(actual, expected)

    def test_group_and_class_coverage(self):
        for key in ("service", "group", "family"):
            seen = {}
            for r in self.rows:
                self.assertEqual(seen.setdefault(r[key], r["split"]), r["split"])
        for target, classes in corpus.TARGETS.items():
            self.assertEqual({r[target] for r in self.rows if r["split"] == "train"},
                             set(classes))
        for split in corpus.SPLITS:
            subset = [r for r in self.rows if r["split"] == split]
            self.assertEqual({r["workflow"] for r in subset}, set(corpus.WORKFLOWS))
            for target in ("risk", "access", "action"):
                self.assertEqual({r[target] for r in subset}, set(corpus.TARGETS[target]))

    def test_reject_invalid_category_or_leaked_label(self):
        first, *other = self.rows
        for changed in (dict(first, category=""), dict(first, category="free_text"),
                        dict(first, features={**first["features"], "category": "banking"}),
                        dict(first, split="invalid")):
            with self.assertRaises(ValueError):
                corpus.validate([changed, *other])
