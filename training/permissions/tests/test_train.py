"""Training stays inside the train partition and rejects rows that must not be fit."""

import hashlib
import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import calibrate
import corpus
import features
import train

ROOT = Path(__file__).resolve().parents[1]
HAS_CATBOOST = importlib.util.find_spec("catboost") is not None
VALUES = {field["name"]: list(field["values"]) for field in features.load_contract()["fields"]}


def make_row(index, **overrides):
    facts = {name: values[0] for name, values in VALUES.items()}
    facts["operation"] = VALUES["operation"][index % len(VALUES["operation"])]
    facts["document_category"] = VALUES["document_category"][
        (index // len(VALUES["operation"])) % len(VALUES["document_category"])
    ]
    facts["evidence"] = "verified"
    nonce = hashlib.sha256(f"train-row-{index}".encode()).hexdigest()
    row = {
        "id": f"aa{index:010x}",
        "workflow": "files",
        "family": f"fit-family-{index}",
        "group": f"fit-group-{index}",
        "service": f"FixtureService{index}",
        "origin": "authored",
        "scenario": f"Fixture operation {nonce} is a unique authored case for the fitter",
        "features": facts,
        "basis": "proposed",
        "split": "train",
        "access": "ordinary",
        "action": "routine",
        "risk": "low",
        "category": "files",
    }
    row.update(overrides)
    return row


def manifest_for(rows):
    return {
        "withheld": {},
        "rows": {
            row["id"]: {
                "split": row["split"],
                "group": row["group"],
                "family": row["family"],
                "workflow": row["workflow"],
                "origin": row["origin"],
            }
            for row in rows
        },
    }


def isolation_fixture():
    labels = ("ordinary", "sensitive", "unknown")
    rows = [make_row(index, access=labels[index]) for index in range(3)]
    rows.append(make_row(3, split="validation", access="ordinary"))
    rows.append(make_row(4, split="calibration", access="sensitive"))
    rows.append(make_row(5, split="test", access="unknown"))
    return rows, manifest_for(rows)


class SplitIsolation(unittest.TestCase):
    def test_calibration_and_test_rows_never_reach_the_fitter(self):
        rows, manifest = isolation_fixture()
        train_rows, val_rows = train.prepare_fit(rows, manifest, "access")
        self.assertTrue(all(row["split"] == "train" for row in train_rows))
        self.assertTrue(all(row["split"] == "validation" for row in val_rows))
        held = {row["id"] for row in rows if row["split"] in {"calibration", "test"}}
        self.assertTrue(held.isdisjoint(row["id"] for row in train_rows + val_rows))
        leaked = dict(train_rows[0], split="test")
        with self.assertRaisesRegex(ValueError, "split isolation"):
            train.fit_model([leaked], val_rows, "access", {})

    def test_risk_fit_excludes_unrated_rows(self):
        rows = [
            make_row(1, risk="low"),
            make_row(2, risk="medium"),
            make_row(3, risk="high"),
            make_row(4, risk=None, access="ordinary"),
        ]
        train_rows, val_rows = train.prepare_fit(rows, manifest_for(rows), "risk")
        self.assertEqual({row["risk"] for row in train_rows}, {"low", "medium", "high"})
        self.assertEqual(val_rows, [])

    def test_withheld_labels_neither_train_nor_select(self):
        labels = ("ordinary", "sensitive", "unknown")
        actions = ("routine", "consequential", "unknown")
        rows = [make_row(index, access=labels[index % 3], action=actions[index % 3]) for index in range(4)]
        rows.append(make_row(4, split="validation", access="ordinary"))
        manifest = manifest_for(rows)
        manifest["withheld"] = {rows[3]["id"]: ["access"], rows[4]["id"]: ["access"]}
        train_rows, val_rows = train.prepare_fit(rows, manifest, "access")
        self.assertEqual([row["id"] for row in train_rows], [row["id"] for row in rows[:3]])
        self.assertEqual(val_rows, [])
        train_rows, val_rows = train.prepare_fit(rows, manifest, "action")
        self.assertEqual(len(train_rows), 4)
        self.assertEqual(len(val_rows), 1)

    def test_loader_reads_the_five_named_files(self):
        with patch.object(Path, "glob", side_effect=AssertionError("glob")):
            rows = train.iter_workflow_rows()
        self.assertEqual({row["workflow"] for row in rows}, set(corpus.WORKFLOWS))

    def test_stale_workflow_hash_is_rejected(self):
        files = {}
        for name in corpus.WORKFLOWS:
            digest = hashlib.sha256((ROOT / "data" / f"{name}.jsonl").read_bytes()).hexdigest()
            files[f"{name}.jsonl"] = digest
        files["web.jsonl"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "hash"):
            train.assert_source_hashes({"files": files})


class Rejection(unittest.TestCase):
    def test_absent_class_is_rejected_before_fit(self):
        rows = [make_row(1, access="ordinary"), make_row(2, access="unknown")]
        with self.assertRaisesRegex(ValueError, "absent class"):
            train.assert_label_support(rows, "access")

    def test_class_order_change_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "class order"):
            train.assert_class_order(["sensitive", "ordinary"], ["ordinary", "sensitive"])

    def test_nonfinite_scores_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "non-finite"):
            train.assert_finite([[0.2, float("nan"), 0.8]])
        with self.assertRaisesRegex(ValueError, "non-finite"):
            train.assert_finite([[float("inf"), 0.0]])

    def test_classifier_that_abstains_on_every_example_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "abstain"):
            train.assert_not_uniform_abstention(["unknown", "unknown"], "access")
        train.assert_not_uniform_abstention(["unknown", "sensitive"], "access")

    def test_hold_out_derivative_test_family_and_unreviewed_rows_are_rejected(self):
        regression = train.load_regression()
        hold_out = regression.cases[0]
        base = make_row(1)
        manifest = manifest_for([base])
        manifest["rows"]["held-out-id"] = {
            "split": "test",
            "group": "held-group",
            "family": "held-family",
            "workflow": "files",
            "origin": "authored",
        }
        copied = dict(base, id=hold_out["id"], scenario="zzzz this copy is a hold_out benchmark row")
        with self.assertRaisesRegex(ValueError, "hold_out regression case"):
            train.vet_training_rows([copied], manifest, regression)

        derivative = dict(
            base,
            scenario=hold_out["effect"].replace(hold_out["service"], "RenamedService"),
            service="RenamedService",
        )
        with self.assertRaisesRegex(ValueError, "renamed derivative"):
            train.vet_training_rows([derivative], manifest, regression)

        held = dict(
            base,
            id="bb0000000002",
            family="held-family",
            scenario="zzzz a test family was copied into the training manifest",
        )
        with self.assertRaisesRegex(ValueError, "test family"):
            train.vet_training_rows([held], manifest, regression)

        fresh = dict(base, id="cc0000000003", scenario="zzzz this row has not been reviewed")
        with self.assertRaisesRegex(ValueError, "unreviewed"):
            train.vet_training_rows([fresh], manifest, regression)

        moved = dict(base, family="some-other-family")
        with self.assertRaisesRegex(ValueError, "family lineage"):
            train.vet_training_rows([moved], manifest, regression)


