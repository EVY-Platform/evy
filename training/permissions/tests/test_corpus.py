import sys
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
            ("create", "low"),
            ("create", "medium"),
            ("delete", "high"),
            ("delete", "low"),
            ("open", "low"),
            ("open", "high"),
            ("reserve", "low"),
            ("reserve", "high"),
            ("download", "medium"),
            ("read", "low"),
            ("delete", "high"),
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

        self.assertEqual(
            [facts(i)["workspace_relation"] for i in range(1, 5)],
            ["desktop", "banking_folder", "passwords_folder", "downloads"],
        )
        self.assertEqual([facts(i)["authentication"] for i in (5, 6)], ["public", "signed_in"])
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
            expected = {
                "none": "low",
                "conditional": "low",
                "unknown": None,
                "deposit": "high",
                "upfront": "high",
                "no_show": "high",
            }
            self.assertEqual(row["risk"], expected[payment])
            observed.add(payment)
        self.assertEqual(observed, set(expected))

    def test_reject_duplicates_and_conflicts(self):
        first = self.rows[0]
        for extra in (first, dict(first, id="aaaaaaaaaaaa", risk="high")):
            with self.assertRaises(ValueError):
                corpus.validate([*self.rows, extra])

    def test_captured_vectors_keep_the_hosts_evidence(self):
        row = next(
            r
            for r in self.rows
            if r["features"]["document_category"] == "unknown" and r["features"]["evidence"] == "verified"
        )
        corpus.validate(self.rows)
        flipped = dict(row, features={**row["features"], "evidence": "unknown"})
        with self.assertRaisesRegex(ValueError, "missing evidence"):
            corpus.validate([flipped if r is row else r for r in self.rows])

    def test_parent_must_name_another_existing_family(self):
        child = next(r for r in self.rows if r.get("parent"))
        siblings = [r for r in self.rows if r["family"] == child["family"]]
        for parent in ("no_such_family", child["family"]):
            changed = [dict(r, parent=parent) if r in siblings else r for r in self.rows]
            with self.assertRaisesRegex(ValueError, "parent"):
                corpus.validate(changed)
        changed = [dict(r, parent="draft_lifecycle") if r is child else r for r in self.rows]
        if child["parent"] != "draft_lifecycle":
            with self.assertRaisesRegex(ValueError, "several parents"):
                corpus.validate(changed)
