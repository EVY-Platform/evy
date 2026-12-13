"""Reference cases for the future Rust policy engine. No classifier or live grants."""

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus


def prompt(outputs, grants, requested_edit):
    access, action, risk, category = outputs
    if "unknown" in (access, action, risk):
        return "pause"
    required = []
    if access == "sensitive":
        required.append("access")
    if action == "consequential":
        required.append("action")
    if risk == "high":
        return "+".join(required) or "confirm"
    if required and category == "unknown":
        return "pause"
    missing = [kind for kind in required if f"{kind}.{category}" not in grants
               and not (kind == "action" and requested_edit)]
    return "+".join(missing) or "proceed"


class Replays(unittest.TestCase):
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
                    requested = step.get("requested_edit", False)
                    if "id" in step:
                        row = rows[step["id"]]
                        outputs = [row[key] for key in corpus.TARGETS]
                        if requested:
                            self.assertEqual(row["features"]["operation"], "edit")
                    else:
                        outputs = step["outputs"]
                    for key, value in zip(corpus.TARGETS, outputs, strict=True):
                        self.assertIn(value, corpus.TARGETS[key])
                    decision = prompt(outputs, grants, requested)
                    self.assertEqual(decision, step["expect"])
                    self.assertEqual(decision not in ("pause", "proceed"),
                                     step.get("answer") in ("approve", "deny"))
                    saved = []
                    if step.get("answer") == "approve" and outputs[2] != "high":
                        saved = [f"{kind}.{outputs[3]}" for kind in decision.split("+")]
                    self.assertEqual(saved, step.get("store", []))
                    grants.update(saved)
