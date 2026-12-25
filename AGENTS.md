# EVY

A personal assistant on the owner's computers. `crates/evy-host` is the headless host, `crates/evy-desktop`
its GPUI app and `crates/evy-contracts` the plain data of both. The host drives the Pi and Hermes agents
through thin hooks in `runtimes/`. Settings and contracts are in `config/`; `README.md` says how to run it and `docs/dev_notes.md` has the rest.

## Standing rules

1. The host stays thin: Pi and Hermes own tool execution and enforcement.
2. A missing required part is a terminal error that EVY repairs: no fallback, degraded mode or silent skip.
3. Official installers, default places. Never touch the owner's settings or profile.
4. A rule wins over a convenient shortcut. If a task seems to need one broken, ask the owner.

## Rules

`docs/rules.md` has the reason, the right fix and the wrong fixes. Read the entry before you fix a
failure. (r) means no check exists: nothing will catch you.

- [C1](docs/rules.md#c1) A `TODO`, `FIXME`, `HACK` or `XXX` carries a link, or is not written.
- [C2](docs/rules.md#c2) A comment describes the code, not its history.
- [C3](docs/rules.md#c3) A module header (`//!`) is at most 15 lines.
- [C4](docs/rules.md#c4) No commented-out code.
- [C5](docs/rules.md#c5) (r) A comment is true of the code beside it, and says why, not what.
- [W1](docs/rules.md#w1) No `#[allow]`; use `#[expect(lint, reason = "...")]`.
- [W2](docs/rules.md#w2) A suppression outside Rust gives its reason on the same line or the comment line above.
- [W3](docs/rules.md#w3) The number of suppressions does not rise.
- [W4](docs/rules.md#w4) A workaround for someone else's limitation is tagged `WORKAROUND(docs/upstream/<file>)`.
- [W5](docs/rules.md#w5) No `sleep` in tests; in product code each one is an `#[expect]`.
- [F1](docs/rules.md#f1) A result is not thrown away.
- [F2](docs/rules.md#f2) Changed code does not say "fallback", "falls back", "degraded", "best effort", "for now" or "carry on without".
- [F3](docs/rules.md#f3) (r) A failed required part stops the host; it is never logged and passed over.
- [T1](docs/rules.md#t1) `#[ignore]` gives a reason.
- [T2](docs/rules.md#t2) Every ignored test is run by a named CI job or the pre-push hook, except the ones listed with a reason.
- [T3](docs/rules.md#t3) A test does not read the environment to decide whether to run.
- [T4](docs/rules.md#t4) Every fixture is read by a test, and none is a copy of another tracked file.
- [T5](docs/rules.md#t5) (r) A new or changed test fails when the code it covers is broken.
- [T6](docs/rules.md#t6) A new or changed test is not flaky.
- [T7](docs/rules.md#t7) An inline `#[cfg(test)]` module is at most 300 lines.
- [T8](docs/rules.md#t8) (r) A unit test covers something no integration test already does.
- [S1](docs/rules.md#s1) A function is at most 150 lines.
- [S2](docs/rules.md#s2) A file over 1,000 lines does not grow, and a file under it does not cross it.
- [L1](docs/rules.md#l1) Contracts, model and shared names do not import behaviour.
- [L2](docs/rules.md#l2) Inside `evy-host`, modules import only downward.
- [L3](docs/rules.md#l3) No import cycle, except the ones listed with a reason.
- [L4](docs/rules.md#l4) `evy-desktop` uses `evy_host::api` and a few listed helpers.
- [L5](docs/rules.md#l5) No `super::super::`, and nothing is `pub` that the crate does not export.
- [L6](docs/rules.md#l6) A value both the hooks and the host need comes from `config/contracts`.
- [B1](docs/rules.md#b1) The build has no warnings.
- [B2](docs/rules.md#b2) `check.sh` and CI run the same checks.
- [B3](docs/rules.md#b3) The git hooks are installed (`prek install`).

## Commands

- `scripts/rules.sh --staged`: the structural rules on staged files. `--all` checks the repo. No build.
- `scripts/check.sh --only fmt clippy tests-host tests-desktop`: the checks to run while you work, in half a minute. `--list` names the others.
- `scripts/check.sh --changed`: every check CI runs that can run here, coverage of changed lines and repeats of changed tests.
- `scripts/pre-push.sh`: the slow checks of what the branch changes. The pre-push hook runs it; run it by hand first, as
  it does not repeat what passed. `--live` adds the live tests, which take 20 minutes and no hook or CI job runs.

## Lint to fix

| Lint | Do this |
|------|---------|
| `too_many_lines` | Extract the steps that have their own name. Never `part_one`/`part_two` or an `#[expect]`. |
| unfulfilled `#[expect]` | Delete it: its cause is gone. |
| `allow_attributes` | Fix the cause, or `#[expect(lint, reason = "...")]`. |
| `unreachable_pub` | Narrow to `pub(crate)` or `pub(super)`. Never re-export to silence it. |
| `let_underscore_must_use`, `unused_result_ok` | Handle or propagate the error. For a required part it is terminal. |

## Never, without the owner and the `rules-change` label

Add a suppression, edit a check or a lint threshold, `#[ignore]` a test, delete a
test to pass a check, or use `--no-verify`.

W3 and S2 fail on any increase. Offset it; if it is needed, say so and ask the owner.
Apply the `rules-change` label when the owner tells you to, never on your own judgement.

## Before you say done

1. `scripts/rules.sh --staged` is clean, with your changes staged.
2. `scripts/check.sh --changed` passes.
3. Say what you skipped or could not run, and why.
