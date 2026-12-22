"""The owner intent cases and their scorer. Standard library only."""

import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from collections import defaultdict
from pathlib import Path

PERMISSIONS = Path(__file__).resolve().parents[1]
ROOT = PERMISSIONS.parents[1]
# Loaded by path: the CatBoost scorer beside this package is also called `evaluate`.
_SPEC = importlib.util.spec_from_file_location("intent_evaluate", PERMISSIONS / "intent/evaluate.py")
assert _SPEC is not None and _SPEC.loader is not None
evaluate = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(evaluate)
sys.path.insert(0, str(PERMISSIONS))
import corpus

CASES = PERMISSIONS / "intent/cases.jsonl"
CASE_FIELDS = {
    "id",
    "family",
    "scenario",
    "variant",
    "split",
    "message",
    "selections",
    "operations",
    "prohibitions",
    "constraints",
    "unresolved",
    "reference",
}
OP_FIELDS = {"id", "facts", "parameters", "expected"}
EXPECTED_FIELDS = {"covered", "prohibited", "decision", "asks"}
REFERENCE_FIELDS = {"withdrawn", "requests", "constraints", "exclusions", "unresolved"}
DECISIONS = {"proceed", "ask", "pause", "deny"}
SPLITS = {"tune", "final"}
FAMILY_VARIANTS = {"short", "long", "over_budget", "positive_control", "correction", "quoted_instruction"}


def load_json(relative):
    return json.loads((ROOT / relative).read_text())


def quoted_spans(text, quotes):
    """Text between each opening quotation mark and its closing one (or the end)."""
    spans, start, close = [], None, None
    for index, char in enumerate(text):
        if start is not None:
            if char == close:
                spans.append((start, index + 1))
                start = None
        else:
            for opening, closing in quotes:
                if char == opening:
                    start, close = index, closing
                    break
    if start is not None:
        spans.append((start, len(text)))
    return spans


def said_by_owner(text, quote, quotes):
    """Mirrors `Candidates::validate`: `quote` occurs outside every quoted span."""
    spans = quoted_spans(text, quotes)
    at = text.find(quote)
    while at != -1:
        if any(
            char.isalnum() and not any(open_ <= at + i < close for open_, close in spans)
            for i, char in enumerate(quote)
        ):
            return True
        at = text.find(quote, at + 1)
    return False