class Selection(unittest.TestCase):
    def test_tie_keeps_the_simpler_model(self):
        fixed = train.Candidate("fixed", score=(3, 0.5), depth=5, iterations=150)
        deeper = train.Candidate("search", score=(3, 0.5), depth=6, iterations=40)
        self.assertIs(train.prefer(fixed, deeper), fixed)
        shallow = train.Candidate("search", score=(3, 0.5), depth=4, iterations=100)
        deep = train.Candidate("search", score=(3, 0.5), depth=6, iterations=20)
        self.assertIs(train.prefer(shallow, deep), shallow)
        better = train.Candidate("search", score=(4, 0.1), depth=6, iterations=40)
        self.assertIs(train.prefer(better, fixed), better)
        majority = train.Candidate("majority", score=(3, 0.5), depth=0, iterations=0)
        self.assertIs(train.prefer(majority, fixed), majority)

    def test_scores_follow_the_target_rules(self):
        labels = ["sensitive", "sensitive", "ordinary"]
        caught = train.score_target("access", labels, ["sensitive", "sensitive", "sensitive"])
        missed = train.score_target("access", labels, ["sensitive", "ordinary", "ordinary"])
        self.assertGreater(caught, missed)
        risk_labels = ["high", "high", "medium"]
        catches = train.score_target("risk", risk_labels, ["high", "high", "low"])
        misses = train.score_target("risk", risk_labels, ["medium", "medium", "medium"])
        exact = train.score_target("risk", risk_labels, ["high", "high", "medium"])
        self.assertGreater(catches, misses)
        self.assertGreater(exact, catches)
        subjects = ["files", "email"]
        wrong = train.score_target("category", subjects, ["email", "email"])
        abstained = train.score_target("category", subjects, ["unknown", "email"])
        self.assertGreater(abstained, wrong)


