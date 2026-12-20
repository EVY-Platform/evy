"""Project pre-execution facts onto the versioned feature contract."""

import json
import re
from pathlib import Path

import host_ref

REPO = Path(__file__).resolve().parents[2]
CONTRACT = REPO / "config" / "contracts" / "permission-features.json"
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
TARGET_CLASSES = {target["name"]: tuple(target["classes"]) for target in _CONTRACT["targets"]}
TARGETS = tuple(TARGET_CLASSES)
_PACKAGED_TARGETS = TARGETS


def project(facts: dict) -> list[str]:
    """The model's inputs for these facts, in contract order, as the host encodes them."""
    return host_ref.encode(facts)


def host_evidence(facts):
    """The evidence value the host projection gives a vector with these other inputs."""
    return host_ref.evidence(facts)
