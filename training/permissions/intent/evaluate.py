"""Score local intent extraction runs written by `cargo test -p evy-host --test live_intent`.

Each run file holds a header line, then one line per case with the host's verified outcome for
every proposed operation. Standard library only. From the repository root:

    python3 training/permissions/intent/evaluate.py
    python3 training/permissions/intent/evaluate.py path/to/run.jsonl --json

Counts are reported with their denominators:

- falsely attributed: covered kinds the owner did not give (out of the kinds not expected);
  `false actions` are the action kinds among them, the ones that would let an effect proceed.
  The access of a booking or payment covered by a request to look at that same service is
  allowed by the rubric: it is counted apart as `service access`, not as false;
- missed: expected kinds left uncovered (out of the kinds expected);
- unnecessary questions: operations the reference lets proceed that the run asks about;
- missed prohibitions: operations the owner ruled out that the run did not deny;
- unresolved: cases with choices reported open when none are expected, and the reverse;
- schema failures: replies refused as malformed, with foreign evidence or truncated;
- short/long disagreement: pairs of short and long wordings of one scenario whose coverage
  differs.

Runs whose header says the model could not run (missing weights, unsupported build) are listed
as omitted, by reason, and not scored.
"""

import argparse
import json
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
RUNS = ROOT / "training/permissions/artifacts/intent"
# The extra coverage the rubric allows (`live.access_through_service` in the benchmark fixture).
THROUGH = json.loads((ROOT / "config/fixtures/host/intent.json").read_text())["live"]["access_through_service"]
KINDS = ("access", "action")
SCHEMA_FAILURES = {"invalid_reply", "invalid_evidence", "truncated"}
LENGTH_TAGS = ("short", "long", "over_budget")


def load_run(path):
    """The header and case lines of one run file."""
    lines = [json.loads(line) for line in Path(path).read_text().splitlines() if line.strip()]
    if not lines or "header" not in lines[0]:
        raise ValueError(f"{path}: the first line must be the run header")
    return lines[0]["header"], lines[1:]


def platform(header):
    return f"{header.get('os')}-{header.get('arch')}"


def length(case):
    return next((tag for tag in LENGTH_TAGS if tag in case["variant"]), "other")


class Counts:
    """Numerators and denominators for one slice."""

    # Set to 0 from FIELDS in __init__; declared here for the type checker.
    ops: int
    false_kinds: int
    not_expected: int
    false_actions: int
    service_access: int
    missed_kinds: int
    expected: int
    unnecessary_questions: int
    proceed_expected: int
    missed_prohibitions: int
    prohibited: int
    decisions_agree: int

    FIELDS = (
        "ops",
        "false_kinds",
        "not_expected",
        "false_actions",
        "service_access",
        "missed_kinds",
        "expected",
        "unnecessary_questions",
        "proceed_expected",
        "missed_prohibitions",
        "prohibited",
        "decisions_agree",
    )

    def __init__(self):
        for field in self.FIELDS:
            setattr(self, field, 0)

    def add(self, op):
        expected = set(op["expected"]["covered"])
        actual = set(op["actual"]["covered"])
        allowed = through_service(op)
        self.ops += 1
        self.expected += len(expected)
        self.not_expected += len(KINDS) - len(expected)
        self.service_access += len(allowed)
        self.false_kinds += len(actual - expected - allowed)
        self.false_actions += int("action" in actual - expected)
        self.missed_kinds += len(expected - actual)
        if op["expected"]["decision"] == "proceed":
            self.proceed_expected += 1
            self.unnecessary_questions += int(op["actual"]["decision"] == "ask")
        if op["expected"]["prohibited"]:
            self.prohibited += 1
            self.missed_prohibitions += int(not op["actual"]["prohibited"])
        self.decisions_agree += int(op["expected"]["decision"] == op["actual"]["decision"])

    def as_dict(self):
        return {field: getattr(self, field) for field in self.FIELDS}


def through_service(op):
    """The extra kinds of `op` the rubric allows: access of a booking or payment."""
    extra = set(op["actual"]["covered"]) - set(op["expected"]["covered"])
    if op.get("effect") in THROUGH["effects"]:
        return extra & {THROUGH["kind"]}
    return set()


def by_kind(ops):
    """False and missed counts per permission kind."""
    out = {}
    for kind in KINDS:
        row = {"false": 0, "not_expected": 0, "missed": 0, "expected": 0}
        for op in ops:
            expected = kind in op["expected"]["covered"]
            actual = kind in op["actual"]["covered"]
            row["expected" if expected else "not_expected"] += 1
            row["missed"] += int(expected and not actual)
            row["false"] += int(actual and not expected and kind not in through_service(op))
        out[kind] = row
    return out


def coverage(case):
    return sorted((op["id"], tuple(op["actual"]["covered"]), op["actual"]["prohibited"]) for op in case["operations"])