class Calibration(unittest.TestCase):
    def test_threshold_covers_every_resolved_positive(self):
        resolved = [
            {"label": "sensitive", "probability": 0.4},
            {"label": "sensitive", "probability": 0.9},
            {"label": "ordinary", "probability": 0.2},
        ]
        choice = calibrate.choose_threshold(resolved, "sensitive")
        self.assertEqual(choice["mode"], "threshold")
        self.assertAlmostEqual(choice["threshold"], 0.4)

    def test_threshold_that_flags_everything_is_shadow_only(self):
        resolved = [
            {"label": "sensitive", "probability": 0.2},
            {"label": "ordinary", "probability": 0.3},
        ]
        choice = calibrate.choose_threshold(resolved, "sensitive")
        self.assertEqual(choice["mode"], "shadow_only")
        self.assertIn("flags everything", choice["reason"])

    def test_missing_calibration_support_is_shadow_only(self):
        choice = calibrate.choose_threshold(
            [{"label": "ordinary", "probability": 0.1}],
            "sensitive",
        )
        self.assertEqual(choice["mode"], "shadow_only")
        self.assertIn("support", choice["reason"])
        category = calibrate.category_mode(["files", "email"], corpus.CATEGORIES)
        self.assertEqual(category["mode"], "shadow_only")
        self.assertIn("browsing", category["reason"])

    def test_unresolved_rows_and_the_frozen_margin(self):
        def unresolved(scores, evidence="verified"):
            return calibrate.resolve(
                target="access",
                classes=["ordinary", "sensitive", "unknown"],
                scores=scores,
                evidence=evidence,
                frozen_margin=0.1,
            )["reason"]

        self.assertEqual(unresolved([0.7, 0.2, 0.1], evidence="partial"), "missing_evidence")
        self.assertEqual(unresolved([0.2, 0.1, 0.7]), "unknown_class")
        self.assertEqual(unresolved([0.4, 0.45, 0.15]), "low_margin")
        # A lead that equals the frozen margin up to rounding is not a low margin, as in the host.
        self.assertLess(0.5 - 0.4, 0.1)
        self.assertIsNone(unresolved([0.4, 0.5, 0.1]))
        self.assertIsNone(unresolved([0.2, 0.7, 0.1]))
        self.assertEqual(unresolved([0.2, float("nan"), 0.8]), "invalid_scores")
        self.assertEqual(unresolved([0.2, 0.7, 0.4]), "invalid_scores")
        excluded = [
            {"predicted": "ordinary", "label": "sensitive", "margin": 0.01, "unresolved": None},
            {"predicted": "unknown", "label": "unknown", "margin": 0.1, "unresolved": "unknown_class"},
            {"predicted": "sensitive", "label": "sensitive", "margin": 0.05, "unresolved": "missing_evidence"},
        ]
        frozen = calibrate.freeze_margin(
            [
                {"predicted": "sensitive", "label": "sensitive", "margin": 0.2, "unresolved": None},
                {"predicted": "sensitive", "label": "sensitive", "margin": 0.5, "unresolved": None},
                *excluded,
            ]
        )
        self.assertAlmostEqual(frozen, 0.2)
        with self.assertRaisesRegex(ValueError, "could not freeze a margin on validation"):
            calibrate.freeze_margin(excluded)

    def test_reliability_bins_keep_sample_counts(self):
        bins = calibrate.reliability([0.05, 0.15, 0.95], [False, True, True])
        self.assertEqual(len(bins), 10)
        self.assertEqual(sum(item["count"] for item in bins), 3)
        self.assertEqual(bins[0]["count"], 1)
        self.assertEqual(bins[0]["positives"], 0)
        self.assertEqual(bins[-1]["count"], 1)
        self.assertEqual(bins[-1]["positives"], 1)


