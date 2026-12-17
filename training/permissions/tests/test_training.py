"""The four classifiers share rows and group boundaries, never each other's targets."""

import csv
import io
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus


class TrainingData(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.rows = list(corpus.load())

    def test_export_locations(self):
        root = Path(__file__).resolve().parents[1]
        args = corpus.parse_args(["--csv", "--training"])
        self.assertEqual(args.csv, root / "artifacts/examples.csv")
        self.assertEqual(args.training, root / "artifacts/classifiers")
        self.assertIsNone(corpus.parse_args([]).csv)
        self.assertIsNone(corpus.parse_args([]).training)

    def test_reject_cargo_outputs(self):
        target = corpus.ROOT / ".." / ".." / "target"
        for flag in ("--csv", "--training"):
            with self.subTest(flag=flag), redirect_stderr(io.StringIO()) as error:
                with self.assertRaises(SystemExit):
                    corpus.parse_args([flag, str(target / "permissions")])
                self.assertIn("Cargo", error.getvalue())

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
                    expected = [
                        {**r["features"], target: r[target]}
                        for r in self.rows
                        if r["split"] == split and r[target] is not None
                    ]
                    self.assertTrue(expected)
                    self.assertEqual(actual, expected)

    def test_three_risk_levels(self):
        self.assertEqual(corpus.RISKS, ("low", "medium", "high"))
        first, *other = self.rows
        self.assertEqual(first["features"]["evidence"], "verified")
        for invalid in (None, "unknown", "other"):
            with self.assertRaisesRegex(ValueError, "unexpected risk label"):
                corpus.validate([dict(first, risk=invalid), *other])

    def test_group_and_class_coverage(self):
        for key in ("service", "group", "family"):
            seen = {}
            for r in self.rows:
                self.assertEqual(seen.setdefault(r[key], r["split"]), r["split"])
        for partition in ("train", "test"):
            for target, classes in corpus.TARGETS.items():
                self.assertEqual(
                    {r[target] for r in self.rows if r["split"] == partition and r[target] is not None}, set(classes)
                )
        for split in corpus.SPLITS:
            subset = [r for r in self.rows if r["split"] == split and r[target] is not None]
            self.assertEqual({r["workflow"] for r in subset}, set(corpus.WORKFLOWS))
            for target in ("risk", "access", "action"):
                self.assertEqual({r[target] for r in subset if r[target] is not None}, set(corpus.TARGETS[target]))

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
