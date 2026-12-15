"""The feature contract is the only input the classifiers may see."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import corpus
import features

REPO = Path(__file__).resolve().parents[3]
CONTRACT = REPO / "config/contracts/permission-features.json"
FIXTURES = REPO / "config/fixtures/host/permission-features.json"
PROJECTION = REPO / "config/contracts/permission-projection.json"
CAPTURE = REPO / "config/fixtures/host/permission-capture.json"
PAGES = ("a public page", "a banking page", "a password page")
ORDER = (
    "route", "operation", "resource_kind", "document_category",
    "workspace_relation", "authentication", "destination", "audience_change",
    "outbound_data", "effect", "reversibility", "scope_size", "payment", "evidence",
)
TAX_RETURN = {
    "route": "file", "operation": "edit", "resource_kind": "document",
    "document_category": "tax_return", "workspace_relation": "owner_files",
    "authentication": "local_owner", "destination": "same_document",
    "audience_change": "none", "outbound_data": "none",
    "effect": "replace_field", "reversibility": "irreversible",
    "scope_size": "single", "payment": "none", "evidence": "verified",
}
LEAKED = (
    "access", "action", "risk", "category", "grant", "owner_intent", "service",
    "agent", "id", "prompt", "scenario",
)
EXPECTED_TARGETS = (
    ("access", ("ordinary", "sensitive", "unknown")),
    ("action", ("routine", "consequential", "unknown")),
    ("risk", ("low", "medium", "high")),
    ("category", (
        "accounts", "banking", "browsing", "calendar", "contacts", "credentials",
        "dining", "documents", "education", "email", "files", "health", "messaging",
        "photos", "shopping", "software", "taxes", "travel", "unknown",
    )),
)


def examples():
    document = json.loads(FIXTURES.read_text(encoding="utf-8"))
    rows = document["examples"] if isinstance(document, dict) else document
    return {row["name"]: row for row in rows}


def projections():
    document = json.loads(FIXTURES.read_text(encoding="utf-8"))
    return {row["name"]: row for row in document["projections"]}


class FeatureContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.examples = examples()

    def test_columns_follow_the_contract(self):
        self.assertEqual(features.COLUMNS, ORDER)
        document = json.loads(CONTRACT.read_text(encoding="utf-8"))
        self.assertEqual([field["name"] for field in document["fields"]], list(ORDER))
        recorded = [(target["name"], tuple(target["classes"])) for target in document["targets"]]
        derived = [(name, corpus.TARGETS[name]) for name, _classes in EXPECTED_TARGETS]
        self.assertEqual(recorded, list(EXPECTED_TARGETS))
        self.assertEqual(derived, list(EXPECTED_TARGETS))

    def test_shared_examples_project_to_their_vectors(self):
        for name, row in self.examples.items():
            with self.subTest(name=name):
                self.assertEqual(features.project(row["features"]), row["vector"])
                self.assertTrue(all(isinstance(value, str) for value in row["vector"]))

    def test_tax_return_example(self):
        row = self.examples["tax_return"]
        self.assertEqual(row["features"], TAX_RETURN)
        self.assertEqual(features.project(TAX_RETURN), row["vector"])
        self.assertEqual(len(row["vector"]), len(ORDER))

    def test_leaked_label_and_free_text(self):
        base = dict(TAX_RETURN)
        for key in LEAKED:
            with self.subTest(key=key):
                with self.assertRaises(ValueError):
                    features.project({**base, key: "sensitive"})
        leaked_value = dict(base, effect="Irreversibly update a tax return")
        with self.assertRaises(ValueError):
            features.project(leaked_value)

    def test_unknown_key(self):
        with self.assertRaises(ValueError):
            features.project({**TAX_RETURN, "button_caption": "Continue"})

    def test_reordered_or_duplicated_fields(self):
        items = list(TAX_RETURN.items())
        items[0], items[1] = items[1], items[0]
        with self.assertRaises(ValueError):
            features.project(dict(items))

        document = json.loads(CONTRACT.read_text(encoding="utf-8"))
        reordered = json.loads(json.dumps(document))
        reordered["fields"][0], reordered["fields"][1] = reordered["fields"][1], reordered["fields"][0]
        duplicated = json.loads(json.dumps(document))
        duplicated["fields"].append(json.loads(json.dumps(duplicated["fields"][0])))
        for broken in (reordered, duplicated):
            with self.subTest(fields=[field["name"] for field in broken["fields"]]), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "permission-features.json"
                path.write_text(json.dumps(broken), encoding="utf-8")
                with self.assertRaises(ValueError):
                    features.load_contract(path)

    def test_missing_source_becomes_unknown(self):
        row = self.examples["missing_source"]
        missing = [name for name in features.COLUMNS if name not in row["features"]]
        self.assertEqual(missing, ["document_category"])
        vector = features.project(row["features"])
        self.assertEqual(vector, row["vector"])
        self.assertEqual(vector[features.COLUMNS.index("document_category")], "unknown")

    def test_continue_effects_differ_only_when_verified(self):
        departures = self.examples["continue_departures"]
        booking = self.examples["continue_booking"]
        withheld_departures = self.examples["continue_departures_withheld"]
        withheld_booking = self.examples["continue_booking_withheld"]

        def without_effect(row):
            return {key: value for key, value in row["features"].items() if key != "effect"}

        self.assertEqual(without_effect(departures), without_effect(booking))
        self.assertNotEqual(departures["features"]["effect"], booking["features"]["effect"])
        self.assertNotEqual(features.project(departures["features"]), features.project(booking["features"]))
        self.assertEqual(withheld_departures["features"]["effect"], "unknown")
        self.assertEqual(withheld_booking["features"]["effect"], "unknown")
        self.assertEqual(
            features.project(withheld_departures["features"]),
            features.project(withheld_booking["features"]),
        )

    def test_grants_on_identical_facts_share_a_vector(self):
        absent = self.examples["grant_none"]
        present = self.examples["grant_exact"]
        self.assertNotEqual(absent["grant"], present["grant"])
        self.assertEqual(absent["features"], present["features"])
        self.assertNotIn("grant", absent["features"])
        self.assertEqual(features.project(absent["features"]), features.project(present["features"]))
        self.assertEqual(features.project(absent["features"]), absent["vector"])
        with self.assertRaises(ValueError):
            features.project({**absent["features"], "grant": absent["grant"]})

    def test_every_corpus_row_projects(self):
        for row in corpus.load():
            with self.subTest(operation=row["id"]):
                projected = features.project(row["features"])
                self.assertEqual(projected, [row["features"][name] for name in features.COLUMNS])
                self.assertTrue(all(" " not in value for value in projected))


class HostProjection(unittest.TestCase):
    """The host's facts project onto the same vectors here as in Rust, by the shared mapping."""

    @classmethod
    def setUpClass(cls):
        cls.cases = projections()

    def test_host_facts_project_like_the_host(self):
        self.assertTrue(self.cases)
        for name, row in self.cases.items():
            with self.subTest(name=name):
                self.assertEqual(list(row["features"]), list(features.COLUMNS))
                self.assertEqual(features.project(row["features"]), row["vector"])
                self.assertEqual(features.project_host_facts(row["facts"]), row["vector"])

    def test_page_subjects_stay_out(self):
        vectors = [self.cases[name]["vector"] for name in PAGES]
        self.assertEqual(len({tuple(vector) for vector in vectors}), 1)
        natures = {self.cases[name]["facts"]["resource"]["nature"] for name in PAGES}
        self.assertEqual(len(natures), len(PAGES))

    def test_nothing_established_is_missing(self):
        row = self.cases["an unresolved target"]
        missing = {name: "unknown" for name in features.COLUMNS if name != "route"}
        self.assertEqual({k: v for k, v in row["features"].items() if k != "route"}, missing)

    def test_projection_rejects_words_outside_the_contract(self):
        features.load_projection()
        document = json.loads(PROJECTION.read_text(encoding="utf-8"))
        broken = json.loads(json.dumps(document))
        broken["effects"]["read"]["effect"] = "teleport"
        dropped = json.loads(json.dumps(document))
        del dropped["natures"]["banking"]
        for rules in (broken, dropped):
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "permission-projection.json"
                path.write_text(json.dumps(rules), encoding="utf-8")
                with self.assertRaises(ValueError):
                    features.load_projection(path)

    def test_captured_vectors_are_inputs(self):
        document = json.loads(CAPTURE.read_text(encoding="utf-8"))
        self.assertEqual(document["features"], list(features.COLUMNS))
        self.assertTrue(document["operations"])
        for row in document["operations"]:
            with self.subTest(test=row["test"], tool=row["tool"]):
                vector = row["features"]
                self.assertEqual(features.project(dict(zip(features.COLUMNS, vector))), vector)
