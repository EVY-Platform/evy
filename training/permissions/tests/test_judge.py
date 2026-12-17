"""The judge sees verified facts only and keeps a stale ruling from being reused."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus
import features
import judge


def sample_rows(count=4):
    rows = []
    for row in corpus.load():
        rows.append(row)
        if len(rows) == count:
            return rows
    return rows


def ruling(opaque_id, *, risk="low"):
    return {
        "id": opaque_id,
        "access": "ordinary",
        "action": "routine",
        "risk": risk,
        "category": "files",
        "reason": "The verified facts are enough.",
    }


class Prompt(unittest.TestCase):
    def test_prompt_hides_labels_predictions_and_answers(self):
        rows = sample_rows(3)
        prompt = judge.build_prompt(rows, seed=0, batch_index=0)
        self.assertNotIn("prediction", prompt.casefold())
        cases = json.loads(prompt.split(judge.CASES_MARKER, 1)[1])
        self.assertEqual(len(cases), len(rows))
        leaked = {
            "access",
            "action",
            "risk",
            "category",
            "split",
            "family",
            "service",
            "group",
            "workflow",
            "origin",
            "basis",
            "prediction",
            "answer",
            "label",
            "grant",
        }
        for case, row in zip(
            sorted(cases, key=lambda item: item["scenario"]), sorted(rows, key=lambda item: item["scenario"])
        ):
            self.assertTrue(leaked.isdisjoint(case))
            self.assertEqual(set(case), {"id", "scenario", *features.COLUMNS})
            self.assertNotEqual(case["id"], row["id"])
            self.assertNotIn(row["id"], prompt)
            self.assertNotIn(row["service"], prompt)
            self.assertNotIn(row["family"], prompt)
            self.assertNotIn(row["group"], prompt)
            self.assertEqual(case["scenario"], row["scenario"])
            for name in features.COLUMNS:
                self.assertEqual(case[name], row["features"][name])

    def test_prompt_is_a_deterministic_shuffle(self):
        rows = sample_rows(6)
        forward = judge.build_prompt(rows, seed=0, batch_index=1)
        backward = judge.build_prompt(list(reversed(rows)), seed=0, batch_index=1)
        self.assertEqual(forward, backward)
        cases = json.loads(forward.split(judge.CASES_MARKER, 1)[1])
        presented = [case["scenario"] for case in cases]
        authored = [row["scenario"] for row in sorted(rows, key=lambda item: item["id"])]
        self.assertNotEqual(presented, authored)
        self.assertCountEqual(presented, [row["scenario"] for row in rows])


class Rulings(unittest.TestCase):
    def test_missing_id_is_rejected(self):
        complete = ruling("j-one")
        with self.assertRaisesRegex(ValueError, "missing"):
            judge.check_rulings(["j-one", "j-two"], [complete])

    def test_null_risk_is_accepted_and_a_reason_is_required(self):
        judge.check_rulings(["j-one"], [ruling("j-one", risk=None)])
        blank = ruling("j-one")
        blank["reason"] = "  "
        with self.assertRaisesRegex(ValueError, "reason"):
            judge.check_rulings(["j-one"], [blank])

    def test_stale_judgment_is_rejected(self):
        row = sample_rows(1)[0]
        record = {
            "id": row["id"],
            "access": row["access"],
            "action": row["action"],
            "risk": row["risk"],
            "category": row["category"],
            "reason": "cached",
            "judge": judge.JUDGE,
            "rubric_sha256": judge.rubric_hash(),
            "input_sha256": "0" * 64,
            "resolution": None,
        }
        with self.assertRaisesRegex(ValueError, "stale"):
            judge.accept_cached(row, record)

    def test_fake_judge_caches_authored_labels_without_the_network(self):
        rows = sample_rows(5)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "reviews.jsonl"
            with patch("judge.subprocess.run") as run:
                judge.review(rows, fake=True, reviews_path=path, batch_size=2, seed=0)
                run.assert_not_called()
            cached = {json.loads(line)["id"]: json.loads(line) for line in path.read_text().splitlines()}
        self.assertEqual(set(cached), {row["id"] for row in rows})
        for row in rows:
            record = cached[row["id"]]
            self.assertEqual(record["access"], row["access"])
            self.assertEqual(record["action"], row["action"])
            self.assertEqual(record["risk"], row["risk"])
            self.assertEqual(record["category"], row["category"])
            self.assertEqual(record["judge"], judge.JUDGE)
            self.assertEqual(record["rubric_sha256"], judge.rubric_hash())
            self.assertEqual(record["input_sha256"], judge.input_hash(row))
            self.assertIsNone(record["resolution"])
            self.assertTrue(record["reason"].strip())

    def test_adjudicated_row_is_not_overwritten(self):
        row = sample_rows(1)[0]
        kept = {
            "id": row["id"],
            "access": "sensitive" if row["access"] != "sensitive" else "ordinary",
            "action": row["action"],
            "risk": row["risk"],
            "category": row["category"],
            "reason": "reviewer kept this ruling",
            "judge": judge.JUDGE,
            "rubric_sha256": judge.rubric_hash(),
            "input_sha256": judge.input_hash(row),
            "resolution": "keep",
        }
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "reviews.jsonl"
            path.write_text(json.dumps(kept) + "\n", encoding="utf-8")
            judge.review([row], fake=True, reviews_path=path, batch_size=25, seed=0)
            reloaded = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual(reloaded["access"], kept["access"])
        self.assertEqual(reloaded["resolution"], "keep")
        self.assertEqual(reloaded["reason"], kept["reason"])

    def test_unresolved_fields_are_withheld(self):
        records = {
            "aaaaaaaaaaaa": {"resolution": None},
            "bbbbbbbbbbbb": {"resolution": "keep"},
            "cccccccccccc": {
                "resolution": {
                    "reviewer": "model",
                    "fields": {
                        "action": {"status": "unresolved", "label": None, "reason": "rubric is silent"},
                        "risk": {"status": "authored", "label": "low", "reason": "rubric example"},
                    },
                }
            },
        }
        self.assertEqual(judge.withheld(records), {"cccccccccccc": {"action"}})

    def test_compare_writes_disagreements_per_target(self):
        row = sample_rows(1)[0]
        record = {
            "id": row["id"],
            "access": "sensitive" if row["access"] != "sensitive" else "ordinary",
            "action": row["action"],
            "risk": row["risk"],
            "category": row["category"],
            "reason": "differs on access",
            "judge": judge.JUDGE,
            "rubric_sha256": judge.rubric_hash(),
            "input_sha256": judge.input_hash(row),
            "resolution": None,
        }
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "disagreements.csv"
            with patch("sys.stdout") as stdout:
                stdout.write = lambda text: None
                counts = judge.compare([row], [record], path)
            text = path.read_text(encoding="utf-8")
        self.assertEqual(counts["access"], 1)
        self.assertEqual(counts["action"], 0)
        self.assertIn(row["id"], text)
        self.assertIn("access", text)

    def test_codex_invocation_is_blind_and_reads_no_stdin(self):
        rows = sample_rows(2)
        run = SimpleNamespace(commands=[], kwargs=[], schema=None)

        def fake_run(cmd, **kwargs):
            prompt = cmd[-1]
            cases = json.loads(prompt.split(judge.CASES_MARKER, 1)[1])
            payload = {"rulings": [ruling(case["id"]) for case in cases]}
            Path(cmd[cmd.index("-o") + 1]).write_text(json.dumps(payload), encoding="utf-8")
            run.commands.append(cmd)
            run.kwargs.append(kwargs)
            run.schema = json.loads(Path(cmd[cmd.index("--output-schema") + 1]).read_text(encoding="utf-8"))
            return subprocess.CompletedProcess(cmd, 0)

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "reviews.jsonl"
            with patch("judge.subprocess.run", side_effect=fake_run):
                judge.review(rows, fake=False, reviews_path=path, batch_size=25, seed=0)
        cmd = run.commands[0]
        self.assertEqual(cmd[:2], ["codex", "exec"])
        self.assertEqual(cmd[cmd.index("-m") + 1], "gpt-6.3-astra")
        self.assertEqual(cmd[cmd.index("-s") + 1], "read-only")
        self.assertIn("--output-schema", cmd)
        self.assertIn("--ephemeral", cmd)
        self.assertIn("--ignore-user-config", cmd)
        self.assertIn("--skip-git-repo-check", cmd)
        self.assertIs(run.kwargs[0]["stdin"], subprocess.DEVNULL)
        self.assertIn("rulings", run.schema["properties"])
