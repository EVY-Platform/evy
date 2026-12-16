"""The shipped bundle reloads to the same probabilities, contracts and thresholds."""

import hashlib
import importlib.util
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus
import export
import features

ROOT = Path(__file__).resolve().parents[1]
HAS_CATBOOST = importlib.util.find_spec("catboost") is not None
HEADS = ("access", "action", "risk", "category")


def _sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def _write_json(path, document):
    path.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def _manifest(bundle):
    return json.loads((Path(bundle) / "manifest.json").read_text(encoding="utf-8"))


def _save_manifest(bundle, document):
    _write_json(Path(bundle) / "manifest.json", document)


class DevelopmentRows(unittest.TestCase):
    def test_golden_sources_exclude_calibration_and_sealed_test(self):
        selected = export.development_rows()
        self.assertTrue(selected)
        self.assertTrue(all(row["split"] in {"train", "validation"} for row in selected))
        self.assertFalse(any(row["split"] in {"calibration", "test"} for row in selected))
        self.assertEqual([row["id"] for row in selected], sorted(row["id"] for row in selected))


@unittest.skipUnless(HAS_CATBOOST, "catboost is installed in the training venv")
class BundleRoundTrip(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        import train

        cls.temporary = tempfile.TemporaryDirectory()
        root = Path(cls.temporary.name)
        run = root / "run"
        labels = {
            "access": corpus.ACCESS,
            "action": corpus.ACTION,
            "risk": corpus.RISKS,
            "category": corpus.CATEGORIES[:3],
        }
        params = {
            "iterations": 6,
            "depth": 2,
            "learning_rate": 0.1,
            "one_hot_max_size": 32,
            "thread_count": 1,
            "random_seed": 0,
        }
        values = {field["name"]: list(field["values"]) for field in features.load_contract()["fields"]}
        rows = []
        for index in range(12):
            facts = {name: choices[index % len(choices)] for name, choices in values.items()}
            facts["evidence"] = "verified"
            row = {
                "id": f"ee{index:010x}",
                "workflow": "files",
                "family": f"export-family-{index}",
                "group": f"export-group-{index}",
                "service": f"ExportService{index}",
                "origin": "authored",
                "scenario": f"Export fixture {index} keeps a unique scenario sentence",
                "features": facts,
                "basis": "proposed",
                "split": "train" if index < 9 else "validation",
                "access": labels["access"][index % 3],
                "action": labels["action"][index % 3],
                "risk": labels["risk"][index % 3],
                "category": labels["category"][index % 3],
            }
            rows.append(row)
        for target in HEADS:
            train_rows = [row for row in rows if row["split"] == "train"]
            val_rows = [row for row in rows if row["split"] == "validation"]
            model = train.fit_model(train_rows, val_rows, target, params)
            train.save_head(model, run / target)
            _write_json(
                run / target / "calibration.json",
                {
                    "frozen_margin": 0.05,
                    "mode": "shadow_only" if target == "category" else "threshold",
                    "threshold": None if target == "category" else 0.4,
                    "abstain_classes": ["browsing"] if target == "category" else [],
                },
            )
        cls.bundle = root / "bundle"
        export.export_bundle(run, cls.bundle)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def setUp(self):
        self.copy_root = tempfile.TemporaryDirectory()
        self.bundle = Path(self.copy_root.name) / "bundle"
        shutil.copytree(self.__class__.bundle, self.bundle)

    def tearDown(self):
        self.copy_root.cleanup()

    def test_verify_accepts_a_fresh_bundle(self):
        summary = export.verify(self.__class__.bundle)
        self.assertEqual(summary["heads"], list(HEADS))
        manifest = _manifest(self.__class__.bundle)
        names = [head["name"] for head in manifest["heads"]]
        self.assertEqual(names, list(HEADS))
        self.assertEqual(
            [item["name"] for item in manifest["features"]],
            list(features.COLUMNS),
        )
        self.assertTrue(all(item["type"] == "categorical" for item in manifest["features"]))
        sources = {item["source"] for item in manifest["golden"]}
        self.assertTrue(sources <= {"train", "validation", "fixture"})
        golden_ids = {item["id"] for item in manifest["golden"]}
        test_ids = {row["id"] for row in corpus.load() if row["split"] == "test"}
        self.assertTrue(golden_ids.isdisjoint(test_ids))
        self.assertTrue(any(item["id"].startswith("fixture:") for item in manifest["golden"]))
        for head in manifest["heads"]:
            self.assertEqual(head["mode"] in {"threshold", "shadow_only"}, True)
            self.assertTrue((self.__class__.bundle / f"{head['name']}.cbm").is_file())

    def test_swapped_heads_fail(self):
        access = self.bundle / "access.cbm"
        action = self.bundle / "action.cbm"
        swapped = self.bundle / "swapped.cbm"
        access.rename(swapped)
        action.rename(access)
        swapped.rename(action)
        manifest = _manifest(self.bundle)
        for head in manifest["heads"]:
            if head["name"] in {"access", "action"}:
                head["model_sha256"] = _sha256(self.bundle / f"{head['name']}.cbm")
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "swapped head"):
            export.verify(self.bundle)

    def test_invalid_checksum_fails(self):
        manifest = _manifest(self.bundle)
        manifest["heads"][0]["model_sha256"] = "0" * 64
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "checksum"):
            export.verify(self.bundle)

    def test_stale_contract_version_fails(self):
        manifest = _manifest(self.bundle)
        manifest["contracts"]["features"]["version"] = 99
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "stale contract"):
            export.verify(self.bundle)

    def test_stale_contract_hash_fails(self):
        manifest = _manifest(self.bundle)
        manifest["contracts"]["policy"]["sha256"] = "0" * 64
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "stale contract"):
            export.verify(self.bundle)

    def test_feature_dimension_mismatch_fails(self):
        manifest = _manifest(self.bundle)
        manifest["features"] = manifest["features"][:-1]
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "feature dimension"):
            export.verify(self.bundle)

    def test_unknown_enum_fails(self):
        manifest = _manifest(self.bundle)
        manifest["golden"][0]["vector"][0] = "not_a_route"
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "unknown enum"):
            export.verify(self.bundle)

    def test_altered_threshold_fails(self):
        manifest = _manifest(self.bundle)
        for head in manifest["heads"]:
            if head["name"] == "access":
                head["threshold"] = 0.99
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "threshold"):
            export.verify(self.bundle)

    def test_category_is_calibrated_by_its_margin_alone(self):
        manifest = _manifest(self.bundle)
        for head in manifest["heads"]:
            if head["name"] == "category":
                head["mode"] = "threshold"
                head["abstain_classes"] = []
        manifest["policy_sha256"] = export.policy_sha256(manifest["heads"])
        _save_manifest(self.bundle, manifest)
        export.verify(self.bundle)
        for head in manifest["heads"]:
            if head["name"] == "category":
                head["threshold"] = 0.5
        manifest["policy_sha256"] = export.policy_sha256(manifest["heads"])
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "threshold"):
            export.verify(self.bundle)

    def test_validation_golden_set_leaves_out_train_rows(self):
        run = Path(self.copy_root.name) / "run"
        out = Path(self.copy_root.name) / "small"
        shutil.copytree(Path(self.__class__.temporary.name) / "run", run)
        export.export_bundle(run, out, golden="validation")
        sources = {item["source"] for item in _manifest(out)["golden"]}
        self.assertEqual(sources, {"validation", "fixture"})
        export.verify(out)

    def test_golden_vectors_that_do_not_reproduce_fail(self):
        manifest = _manifest(self.bundle)
        manifest["golden"][0]["probabilities"]["access"][0] += 0.25
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "golden"):
            export.verify(self.bundle)

    def test_sealed_test_row_in_the_bundle_fails(self):
        manifest = _manifest(self.bundle)
        leaked = dict(manifest["golden"][0])
        leaked["id"] = next(row["id"] for row in corpus.load() if row["split"] == "test")
        leaked["source"] = "test"
        manifest["golden"].append(leaked)
        _save_manifest(self.bundle, manifest)
        with self.assertRaisesRegex(ValueError, "sealed test"):
            export.verify(self.bundle)


@unittest.skipUnless(HAS_CATBOOST, "catboost is installed in the training venv")
class TrackedBundle(unittest.TestCase):
    def test_tracked_bundle_is_the_pinned_one_and_reloads(self):
        bundle = features.REPO / "config" / "classifier" / "bundle"
        pin = json.loads(
            (features.REPO / "config" / "contracts" / "permission-classifier.json").read_text(encoding="utf-8")
        )["manifest_sha256"]
        self.assertEqual(_sha256(bundle / "manifest.json"), pin)
        summary = export.verify(bundle)
        self.assertEqual(summary["heads"], list(HEADS))
