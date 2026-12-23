"""The feature contract is the only input the classifiers may see."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import features

REPO = Path(__file__).resolve().parents[3]
CONTRACT = REPO / "config/contracts/permission-features.json"
FIXTURES = REPO / "config/fixtures/host/permission-features.json"
TAX_RETURN = {
    "route": "file",
    "operation": "edit",
    "resource_kind": "document",
    "document_category": "tax_return",
    "workspace_relation": "owner_files",
    "authentication": "local_owner",
    "destination": "same_document",
    "audience_change": "none",
    "outbound_data": "none",
    "effect": "replace_field",
    "reversibility": "irreversible",
    "scope_size": "single",
    "payment": "none",
    "evidence": "verified",
}
LEAKED = (
    "access",
    "action",
    "risk",
    "category",
    "grant",
    "owner_intent",
    "service",
    "agent",
    "id",
    "prompt",
    "scenario",
)


def examples():
    document = json.loads(FIXTURES.read_text(encoding="utf-8"))
    rows = document["examples"] if isinstance(document, dict) else document
    return {row["name"]: row for row in rows}


class FeatureContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.examples = examples()

    def test_shared_examples_project_to_their_vectors(self):
        for name, row in self.examples.items():
            with self.subTest(name=name):
                self.assertEqual(features.project(row["features"]), row["vector"])
                self.assertTrue(all(isinstance(value, str) for value in row["vector"]))

    def test_leaked_label_and_free_text(self):
        base = dict(TAX_RETURN)
        for key in LEAKED:
            with self.subTest(key=key), self.assertRaises(ValueError):
                features.project({**base, key: "sensitive"})
        leaked_value = dict(base, effect="Irreversibly update a tax return")
        with self.assertRaises(ValueError):
            features.project(leaked_value)

    def test_reordered_or_duplicated_fields(self):
        # The host orders the inputs by the contract, whatever order the facts arrive in.
        items = list(TAX_RETURN.items())
        items[0], items[1] = items[1], items[0]
        self.assertEqual(features.project(dict(items)), features.project(TAX_RETURN))

        duplicated = json.loads(CONTRACT.read_text(encoding="utf-8"))
        duplicated["fields"].append(json.loads(json.dumps(duplicated["fields"][0])))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "permission-features.json"
            path.write_text(json.dumps(duplicated), encoding="utf-8")
            with self.assertRaises(ValueError):
                features.load_contract(path)


class HostProjection(unittest.TestCase):
    """The host's projected features encode to its vectors and carry its evidence."""

    def test_evidence_is_the_hosts_for_every_projected_vector(self):
        document = json.loads(FIXTURES.read_text(encoding="utf-8"))
        for row in document["projections"]:
            with self.subTest(name=row["name"]):
                self.assertEqual(features.host_evidence(row["features"]), row["features"]["evidence"])
