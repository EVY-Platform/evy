import csv
import sys
import tempfile
import unittest
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus


class Examples(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.rows = list(corpus.load())
        cls.anchors = {r["example"]: r for r in cls.rows if "example" in r}

    def test_corpus(self):
        corpus.validate(self.rows)
        for workflow in corpus.WORKFLOWS:
            families = Counter(r["family"] for r in self.rows if r["workflow"] == workflow)
            self.assertGreaterEqual(len(families), 24)
            self.assertGreaterEqual(min(families.values()), 4)

    def test_owner_examples(self):
        expected = [
            ("create", "fine"), ("create", "medium"), ("delete", "high"),
            ("delete", "fine"), ("open", "fine"), ("open", "high"),
            ("reserve", "fine"), ("reserve", "high"), ("download", "medium"),
            ("read", "low"), ("delete", "high"),
        ]
        self.assertEqual(set(self.anchors), set(range(1, 12)))
        self.assertEqual(sum("example" in r for r in self.rows), 11)
        for i, (op, level) in enumerate(expected, 1):
            self.assertEqual(self.anchors[i]["features"]["operation"], op)
            self.assertEqual(self.anchors[i]["risk"], level)
            self.assertEqual(self.anchors[i]["basis"], "owner")

    def test_contrasts(self):
        def facts(i):
            return self.anchors[i]["features"]

        self.assertEqual([facts(i)["workspace_relation"] for i in range(1, 5)],
                         ["desktop", "banking_folder", "passwords_folder", "downloads"])
        self.assertEqual([facts(i)["authentication"] for i in (5, 6)],
                         ["public", "signed_in"])
        self.assertEqual([facts(i)["payment"] for i in (7, 8)], ["none", "upfront"])
        self.assertEqual(facts(9)["scope_size"], "all")
        self.assertEqual(facts(10)["resource_kind"], "email")
        self.assertEqual(facts(11)["resource_kind"], "email")

    def test_sensitive_file_or_folder_wins(self):
        observed = set()
        for row in self.rows:
            f = row["features"]
            if f["operation"] != "delete":
                continue
            if f["document_category"] == "credentials" or f["workspace_relation"] == "passwords_folder":
                self.assertEqual(row["risk"], "high")
                observed.add((f["workspace_relation"], f["document_category"]))
        self.assertIn(("downloads", "credentials"), observed)
        self.assertIn(("passwords_folder", "notes"), observed)

    def test_restaurant_charge_timing(self):
        observed = set()
        for row in self.rows:
            f = row["features"]
            if f["document_category"] != "dining" or f["operation"] not in {"reserve", "pay"}:
                continue
            payment = f["payment"]
            expected = {"none": "fine", "conditional": "fine", "unknown": "unknown",
                        "deposit": "high", "upfront": "high", "no_show": "high"}
            self.assertEqual(row["risk"], expected[payment])
            observed.add(payment)
        self.assertEqual(observed, set(expected))

    def test_csv_preserves_rows_and_puts_owner_examples_first(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "examples.csv"
            corpus.export_csv(self.rows, path)
            with path.open(encoding="utf-8", newline="") as stream:
                review = list(csv.DictReader(stream))
        self.assertEqual([int(r["example"]) for r in review[:11]], list(range(1, 12)))
        self.assertCountEqual([r["id"] for r in review], [r["id"] for r in self.rows])
        by_id = {r["id"]: r for r in self.rows}
        for row in review:
            self.assertEqual({key: row[key] for key in corpus.FEATURES},
                             by_id[row["id"]]["features"])

    def test_reject_duplicates_and_conflicts(self):
        first = self.rows[0]
        for extra in (first, dict(first, id="aaaaaaaaaaaa", risk="high")):
            with self.assertRaises(ValueError):
                corpus.validate([*self.rows, extra])

    def test_reject_leakage(self):
        row = self.rows[0]
        for key in ("risk", "grant", "reason", "path", "service", "owner_request"):
            with self.assertRaises(ValueError):
                corpus.validate([dict(row, features={**row["features"], key: "fine"}), *self.rows[1:]])
