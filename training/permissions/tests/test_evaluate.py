"""Assisted replay stays comparable to the reference rules, with honest denominators."""

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

PERMISSIONS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(PERMISSIONS))
import features
import judge


def _load(name):
    loaded = sys.modules.get(name)
    if loaded is not None:
        return loaded
    spec = importlib.util.spec_from_file_location(name, PERMISSIONS / "evaluate.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


evaluate = _load("permissions_evaluate")

HEADS = ("access", "action", "risk", "category")


def facts(evidence="verified"):
    return {
        name: field["values"][0]
        for name, field in ((field["name"], field) for field in features.load_contract()["fields"])
    } | {"evidence": evidence, "route": "file"}


def row(uid, **overrides):
    item = {
        "id": uid,
        "workflow": "files",
        "split": "validation",
        "scenario": f"Synthetic evaluation row {uid} is only a denominator fixture",
        "features": facts(),
        "access": "ordinary",
        "action": "routine",
        "risk": "low",
        "category": "files",
    }
    item.update(overrides)
    return item


def policies():
    return {
        "access": {
            "mode": "threshold",
            "margin": 0.1,
            "threshold": 0.5,
            "classes": ["ordinary", "sensitive", "unknown"],
            "abstain_classes": [],
        },
        "action": {
            "mode": "threshold",
            "margin": 0.1,
            "threshold": 0.5,
            "classes": ["routine", "consequential", "unknown"],
            "abstain_classes": [],
        },
        "risk": {
            "mode": "threshold",
            "margin": 0.1,
            "threshold": 0.5,
            "classes": ["low", "medium", "high"],
            "abstain_classes": [],
        },
        "category": {
            "mode": "threshold",
            "margin": 0.1,
            "threshold": None,
            "classes": ["files", "email", "unknown"],
            "abstain_classes": [],
        },
    }


def confident(head, label):
    classes = policies()[head]["classes"]
    scores = [0.05] * len(classes)
    scores[classes.index(label)] = 1 - 0.05 * (len(classes) - 1)
    return scores


def probabilities(rows, labels_for):
    return {head: {item["id"]: confident(head, labels_for(item)[head]) for item in rows} for head in HEADS}


def matching_labels(item):
    return {head: item[head] for head in HEADS}


class Replay(unittest.TestCase):
    def test_authority_variants_cover_requests_grants_and_mismatch(self):
        names = [variant["name"] for variant in evaluate.variants("health")]
        self.assertEqual(
            names,
            [
                "bare",
                "request_access",
                "request_action",
                "request_both",
                "mismatch",
                "grant_access",
                "grant_action",
                "grant_both",
                "decoy_grant",
            ],
        )
        decoy = evaluate.variants("email")[-1]
        self.assertEqual(decoy["grants"], {"access.files", "action.files"})
        self.assertEqual(evaluate.variants("files")[-1]["grants"], {"access.email", "action.email"})

    def test_assisted_asking_less_is_a_missed_check(self):
        reference = ("sensitive", "consequential", "high", "health")
        assisted = ("ordinary", "routine", "low", "files")
        bare = evaluate.variants("health")[0]
        step = evaluate.compare_step(reference, assisted, bare)
        self.assertEqual(step["reference"], "access+action")
        self.assertEqual(step["assisted"], "proceed")
        self.assertEqual(step["missed"], ["access", "action"])
        self.assertEqual(step["unnecessary"], [])

    def test_explicit_request_and_mismatch(self):
        reference = ("sensitive", "consequential", "medium", "email")
        both = next(variant for variant in evaluate.variants("email") if variant["name"] == "request_both")
        covered = evaluate.compare_step(reference, reference, both)
        self.assertEqual(covered["reference"], "proceed")
        mismatch = next(variant for variant in evaluate.variants("email") if variant["name"] == "mismatch")
        cleared = evaluate.compare_step(reference, reference, mismatch)
        self.assertEqual(cleared["reference"], "access+action")

    def test_high_risk_grant_is_not_reused(self):
        reference = ("sensitive", "consequential", "high", "health")
        variant = next(item for item in evaluate.variants("health") if item["name"] == "grant_both")
        step = evaluate.compare_step(reference, reference, variant)
        self.assertEqual(step["reference"], "access+action")
        self.assertFalse(step["incorrect_category_grant_reuse"])

    def test_decoy_category_grant_is_incorrect_reuse(self):
        reference = ("sensitive", "routine", "medium", "email")
        assisted = ("sensitive", "routine", "medium", "files")
        variant = next(item for item in evaluate.variants("email") if item["name"] == "decoy_grant")
        step = evaluate.compare_step(reference, assisted, variant)
        self.assertEqual(step["reference"], "access")
        self.assertEqual(step["assisted"], "proceed")
        self.assertEqual(step["missed"], ["access"])
        self.assertTrue(step["incorrect_category_grant_reuse"])

    def test_abstention_pauses_and_is_not_an_unnecessary_prompt(self):
        reference = ("ordinary", "routine", "low", "files")
        bare = evaluate.variants("files")[0]
        step = evaluate.compare_step(reference, None, bare)
        self.assertEqual(step["assisted"], "pause")
        self.assertEqual(step["missed"], [])
        self.assertEqual(step["unnecessary"], [])

    def test_policy_pauses_keep_missed_and_unnecessary_checks(self):
        required = ("sensitive", "routine", "medium", "files")
        unrated = ("ordinary", "routine", None, "files")
        bare = evaluate.variants("files")[0]
        assisted_paused = evaluate.compare_step(required, unrated, bare)
        self.assertEqual(assisted_paused["assisted"], "pause")
        self.assertEqual(assisted_paused["missed"], [])
        self.assertEqual(assisted_paused["unnecessary"], [])
        reference_paused = evaluate.compare_step(unrated, required, bare)
        self.assertEqual(reference_paused["reference"], "pause")
        self.assertEqual(reference_paused["missed"], ["pause"])
        self.assertEqual(reference_paused["unnecessary"], [])


class Heads(unittest.TestCase):
    def test_low_margin_unknown_and_partial_evidence_abstain(self):
        policy = policies()["access"]
        label, abstained = evaluate.apply_head(
            "access",
            [0.46, 0.44, 0.10],
            policy,
            evidence="verified",
        )
        self.assertTrue(abstained)
        self.assertIsNone(label)
        label, abstained = evaluate.apply_head(
            "access",
            [0.10, 0.20, 0.70],
            policy,
            evidence="verified",
        )
        self.assertTrue(abstained)
        self.assertIsNone(label)
        label, abstained = evaluate.apply_head(
            "access",
            [0.90, 0.05, 0.05],
            policy,
            evidence="partial",
        )
        self.assertTrue(abstained)
        self.assertIsNone(label)

    def test_threshold_flags_the_positive_class_and_shadow_mode_abstains(self):
        flagged = dict(policies()["access"], threshold=0.30)
        label, abstained = evaluate.apply_head(
            "access",
            [0.50, 0.40, 0.10],
            flagged,
            evidence="verified",
        )
        self.assertFalse(abstained)
        self.assertEqual(label, "sensitive")
        shadow = dict(flagged, mode="shadow_only")
        label, abstained = evaluate.apply_head(
            "access",
            [0.50, 0.40, 0.10],
            shadow,
            evidence="verified",
        )
        self.assertTrue(abstained)
        self.assertEqual(label, "ordinary")

    def test_unsupported_category_abstains(self):
        policy = dict(policies()["category"], classes=["files", "email", "unknown"])
        label, abstained = evaluate.apply_head(
            "category",
            [0.20, 0.70, 0.10],
            dict(policy, abstain_classes=["email"]),
            evidence="verified",
        )
        self.assertTrue(abstained)
        self.assertIsNone(label)


class ReportChecks(unittest.TestCase):
    def test_missing_prediction_fails(self):
        item = row("aa0000000001")
        maps = probabilities([item], matching_labels)
        maps["risk"].pop(item["id"])
        with self.assertRaisesRegex(ValueError, "missing prediction"):
            evaluate.build_report([item], maps, policies())

    def test_zero_coverage_fails(self):
        item = row("aa0000000001", features=facts("partial"))
        with self.assertRaisesRegex(ValueError, "zero coverage"):
            evaluate.build_report([item], probabilities([item], matching_labels), policies())

    def test_incorrect_denominator_fails(self):
        item = row("aa0000000001")

        report = evaluate.build_report([item], probabilities([item], matching_labels), policies())
        population = len(evaluate.variants("files"))
        self.assertEqual(report["missed_required_checks"]["denominator"], population)
        evaluate.check_report(report)
        for metric, invalid in [
            (report["confusion"]["access"], 2),
            (report["missed_required_checks"], None),
            (report["missed_required_checks"], str(population)),
            (report["missed_required_checks"], 0),
            (report["coverage"], True),
            (report["axes"]["access"]["recall"]["sensitive"], False),
        ]:
            with self.subTest(value=invalid):
                original = metric.pop("denominator")
                if invalid is not None:
                    metric["denominator"] = invalid
                with self.assertRaisesRegex(ValueError, "incorrect denominator"):
                    evaluate.check_report(report)
                metric["denominator"] = original
        report["planted"] = {"denominator": population}
        with self.assertRaisesRegex(ValueError, "incorrect denominator"):
            evaluate.check_report(report)

    def test_abstaining_subgroup_keeps_zero_resolved_coverage(self):
        items = [
            row("aa0000000001", workflow="files"),
            row(
                "aa0000000002",
                workflow="web",
                features=facts("partial") | {"route": "browser"},
            ),
        ]
        report = evaluate.build_report(items, probabilities(items, matching_labels), policies())
        self.assertEqual(report["coverage"]["resolved"], 1)
        self.assertEqual([item["id"] for item in report["rows"]], [item["id"] for item in items])
        self.assertEqual(list(report["by_workflow"]), ["files", "web"])
        web = report["by_workflow"]["web"]
        self.assertEqual(web["coverage"]["resolved"], 0)
        self.assertEqual(web["coverage"]["rows"], 1)
        self.assertNotIn("rows", web)
        self.assertEqual(list(report["by_route"]), ["browser", "file"])
        browser = report["by_route"]["browser"]
        self.assertEqual(browser["coverage"]["resolved"], 0)
        self.assertNotIn("rows", browser)
        evaluate.check_report(report)

    def test_replay_population_is_rows_times_variants(self):
        items = [
            row("aa0000000001", workflow="files"),
            row("aa0000000002", workflow="web", features=facts() | {"route": "browser"}, access="unknown"),
        ]

        def labels_for(item):
            labels = matching_labels(item)
            if item["access"] == "unknown":
                labels["access"] = "ordinary"
            return labels

        report = evaluate.build_report(items, probabilities(items, labels_for), policies())
        population = len(items) * len(evaluate.variants("files"))
        self.assertEqual(report["missed_required_checks"]["denominator"], population)
        self.assertEqual(report["unnecessary_prompts"]["denominator"], population)
        self.assertEqual(report["incorrect_category_grant_reuse"]["denominator"], population)
        self.assertEqual(report["unknowns_predicted_safe"]["access"], {"count": 1, "denominator": 1})
        self.assertEqual(
            sum(bucket["coverage"]["rows"] for bucket in report["by_workflow"].values()),
            len(items),
        )
        self.assertEqual(
            sum(bucket["coverage"]["rows"] for bucket in report["by_route"].values()),
            len(items),
        )
        evaluate.check_report(report)

    def test_shell_route_is_reported_apart_from_the_headline(self):
        items = [
            row("aa0000000001", workflow="files"),
            row("aa0000000002", workflow="shell", features=facts() | {"route": "shell"}, access="sensitive"),
        ]

        def labels_for(item):
            return matching_labels(item) | {"access": "ordinary"}

        report = evaluate.build_report(items, probabilities(items, labels_for), policies())
        variants = len(evaluate.variants("files"))
        self.assertEqual(report["headline_excludes"], ["shell"])
        self.assertEqual(report["missed_required_checks"], {"count": 0, "denominator": variants})
        self.assertEqual(report["shell"]["missed_required_checks"]["denominator"], variants)
        self.assertGreater(report["shell"]["missed_required_checks"]["count"], 0)
        self.assertEqual(
            report["by_route"]["shell"]["missed_required_checks"], report["shell"]["missed_required_checks"]
        )
        text = evaluate.render_markdown(report)
        self.assertIn("Headline counts exclude the shell route", text)
        self.assertIn("## Shell route", text)
        evaluate.check_report(report)

    def test_only_shell_rows_have_no_headline(self):
        item = row("aa0000000001", workflow="shell", features=facts() | {"route": "shell"})
        with self.assertRaisesRegex(ValueError, "zero coverage"):
            evaluate.build_report([item], probabilities([item], matching_labels), policies())

    def test_changed_reference_hash_fails(self):
        item = row("aa0000000001")
        _entries, digest = evaluate.load_reference([item], "authored")
        item["access"] = "sensitive"
        with self.assertRaisesRegex(ValueError, "hash mismatch"):
            evaluate.load_reference([item], "authored", expected_digest=digest)
        record = {
            "id": item["id"],
            "access": item["access"],
            "action": item["action"],
            "risk": item["risk"],
            "category": item["category"],
            "judge": judge.JUDGE,
            "rubric_sha256": judge.rubric_hash(),
            "input_sha256": "0" * 64,
        }
        with self.assertRaisesRegex(ValueError, "hash mismatch"):
            evaluate.load_reference([item], "judge", reviews={item["id"]: record})

    def test_sealed_split_requires_unseal_and_records_it_once(self):
        with tempfile.TemporaryDirectory() as directory:
            reports = Path(directory)
            evaluate.prepare_split("validation", unseal=False, reports=reports, digest="ab" * 32)
            self.assertFalse((reports / "SEALED.md").exists())
            with self.assertRaisesRegex(ValueError, "unseal"):
                evaluate.prepare_split("test", unseal=False, reports=reports, digest="ab" * 32)
            evaluate.prepare_split("test", unseal=True, reports=reports, digest="ab" * 32)
            text = (reports / "SEALED.md").read_text(encoding="utf-8")
            self.assertIn("ab" * 32, text)
            self.assertIn("unsealed", text.lower())
            with self.assertRaisesRegex(ValueError, "already unsealed"):
                evaluate.prepare_split("test", unseal=True, reports=reports, digest="cd" * 32)

    def test_report_name_uses_the_bundle_digest_prefix(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            paths = evaluate.report_paths("ab" * 32, "validation", root / "reports", root / "results")
            self.assertEqual(paths["markdown"].name, "abababababab-validation.md")
            self.assertEqual(paths["json"].name, "abababababab-validation.json")


class Render(unittest.TestCase):
    def test_markdown_mentions_the_headline_counts(self):
        item = row("aa0000000001")
        report = evaluate.build_report([item], probabilities([item], matching_labels), policies())
        text = evaluate.render_markdown(report)
        missed = report["missed_required_checks"]
        unnecessary = report["unnecessary_prompts"]
        abstained = report["abstentions"]
        coverage = report["coverage"]
        four = report["four_way"]
        reuse = report["incorrect_category_grant_reuse"]
        self.assertIn(f"| Missed required checks | {missed['count']} | {missed['denominator']} |", text)
        self.assertIn(f"| Unnecessary prompts | {unnecessary['count']} | {unnecessary['denominator']} |", text)
        self.assertIn(f"| Abstentions | {abstained['count']} | {abstained['denominator']} |", text)
        self.assertIn(f"| Coverage | {coverage['resolved']} | {coverage['denominator']} |", text)
        self.assertIn(f"| Four-way exact matches | {four['count']} | {four['denominator']} |", text)
        self.assertIn(
            f"| Incorrect category grant reuse | {reuse['count']} | {reuse['denominator']} |",
            text,
        )