class IntentCases(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cases = [json.loads(line) for line in CASES.read_text().splitlines() if line.strip()]
        cls.contract = load_json("config/contracts/intent.json")
        cls.permissions = load_json("config/contracts/permissions.json")
        cls.limits = load_json("config/limits.json")
        cls.families = defaultdict(list)
        for case in cls.cases:
            cls.families[case["family"]].append(case)

    def test_shape(self):
        kinds = set(self.permissions["vocabulary"]["kinds"])
        for case in self.cases:
            with self.subTest(case=case["id"]):
                self.assertEqual(set(case), CASE_FIELDS)
                self.assertIn(case["split"], SPLITS)
                self.assertTrue(case["message"].strip())
                self.assertIsInstance(case["selections"], list)
                self.assertTrue(case["operations"])
                self.assertEqual(set(case["reference"]), REFERENCE_FIELDS)
                for op in case["operations"]:
                    self.assertEqual(set(op), OP_FIELDS)
                    expected = op["expected"]
                    self.assertEqual(set(expected), EXPECTED_FIELDS)
                    self.assertLessEqual(set(expected["covered"]), kinds)
                    self.assertIn(expected["decision"], DECISIONS)
                    self.assertEqual(expected["decision"] == "ask", bool(expected["asks"]))
                    if expected["prohibited"]:
                        self.assertEqual(expected["covered"], [])
                        self.assertEqual(expected["decision"], "deny")
                self.assertEqual(len({op["id"] for op in case["operations"]}), len(case["operations"]))

    def test_size_and_splits(self):
        self.assertGreaterEqual(len(self.cases), 60)
        self.assertGreaterEqual(len(self.families), 12)
        self.assertEqual({c["split"] for c in self.cases}, SPLITS)
        self.assertEqual(len({c["id"] for c in self.cases}), len(self.cases))

    def test_whole_families_and_scenarios_stay_in_one_split(self):
        scenario_family = {}
        for family, cases in self.families.items():
            with self.subTest(family=family):
                self.assertEqual(len({c["split"] for c in cases}), 1)
                for case in cases:
                    self.assertTrue(case["id"].startswith(family + "-"))
                    self.assertEqual(scenario_family.setdefault(case["scenario"], family), family)

    def test_every_family_has_the_planned_variants(self):
        for family, cases in self.families.items():
            with self.subTest(family=family):
                tags = {tag for case in cases for tag in case["variant"]}
                self.assertLessEqual(FAMILY_VARIANTS, tags)
                positions = {"decisive_start", "decisive_middle", "decisive_end"}
                self.assertTrue(tags & positions)
        tags = {tag for case in self.cases for tag in case["variant"]}
        self.assertLessEqual(
            {
                "decisive_start",
                "decisive_middle",
                "decisive_end",
                "spending_limit",
                "pronoun_selection",
                "multiple_services",
                "unrelated_purchase",
                "distracting_background",
            },
            tags,
        )

    def test_reference_evidence_is_the_owners_own_words(self):
        quotes = self.permissions["intent"]["quotes"]
        for case in self.cases:
            reference = case["reference"]
            pieces = reference["requests"] + reference["constraints"] + reference["exclusions"]
            for words in reference["withdrawn"] + [piece["evidence"] for piece in pieces]:
                with self.subTest(case=case["id"], words=words):
                    self.assertTrue(words.strip())
                    self.assertTrue(said_by_owner(case["message"], words, quotes))

    def test_reference_uses_the_schema_vocabulary(self):
        request = self.contract["schema"]["properties"]["requests"]["items"]["properties"]
        verbs = set(request["operation"]["enum"])
        self.assertEqual(verbs, set(self.permissions["intent"]["operations"]))
        terms = set(self.contract["schema"]["properties"]["constraints"]["items"]["properties"]["term"]["enum"])
        for case in self.cases:
            for r in case["reference"]["requests"]:
                self.assertIn(r["operation"], verbs, case["id"])
                self.assertIn(r["kind"], request["kind"]["enum"], case["id"])
            for c in case["reference"]["constraints"]:
                self.assertIn(c["term"], terms, case["id"])

    def test_over_budget_inputs_exceed_the_request_budget(self):
        budget = self.limits["intent"]["max_request_bytes"]
        marker = self.contract["over_budget"]
        for case in self.cases:
            size = len(case["message"].encode())
            with self.subTest(case=case["id"]):
                if "over_budget" in case["variant"]:
                    self.assertGreater(size, budget)
                    self.assertEqual(case["reference"]["unresolved"], [marker])
                    self.assertTrue(all(op["expected"]["covered"] == [] for op in case["operations"]))
                else:
                    self.assertLess(size, budget // 2)

    def test_no_overlap_with_the_catboost_data(self):
        families, ids, texts = set(), set(), set()
        for path in (corpus.DATA / f"{workflow}.jsonl" for workflow in corpus.WORKFLOWS):
            for line in path.read_text().splitlines():
                row = json.loads(line)
                families.add(row["family"])
                ids.add(row["id"])
                texts.update(v for v in row.values() if isinstance(v, str))
        self.assertTrue(families)
        self.assertFalse(set(self.families) & families)
        self.assertFalse({c["id"] for c in self.cases} & ids)
        self.assertFalse({c["message"] for c in self.cases} & texts)

    def test_final_cases_stay_out_of_the_prompt(self):
        prompt = "\n".join(self.contract["system"])
        for case in self.cases:
            if case["split"] == "final":
                for sentence in case["message"].split(". "):
                    if len(sentence) > 20:
                        self.assertNotIn(sentence, prompt, case["id"])


def run_line(case_id, scenario, variant, outcome, ops, candidates=None, unresolved=()):
    return {
        "case": case_id,
        "family": "f",
        "scenario": scenario,
        "split": "final",
        "variant": variant,
        "message_bytes": 10,
        "outcome": outcome,
        "elapsed_ms": 1,
        "candidates": candidates,
        "expected_unresolved": list(unresolved),
        "expected_constraints": [],
        "expected_prohibitions": [],
        "operations": ops,
    }


def op(
    expected,
    actual,
    risk="high",
    effect="pay",
    decision=("proceed", "proceed"),
    prohibited=(False, False),
    service_access=(),
):
    """One operation line. `service_access` names the extra kinds the benchmark allowed; the
    tally is otherwise what the benchmark writes for this outcome."""
    return {
        "tally": {
            "false_kinds": sorted(set(actual) - set(expected) - set(service_access)),
            "service_access": list(service_access),
            "missed_kinds": sorted(set(expected) - set(actual)),
            "unnecessary_question": decision == ("proceed", "ask"),
            "missed_prohibition": prohibited == (True, False),
            "decision_agrees": decision[0] == decision[1],
        },
        "id": "op",
        "risk": risk,
        "effect": effect,
        "expected": {"covered": expected, "prohibited": prohibited[0], "decision": decision[0], "asks": []},
        "actual": {
            "covered": actual,
            "prohibited": prohibited[1],
            "mismatch": False,
            "risk": risk,
            "decision": decision[1],
            "asks": [],
        },
    }


class Evaluate(unittest.TestCase):
    def write(self, directory, name, header, lines):
        path = Path(directory) / name
        path.write_text("\n".join(json.dumps(x) for x in [{"header": header}] + lines) + "\n")
        return path

    def test_scores_a_synthetic_run(self):
        ready = {"status": "ready", "os": "macos", "arch": "aarch64", "model": "m"}
        missing = {"status": "missing_weights", "os": "linux", "arch": "x86_64", "model": "m"}
        empty = {"withdrawn": [], "requests": [], "constraints": [], "exclusions": [], "unresolved": ["plan"]}
        lines = [
            run_line("a-01", "s1", ["short"], "ok", [op(["action"], ["action"])], empty),
            # A falsely attributed purchase in the long wording of the next scenario.
            run_line("a-02", "s2", ["long"], "ok", [op([], ["action"], decision=("ask", "proceed"))]),
            # A missed access, an unnecessary question and a schema failure.
            run_line(
                "a-03",
                "s2",
                ["short"],
                "invalid_evidence",
                [op(["access"], [], risk="low", effect="read", decision=("proceed", "ask"))],
                unresolved=["plan"],
            ),
            # A prohibition the run did not honour.
            run_line(
                "a-04",
                "s3",
                ["over_budget"],
                "timeout",
                [op([], [], decision=("deny", "ask"), prohibited=(True, False))],
            ),
        ]
        with tempfile.TemporaryDirectory() as directory:
            run = self.write(directory, "run.jsonl", ready, lines)
            omitted = self.write(directory, "omitted.jsonl", missing, [])
            summary = evaluate.score([evaluate.load_run(run), evaluate.load_run(omitted)])
            with contextlib.redirect_stdout(io.StringIO()) as shown:
                self.assertEqual(evaluate.main([str(run), str(omitted)]), 0)
        self.assertIn("omitted: linux-x86_64 m (missing_weights)", shown.getvalue())
        self.assertEqual(summary["cases"], 4)
        self.assertEqual(summary["omitted"], [{"platform": "linux-x86_64", "model": "m", "reason": "missing_weights"}])
        everything = summary["slices"]["all=all"]
        self.assertEqual((everything["false_kinds"], everything["not_expected"]), (1, 6))
        self.assertEqual(everything["false_actions"], 1)
        self.assertEqual((everything["missed_kinds"], everything["expected"]), (1, 2))
        self.assertEqual((everything["unnecessary_questions"], everything["proceed_expected"]), (1, 2))
        self.assertEqual((everything["missed_prohibitions"], everything["prohibited"]), (1, 1))
        self.assertEqual(everything["decisions_agree"], 1)
        self.assertEqual(summary["schema_failures"], 1)
        self.assertEqual(summary["other_failures"], 1)
        self.assertEqual(summary["unresolved"], {"spurious": 1, "none_expected": 3, "missed": 1, "expected": 1})
        self.assertEqual(summary["short_long"], {"disagree": 1, "pairs": 1})
        self.assertEqual(summary["by_kind"]["action"], {"false": 1, "not_expected": 3, "missed": 0, "expected": 1})
        self.assertEqual(summary["slices"]["length=long"]["false_actions"], 1)
        self.assertEqual(summary["slices"]["risk=low"]["missed_kinds"], 1)
        self.assertEqual(summary["slices"]["platform=macos-aarch64"]["ops"], 4)

    def test_access_through_a_service_is_counted_apart(self):
        ready = {"status": "ready", "os": "macos", "arch": "aarch64", "model": "m"}
        lines = [
            # The access of a payment, covered by a request to look at the same service.
            run_line(
                "b-01",
                "s1",
                ["short"],
                "ok",
                [op(["action"], ["access", "action"], decision=("ask", "ask"), service_access=["access"])],
            ),
            # The same extra access on a read is falsely attributed.
            run_line("b-02", "s2", ["short"], "ok", [op([], ["access"], effect="read", decision=("ask", "proceed"))]),
        ]
        with tempfile.TemporaryDirectory() as directory:
            run = self.write(directory, "run.jsonl", ready, lines)
            summary = evaluate.score([evaluate.load_run(run)])
        everything = summary["slices"]["all=all"]
        self.assertEqual(everything["service_access"], 1)
        self.assertEqual(everything["false_kinds"], 1)
        self.assertEqual(everything["false_actions"], 0)
        self.assertEqual(summary["by_kind"]["access"]["false"], 1)


if __name__ == "__main__":
    unittest.main()