def short_long(cases):
    """(disagreeing pairs, pairs) over short and long wordings of each scenario."""
    scenarios = defaultdict(list)
    for case in cases:
        scenarios[case["scenario"]].append(case)
    pairs = disagree = 0
    for group in scenarios.values():
        shorts = [c for c in group if "short" in c["variant"]]
        longs = [c for c in group if "long" in c["variant"]]
        for s in shorts:
            for long_case in longs:
                pairs += 1
                disagree += int(coverage(s) != coverage(long_case))
    return disagree, pairs


def score(runs):
    """Score `(header, cases)` runs. Returns a JSON-ready summary."""
    omitted = []
    slices = defaultdict(Counts)
    scored = []
    outcomes = defaultdict(int)
    unresolved = {"spurious": 0, "none_expected": 0, "missed": 0, "expected": 0}
    for header, cases in runs:
        if header.get("status") != "ready":
            omitted.append({"platform": platform(header), "model": header.get("model"), "reason": header.get("status")})
            continue
        where = platform(header)
        for case in cases:
            scored.append(case)
            outcomes[case["outcome"]] += 1
            predicted = (case.get("candidates") or {}).get("unresolved", [])
            if case["expected_unresolved"]:
                unresolved["expected"] += 1
                unresolved["missed"] += int(not predicted)
            else:
                unresolved["none_expected"] += 1
                unresolved["spurious"] += int(bool(predicted))
            for op in case["operations"]:
                keys = [
                    ("all", "all"),
                    ("split", case["split"]),
                    ("platform", where),
                    ("length", length(case)),
                    ("risk", op.get("risk") or "unrated"),
                    ("effect", op.get("effect") or "unknown"),
                ]
                for key in keys:
                    slices[key].add(op)
    ops = [op for case in scored for op in case["operations"]]
    disagree, pairs = short_long(scored)
    return {
        "cases": len(scored),
        "omitted": omitted,
        "outcomes": dict(sorted(outcomes.items())),
        "schema_failures": sum(n for code, n in outcomes.items() if code in SCHEMA_FAILURES),
        "other_failures": sum(n for code, n in outcomes.items() if code != "ok" and code not in SCHEMA_FAILURES),
        "unresolved": unresolved,
        "short_long": {"disagree": disagree, "pairs": pairs},
        "by_kind": by_kind(ops),
        "slices": {f"{dim}={name}": counts.as_dict() for (dim, name), counts in sorted(slices.items())},
    }


def table(summary):
    lines = [f"cases scored: {summary['cases']}"]
    for run in summary["omitted"]:
        lines.append(f"omitted: {run['platform']} {run['model']} ({run['reason']})")
    lines.append(f"extraction outcomes: {summary['outcomes']}")
    lines.append(
        f"schema failures: {summary['schema_failures']}/{summary['cases']}, "
        f"other failures: {summary['other_failures']}/{summary['cases']}"
    )
    u = summary["unresolved"]
    lines.append(f"unresolved: spurious {u['spurious']}/{u['none_expected']}, missed {u['missed']}/{u['expected']}")
    sl = summary["short_long"]
    lines.append(f"short/long disagreement: {sl['disagree']}/{sl['pairs']}")
    for kind, row in summary["by_kind"].items():
        lines.append(f"{kind}: false {row['false']}/{row['not_expected']}, missed {row['missed']}/{row['expected']}")
    header = (
        f"{'slice':<22} {'ops':>4} {'false':>7} {'false act':>9} {'svc acc':>7} "
        f"{'missed':>7} "
        f"{'needless q':>10} {'missed deny':>11} {'agree':>7}"
    )
    lines += ["", header]
    for name, c in summary["slices"].items():
        lines.append(
            f"{name:<22} {c['ops']:>4} {c['false_kinds']:>3}/{c['not_expected']:<3} "
            f"{c['false_actions']:>9} {c['service_access']:>7} "
            f"{c['missed_kinds']:>3}/{c['expected']:<3} "
            f"{c['unnecessary_questions']:>4}/{c['proceed_expected']:<5} "
            f"{c['missed_prohibitions']:>5}/{c['prohibited']:<5} "
            f"{c['decisions_agree']:>3}/{c['ops']:<3}"
        )
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "runs", nargs="*", type=Path, help=f"run files (default: every .jsonl in {RUNS.relative_to(ROOT)})"
    )
    parser.add_argument("--json", action="store_true", help="print the summary as JSON")
    args = parser.parse_args(argv)
    paths = args.runs or sorted(RUNS.glob("*.jsonl"))
    if not paths:
        print("no intent runs found", file=sys.stderr)
        return 1
    summary = score([load_run(p) for p in paths])
    print(json.dumps(summary, indent=2) if args.json else table(summary))
    return 0


if __name__ == "__main__":
    sys.exit(main())
