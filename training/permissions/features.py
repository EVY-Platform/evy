"""Project pre-execution facts onto the versioned feature contract."""

import json
import re
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CONTRACT = REPO / "config" / "contracts" / "permission-features.json"
ORDER = (
    "route",
    "operation",
    "resource_kind",
    "document_category",
    "workspace_relation",
    "authentication",
    "destination",
    "audience_change",
    "outbound_data",
    "effect",
    "reversibility",
    "scope_size",
    "payment",
    "evidence",
)
PRODUCERS = {"adapter", "host", "service_contract", "owner_designation"}
TOKEN = re.compile(r"[a-z_]+")
_PACKAGED_TARGETS = None


def load_contract(path=None):
    path = CONTRACT if path is None else Path(path)
    data = json.loads(path.read_text(encoding="utf-8"))
    fields = data.get("fields")
    if data.get("version") != 1 or not isinstance(fields, list):
        raise ValueError("invalid permission feature contract")
    names = []
    for field in fields:
        if not isinstance(field, dict):
            raise ValueError("invalid contract field")
        name = field.get("name")
        values = field.get("values")
        names.append(name)
        if (
            field.get("type") != "categorical"
            or field.get("producer") not in PRODUCERS
            or not isinstance(name, str)
            or not isinstance(values, list)
            or len(values) != len(set(values))
            or any(not isinstance(value, str) or TOKEN.fullmatch(value) is None for value in values)
            or field.get("missing") != "unknown"
            or "unknown" not in values
        ):
            raise ValueError(f"invalid contract field: {name}")
    if len(names) != len(set(names)):
        raise ValueError("duplicated contract fields")
    if names != list(ORDER):
        raise ValueError("reordered contract fields")
    targets = data.get("targets")
    if not isinstance(targets, list):
        raise ValueError("invalid permission feature contract")
    target_names = []
    for target in targets:
        classes = target.get("classes") if isinstance(target, dict) else None
        target_names.append(target.get("name") if isinstance(target, dict) else None)
        if (
            not isinstance(classes, list)
            or not classes
            or len(classes) != len(set(classes))
            or any(not isinstance(label, str) or TOKEN.fullmatch(label) is None for label in classes)
        ):
            raise ValueError("invalid contract target")
    if _PACKAGED_TARGETS is not None and target_names != list(_PACKAGED_TARGETS):
        raise ValueError("reordered contract fields")
    return data


_CONTRACT = load_contract()
COLUMNS = tuple(field["name"] for field in _CONTRACT["fields"])
_FIELDS = {field["name"]: field for field in _CONTRACT["fields"]}
TARGET_CLASSES = {target["name"]: tuple(target["classes"]) for target in _CONTRACT["targets"]}
TARGETS = tuple(TARGET_CLASSES)
_PACKAGED_TARGETS = TARGETS


def project(facts: dict) -> list[str]:
    if not isinstance(facts, dict):
        raise ValueError("features must be an object")
    extra = [key for key in facts if key not in _FIELDS]
    if extra:
        raise ValueError(f"out-of-contract feature: {extra[0]}")
    present = list(facts)
    expected = [name for name in COLUMNS if name in facts]
    if present != expected:
        raise ValueError("reordered fields")
    vector = []
    for name in COLUMNS:
        field = _FIELDS[name]
        value = facts[name] if name in facts else field["missing"]
        if not isinstance(value, str) or value not in field["values"]:
            raise ValueError(f"value outside allowed enum: {name}")
        vector.append(value)
    return vector


PROJECTION = REPO / "config" / "contracts" / "permission-projection.json"


def load_projection(path=None):
    """The host's mapping to these inputs, its evidence rule checked against the contract."""
    path = PROJECTION if path is None else Path(path)
    rules = json.loads(path.read_text(encoding="utf-8"))
    if rules.get("features_version") != _CONTRACT["version"]:
        raise ValueError("projection written for another feature contract")

    def word(field, value):
        if field not in _FIELDS or value not in _FIELDS[field]["values"]:
            raise ValueError(f"{value!r} is not a value of {field}")

    evidence = rules["evidence"]
    for name in evidence["requires"]:
        if name not in _FIELDS:
            raise ValueError(f"{name} is not an input")
    for kind in evidence["unverified_resources"]:
        word("resource_kind", kind)
    for key in ("verified", "partial", "none"):
        word("evidence", evidence[key])
    return rules


_PROJECTION = load_projection()


def host_evidence(facts):
    """The evidence value the host projection gives a vector with these other inputs."""
    evidence = _PROJECTION["evidence"]
    established = sum(
        1 for name in evidence["requires"] if facts.get(name, _FIELDS[name]["missing"]) != _FIELDS[name]["missing"]
    )
    if established == 0:
        return evidence["none"]
    kind = facts.get("resource_kind")
    if established == len(evidence["requires"]) and kind not in evidence["unverified_resources"]:
        return evidence["verified"]
    return evidence["partial"]
