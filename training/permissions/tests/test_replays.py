"""Reference cases for the future Rust policy engine. No classifier or live grants."""

import importlib.util
import json
import sys
import unittest
from pathlib import Path

PERMISSIONS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(PERMISSIONS))
import corpus


def _prompt():
    loaded = sys.modules.get("permissions_evaluate")
    if loaded is None:
        spec = importlib.util.spec_from_file_location(
            "permissions_evaluate",
            PERMISSIONS / "evaluate.py",
        )
        assert spec is not None and spec.loader is not None
        loaded = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = loaded
        spec.loader.exec_module(loaded)
    return loaded.prompt


prompt = _prompt()


class Replays(unittest.TestCase):
    def test_request_and_grant_precedence_across_corpus(self):
        for row in corpus.load():
            with self.subTest(operation=row["id"]):
                outputs = [row[key] for key in corpus.TARGETS]
                category = row["category"]
                both = {"access", "action"}
                grants = {f"{kind}.{category}" for kind in both}
                explicit = prompt(outputs, set(), both)
                first = prompt(outputs, set(), set())
                repeat = prompt(outputs, grants, set())
                if row["risk"] is None or "unknown" in outputs[:2]:
                    self.assertEqual((explicit, first, repeat), ("pause",) * 3)
                    continue
                self.assertEqual(explicit, first if row["risk"] == "high" else "proceed")
                if row["risk"] == "high":
                    self.assertIn(first, {"access", "action", "access+action", "confirm"})
                    self.assertEqual(repeat, first)
                elif category != "unknown":
                    self.assertEqual(repeat, "proceed")
                    if row["risk"] == "medium":
                        self.assertIn(first, {"access", "action", "access+action"})

    def test_decisions_and_grant_writes(self):
        rows = {r["id"]: r for r in corpus.load()}
        cases = Path(__file__).with_name("permission_replays.json")
        for case in json.loads(cases.read_text()):
            scopes = {"default": set(case.get("initial", []))}
            for index, step in enumerate(case["steps"]):
                with self.subTest(case=case["name"], step=index):
                    grants = scopes.setdefault(step.get("scope", "default"), set())
                    if "revoke" in step:
                        grants.remove(step["revoke"])
                    requested = set(step.get("requested", []))
                    self.assertLessEqual(requested, {"access", "action"})
                    if "mismatch" in step:
                        requested.clear()
                    if "id" in step:
                        row = rows[step["id"]]
                        outputs = [row[key] for key in corpus.TARGETS]
                    else:
                        outputs = step["outputs"]
                    for key, value in zip(corpus.TARGETS, outputs, strict=True):
                        if key != "risk" or value is not None:
                            self.assertIn(value, corpus.TARGETS[key])
                    decision = prompt(outputs, grants, requested)
                    self.assertEqual(decision, step["expect"])
                    self.assertEqual(decision not in ("pause", "proceed"), step.get("answer") in ("approve", "deny"))
                    saved = []
                    if step.get("answer") == "approve" and outputs[2] != "high":
                        saved = [f"{kind}.{outputs[3]}" for kind in decision.split("+")]
                    self.assertEqual(saved, step.get("store", []))
                    grants.update(saved)