@unittest.skipUnless(HAS_CATBOOST, "catboost is installed in the training venv")
class CatBoostFit(unittest.TestCase):
    def test_saved_class_order_matches_the_model_and_scores_are_finite(self):
        labels = ("ordinary", "sensitive", "unknown")
        rows = []
        for index in range(12):
            rows.append(make_row(index, split="train" if index < 9 else "validation", access=labels[index % 3]))
        train_rows = [row for row in rows if row["split"] == "train"]
        val_rows = [row for row in rows if row["split"] == "validation"]
        params = {
            "iterations": 8,
            "depth": 2,
            "learning_rate": 0.1,
            "one_hot_max_size": 32,
            "thread_count": 1,
            "random_seed": 0,
        }
        model = train.fit_model(train_rows, val_rows, "access", params)
        again = train.fit_model(train_rows, val_rows, "access", params)
        order = [str(label) for label in model.classes_]
        self.assertEqual([str(label) for label in again.classes_], order)
        with tempfile.TemporaryDirectory() as directory:
            train.save_head(model, Path(directory))
            saved = json.loads((Path(directory) / "classes.json").read_text(encoding="utf-8"))
        self.assertEqual(saved, order)
        with self.assertRaisesRegex(ValueError, "class order"):
            train.assert_class_order(list(reversed(order)), order)
        first = train.predict_proba(model, val_rows)
        second = train.predict_proba(again, val_rows)
        train.assert_finite(first)
        for left, right in zip(first, second):
            for score, other in zip(left, right):
                self.assertLessEqual(abs(score - other), 1e-6)
            self.assertAlmostEqual(sum(left), 1, places=5)


class RunComparison(unittest.TestCase):
    def test_comparison_requires_matching_runs(self):
        sample = {
            "classes": ["no", "yes"],
            "best_iteration": 4,
            "probabilities": {"row": [0.25, 0.75]},
        }
        with tempfile.TemporaryDirectory() as directory:
            left, right = Path(directory) / "left", Path(directory) / "right"
            for run in (left, right):
                for target in corpus.TARGETS:
                    (run / target).mkdir(parents=True)
                    (run / target / "validation.json").write_text(json.dumps(sample))
            args = ["--compare", str(left), str(right)]
            train.main(args)
            for change, error in [
                ({"probabilities": {"row": [0.25, 0.75], "extra": [0.5, 0.5]}}, ValueError),
                ({"probabilities": {"row": [0.25]}}, ValueError),
                ({"probabilities": {"row": [float("nan"), 0.75]}}, ValueError),
                ({"probabilities": {"row": [0.5, 0.5]}}, SystemExit),
                ({"classes": ["yes", "no"]}, SystemExit),
                ({"best_iteration": 9}, SystemExit),
            ]:
                with self.subTest(change=change), self.assertRaises(error):
                    (right / "access" / "validation.json").write_text(json.dumps(sample | change))
                    train.main(args)

            config = Path(directory) / "experiment.json"
            config.write_text(json.dumps({"probability_parity_tolerance": 0}))
            changed = sample | {"probabilities": {"row": [0.25000001, 0.74999999]}}
            (right / "access" / "validation.json").write_text(json.dumps(changed))
            with self.assertRaises(SystemExit):
                train.main(args + ["--config", str(config)])
            train.main(args + ["--config", str(config), "--tolerance", "1e-6"])
            for change in [{"probabilities": {}}, {"classes": [], "probabilities": {"row": []}}]:
                for run in (left, right):
                    (run / "access" / "validation.json").write_text(json.dumps(sample | change))
                with self.subTest(change=change), self.assertRaises(ValueError):
                    train.main(args)
