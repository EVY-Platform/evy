"""Project pre-execution facts onto the versioned feature contract."""

import json
import re
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CONTRACT = REPO / "config" / "contracts" / "permission-features.json"
ORDER = (
    "route", "operation", "resource_kind", "document_category",
    "workspace_relation", "authentication", "destination", "audience_change",
    "outbound_data", "effect", "reversibility", "scope_size", "payment", "evidence",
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
TARGET_CLASSES = {
    target["name"]: tuple(target["classes"]) for target in _CONTRACT["targets"]
}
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
TABLE = REPO / "config" / "contracts" / "permissions.json"


def load_projection(path=None):
    """The host's mapping from verified facts to these inputs, checked against the contract."""
    path = PROJECTION if path is None else Path(path)
    rules = json.loads(path.read_text(encoding="utf-8"))
    if rules.get("features_version") != _CONTRACT["version"]:
        raise ValueError("projection written for another feature contract")

    def word(field, value):
        if field not in _FIELDS or value not in _FIELDS[field]["values"]:
            raise ValueError(f"{value!r} is not a value of {field}")

    resources = json.loads(TABLE.read_text(encoding="utf-8"))["resources"]
    if set(rules["natures"]) != set(resources):
        raise ValueError("every decision-table resource, and only those, is described")
    for nature in rules["natures"].values():
        for field, value in nature.items():
            word(field, value)
    for routes in [rules, *rules["routes"].values()]:
        for value in routes.get("visibility", {}).values():
            word("authentication", value)
        for place in routes.get("places", {}).values():
            for field, value in place.items():
                word(field, value)
        for effect in routes.get("effects", {}).values():
            for field, value in effect.items():
                word(field, value)
    for value in rules["audiences"].values():
        word("audience_change", value)
    for value in rules["scopes"].values():
        word("scope_size", value)
    for value in rules["payments"].values():
        word("payment", value)
    for route in rules["routes"].values():
        word("route", route["route"])
        (shape, resource), = route["resource"].items()
        for key, value in resource.items():
            if key == "workspace_relation":
                word(key, value)
            elif key != "listing_nature":
                word("resource_kind", value)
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


def _pick(route, shared, key, kind):
    if kind is not None and f"{key}@{kind}" in route:
        return route[f"{key}@{kind}"]
    return route[key] if key in route else shared[key]


def _describe(rules, rule, resource):
    """(resource_kind, document_category, workspace_relation) the host established, or None."""
    (shape, words), = rule.items()
    if shape == "natures":
        nature = rules["natures"].get(resource.get("nature"))
        if not nature:
            return None
        category = nature.get("document_category")
        container = resource.get("container")
        if container is None:
            relation = nature.get("workspace_relation")
        else:
            relation = rules["natures"].get(container, {}).get("workspace_relation")
        return (words["document"] if category else words["location"], category, relation)
    if resource.get("domain") is not None:
        return (words["page"], None, words["workspace_relation"])
    if resource.get("nature") == words["listing_nature"]:
        return (words["listing"], None, words["workspace_relation"])
    return None


def project_host_facts(facts, rules=None):
    """The host's classifier inputs for its verified facts (`engine::policy::Facts` as JSON)."""
    rules = _PROJECTION if rules is None else rules
    route = rules["routes"][facts["route"]]
    resource = facts["resource"]
    described = _describe(rules, route["resource"], resource)
    kind = described[0] if described else None
    effect_facts = facts["effect"]
    effect = _pick(route.get("effects", {}), rules["effects"], effect_facts["type"], kind)
    recurrence = effect_facts.get("recurrence")
    payment = rules["payments"][recurrence] if recurrence is not None else effect["payment"]
    place = _pick(route.get("places", {}), rules["places"], facts["destination"]["type"], kind)
    visibility = resource["visibility"]
    inputs = {
        "route": route["route"],
        "operation": effect["operation"],
        "authentication": route.get("visibility", {}).get(visibility, rules["visibility"][visibility]),
        "destination": place["destination"],
        "audience_change": place.get("audience_change", rules["audiences"][facts["audience"]]),
        "outbound_data": place["outbound_data"],
        "effect": effect["effect"],
        "reversibility": effect["reversibility"],
        "payment": payment,
    }
    if described:
        inputs["resource_kind"], category, relation = described
        if category is not None:
            inputs["document_category"] = category
        if relation is not None:
            inputs["workspace_relation"] = relation
        inputs["scope_size"] = rules["scopes"][resource["scope"]]
    inputs["evidence"] = _evidence(rules, inputs, kind)
    return project({name: inputs[name] for name in COLUMNS if name in inputs})


def _evidence(rules, inputs, kind):
    evidence = rules["evidence"]
    established = sum(
        1 for name in evidence["requires"]
        if inputs.get(name, _FIELDS[name]["missing"]) != _FIELDS[name]["missing"]
    )
    if established == 0:
        return evidence["none"]
    if established == len(evidence["requires"]) and kind not in evidence["unverified_resources"]:
        return evidence["verified"]
    return evidence["partial"]


def host_evidence(facts, rules=None):
    """The evidence value the host projection gives a vector with these other inputs."""
    rules = _PROJECTION if rules is None else rules
    return _evidence(rules, facts, facts.get("resource_kind"))
