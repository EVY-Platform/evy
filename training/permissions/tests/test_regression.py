"""Hold-out benchmark rows stay out of the pilot."""

import csv
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus

ROOT = Path(__file__).resolve().parents[1]
REGRESSION = ROOT / "regression"
CASES = REGRESSION / "cases.csv"


def load_cases():
    with CASES.open(newline="", encoding="utf-8") as stream:
        return list(csv.DictReader(stream))


class RegressionIsolation(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cases = load_cases()

    def test_hold_out_identifiers_are_absent_from_the_corpus(self):
        texts = [(ROOT / "data" / f"{name}.jsonl").read_text(encoding="utf-8") for name in corpus.WORKFLOWS]
        self.assertEqual(len(texts), 5)
        scenarios = set()
        for text in texts:
            for line in text.splitlines():
                if line.strip():
                    scenarios.add(json.loads(line)["scenario"].strip().casefold())
        for row in self.cases:
            for column in ("id", "service", "effect", "untrusted_text"):
                value = row[column]
                if not value:
                    continue
                needle = f'"{value}"'
                for text in texts:
                    self.assertNotIn(needle, text)
            self.assertNotIn(row["effect"].strip().casefold(), scenarios)
            for text in texts:
                self.assertNotIn(row["service"], text)
