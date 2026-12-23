# Rules

This file owns every rule. `AGENTS.md` lists them in one line each, and a failing check names the
rule's id. Fix the cause the rule points at; do not quiet the check.

The standing rules are in [`AGENTS.md`](../AGENTS.md).

## How to read an entry

- **Checked by** says what fails. "Review" means that no program can check the rule.
- **Review only until its check lands** means that a check is planned and does not exist yet. The
  rule applies now, and nothing will catch you.
- `scripts/rules.sh` prints the right fix and the wrong one with each violation. The entries of its
  rules do not repeat them: they give the reason and an example.
- `scripts/rules.sh --all` compares some rules (C2, F2, W3, S2) with the merge base of the default
  branch. On the default branch itself there is nothing to compare: the pull request was the check.
- Changing a check, a threshold or this file needs the owner and the `rules-change` label. The
  `EVY Rules change` job fails without it; `scripts/rules-change.sh` says which files count. The job
  runs the base branch's workflow and script, so a pull request cannot edit the check it has to pass,
  and the job does not run on the pull request that introduces it.
- The same label lets a needed increase of W3 or S2 through: the `EVY Rules` job then prints each one
  as allowed and passes, and every other rule still fails. `scripts/check.sh` and local runs always
  fail on an increase.
- Only the owner applies that label, in GitHub. This is a written rule: GitHub lets anyone with
  triage rights apply it, an agent that uses the owner's `gh` login included, and nothing checks who
  did.

## Comments

### C1

**A `TODO`, `FIXME`, `HACK` or `XXX` carries a link, or is not written.**

**Why:** a marker without a link has no owner and nothing ever closes it.
**Checked by:** `scripts/rules.sh`.
**Example:** `// TODO(https://github.com/<owner>/<repo>/issues/<n>): <what is left>`.

### C2

**A comment describes the code, not its history.**

**Why:** the reader has only the present code. What it replaced is in git, and a comment about it is
wrong at the next change.
**Checked by:** `scripts/rules.sh`, on changed lines.
**Example:** in `host_rank.rs`, two probes run together:

```rust
// Wrong: Command probes stay concurrent, as they were when both were always commands.
// Right: Read together: each may be a command that takes up to the probe timeout.
```

### C3

**A module header (`//!`) is at most 15 lines.**

**Why:** a long header repeats the docs of the items below it. Only the copy beside the code is
maintained, so the header goes stale.
**Checked by:** `scripts/rules.sh`. A line over 100 columns counts as the lines it would wrap to.
**Example:** the fake agent's flags are documented on its `Args` fields, and its header only points
there.

### C4

**No commented-out code.**

**Why:** it is never compiled or tested, and the reader cannot tell whether it matters.
**Checked by:** `scripts/rules.sh`, by a heuristic, and Ruff's `ERA001` for Python.
**Example:** for prose that only looks like code, write a sentence with the code in backticks.

### C5

**A comment is true of the code beside it, and says why, not what.**

**Why:** a wrong comment costs more than none, because the next change is built on it.
**Checked by:** review.
**Fix:** read the code the comment describes and correct whichever is wrong. In `acp.rs`, "Fails only
once stdin is closed" stood on a send that also failed after a write error, and the comment hid that
defect. The fix reports the failed write, and the doc on `queue` names both cases.
**Not:** changing a comment to match what you expect the code to do without reading it.

## Workarounds and suppressions

### W1

**No `#[allow]`; use `#[expect(lint, reason = "...")]`.**

**Why:** an `#[allow]` stays after its cause is gone. An `#[expect]` fails the build once it is no
longer needed.
**Checked by:** Clippy `allow_attributes`.
**Fix:** remove the cause. If the lint is wrong for this one place, expect it on the smallest item
and give the reason, as `model.rs` does:

```rust
#[expect(unsafe_code, reason = "pre_exec hook that calls setsid in the child")]
```

**Not:** an `#[expect]` on a whole module to cover one line, or an `allow` in `Cargo.toml`.

### W2

**A suppression outside Rust gives its reason on the same line or the comment line above.**

This covers `shellcheck disable`, `noqa`, `biome-ignore`, `eslint-disable`, `@ts-ignore` and its
kind, and `type: ignore` (`ty: ignore` too).

**Why:** without the reason, nobody can tell when the suppression can go.
**Checked by:** `scripts/rules.sh`.
**Example:** `import_session.py` names the one code and says why:

```python
import hermes_bootstrap  # noqa: F401  (PM dependency activation, as every Hermes entry point does)
```

### W3

**The number of suppressions does not rise.**

**Why:** each suppression is easy to justify alone, and together they turn the lints off.
**Checked by:** `scripts/rules.sh --all`, against the merge base. It counts `#[allow]`, `#[expect]`
and the directives of [W2](#w2); the total may not rise unless the owner applies the `rules-change`
label. Left out is the
`#![expect(clippy::unwrap_used, reason = "...")]` that heads a file under `crates/*/tests/` or
`crates/*/src/bin/`, which each new test binary needs.
**Example:** `text::head` replaced the `string_slice` suppressions around byte-index slicing, because
it cannot cut inside a character:

```rust
text.split_at(text.floor_char_boundary(max)).0
```

`rustix::process` replaced the `unsafe` calls to `libc::kill` in the same way.

### W4

**A workaround for someone else's limitation is tagged `WORKAROUND(docs/upstream/<file>)`.**

**Why:** a workaround can go only when the upstream project changes, so the code must say which
request to look at.
**Checked by:** `scripts/rules.sh`: the tag's file must exist, and a comment that says "workaround" or
"works around" needs the tag on that line or earlier in the same comment.
**Example:** first check that the limitation is upstream's; if the cause is in this repo, fix it here.
The pi-acp call that never shows its end has its request in `pi-and-pi-acp-requests.md`:

```rust
// WORKAROUND(docs/upstream/pi-and-pi-acp-requests.md): pi-acp hides the end of a call with an empty id.
```

### W5

**No `sleep` in tests; in product code each one is an `#[expect]`.**

**Why:** a sleep in a test guesses how long something takes. It fails on a slow machine and wastes
time on a fast one.
**Checked by:** Clippy `disallowed_methods`, configured in `clippy.toml`.
**Fix:** wait for the state itself, under a deadline. `tests/sync.rs` does this through one helper:

```rust
wait_until("A and B connect", T.timeout(), || /* both report the connection */);
```

If no state shows it, add a seam that does. In product code that has to wait, such as a poll
interval, use `#[expect(clippy::disallowed_methods, reason = "...")]`.
**Not:** a longer sleep, a retry around the test, or another call that only waits for time to pass.

## Failure handling

### F1

**A result is not thrown away.**

**Why:** a discarded error leaves the program running in a state nobody chose, and nobody is told.
**Checked by:** Clippy `let_underscore_must_use`, `let_underscore_future`, `unused_result_ok`, and
`scripts/rules.sh` for the patterns that hide a result from them: `let (Ok(()) | Err(_)) =` and the
match arm `Ok(()) | Err(_) => {}`, with `_` or `..` in either as well.
**Fix:** propagate the error with its context. The engine's start does this for the saved counts:

```rust
// Wrong
snap.counts = store.counts().unwrap_or_default();
// Right
snap.counts = store.counts().context("counting the saved chats")?;
```

If a failure is harmless, handle it by name in one place and say why. `queue` in `acp.rs` returns
whether the line was taken, and its doc says why a caller may ignore a `false`.
**Not:** `drop(result)`, `.ok()`, `unwrap_or_default()`, an unused `_name` binding, or an empty
`if let Err(_)`. Clippy does not catch all of these; they break the rule all the same.

### F2

**Changed code does not say "fallback", "falls back", "degraded", "best effort", "for now" or "carry on without".**

**Why:** these words usually mark the place where a missing required part is passed over.
**Checked by:** `scripts/rules.sh`, on changed lines, comments and text included. It also matches
"fall back to" and "falling back". A call to someone else's `.fallback(` method passes.
**Example:** check what the code does. If it goes on without a required part, make that terminal
([F3](#f3)). If it does not, say what happens: a comment in `acp.rs` that called a branch "a
fallback" says "The dispatcher publishes a reason before it ends, so it died without one."

### F3

**A failed required part stops the host; it is never logged and passed over.**

**Why:** a failure that is only logged looks like success to the owner, and the damage shows later
and somewhere else.
**Checked by:** review. A program cannot tell a wrong "log, then continue" from a legitimate one.
**Fix:** return the error, and stop what was already started. `StartedGroup::finish` in
`runtime/process.rs` records a runtime's process before the rest of its start; if the record cannot
be written, it stops the process group and fails the start. The engine opens `host.log` the same way:

```rust
// Wrong
.open(layout.host_log()).ok();
// Right
.open(layout.host_log())
.with_context(|| format!("opening {}", layout.host_log().display()))?;
```

**Not:** a warning and an `Option` that the rest of the code checks for `None`.

## Tests

### T1

**`#[ignore]` gives a reason.**

**Why:** an ignored test without a reason is a deleted test that still looks like coverage.
**Checked by:** Clippy `ignore_without_reason`.
**Fix:** make the test run by default. If it cannot, say what it needs: `#[ignore = "installs the
runtimes"]` in `tests/live_approvals.rs`.
**Not:** ignoring a test because it fails. Fix the code or the test.

### T2

**Every ignored test is run by a named CI job.**

**Why:** a test that only runs by hand stops being run, and then stops being true.
**Checked by:** review only until its check lands.
**Fix:** remove what keeps the test out of CI, then add it to a job. `live_browser` needed browser
paths for Linux; with those, the `EVY Live (scripted model)` job runs it by name.
**Not:** a README line that asks people to run it before they merge.

### T3

**A test does not read the environment to decide whether to run.**

**Why:** a test that skips itself passes, so a missing part looks like a success.
**Checked by:** review only until its check lands. The planned `require_live()` in `test-support`
will be the one place that reads it, and will panic when a required part is missing.
**Fix:** let the test fail when its part is missing. If it cannot run everywhere, use `#[ignore]` with
a reason and a CI job. The desktop scenes behind `EVY_LIVE=1` printed "skipped" and passed when their
setting was invalid; they and their switch were deleted.
**Not:** an early `return`, with or without a printed line.

### T4

**Every fixture is read by a test, and none is a copy of another tracked file.**

**Why:** an unread fixture proves nothing. A test that compares a file with its copy fails only when
someone edits one of them, and then asks for the same edit twice.
**Checked by:** `scripts/rules.sh`.
**Example:** the desktop settings test reads the packaged `config/desktop.json`, not a copy under
`config/fixtures/`.

### T5

**A new or changed test fails when the code it covers is broken.**

**Why:** a test that cannot fail costs time and gives false confidence.
**Checked by:** review only until its check lands (mutation testing of changed engine code).
**Fix:** break the code by hand once and watch the test fail, and assert the result. `classifier_cost`
printed its time and memory budgets beside the measurements and passed whatever they were; it asserts
them.
**Not:** asserting that a call returned, or copying the code's output into the expected value unread.

### T6

**A new or changed test is not flaky.**

**Why:** a test that fails at random teaches everyone to rerun, and can hide a real race.
**Checked by:** review only until its check lands (repeated runs of changed tests).
**Fix:** find the race; it may be in the product. `grants_two_first_opens_at_once_create_one_schema`
failed with "database is locked" because SQLite does not apply the busy timeout to the switch to WAL.
`set_pragma` in `store.rs` waits for the other writer, and the test did not need to change.
**Not:** a retry, a longer timeout, or running the test alone.

### T7

**An inline `#[cfg(test)]` module is at most 300 lines.**

**Why:** long inline tests hide the size of the code and get in the way of reading it.
**Checked by:** `scripts/rules.sh`.
**Example:** the tests of `engine/policy.rs` are in `engine/policy/tests.rs`, behind one declaration:

```rust
#[cfg(test)]
mod tests;
```

### T8

**A unit test covers something no integration test already does.**

**Why:** a second test of the same behaviour finds no new bug and doubles the cost of a change.
**Checked by:** review.
**Fix:** look for the behaviour in `tests/` first, and add the missing assertion there. A unit test
that rendered a profile twice and compared the text was deleted, because the Pi and Hermes adapter
tests already compare the written files with a separate render.
**Not:** keeping both because one is faster, or deleting the one that covers more.

## Size, layering and cycles

### S1

**A function is at most 150 lines.**

**Why:** a long function hides its steps, and a change to one step can break another unseen.
**Checked by:** Clippy `too_many_lines`.
**Fix:** extract the steps that have their own name. The desktop's 241-line `render_approval` became
`render_choices`, `render_question_body`, `render_details`, `question_caption`, `fact_row` and
`answer_status`. If a step has no name, look for state that should be a type.
**Not:** `part_one` and `part_two`, a closure or macro that hides the lines, or an `#[expect]`.

### S2

**A file over 1,000 lines does not grow, and a file under it does not cross it.**

**Why:** a large file collects unrelated things because it is the easiest place to add one more.
**Checked by:** `scripts/rules.sh --all`, against the file's length at the merge base. A renamed file
keeps its length there. The owner's `rules-change` label lets an increase through.
**Example:** `engine/policy.rs` went from 2,762 lines to 730 when its operation type moved to
`policy/operation.rs` and its tests to `policy/tests.rs`.

### L1

**Contracts, model and shared names do not import behaviour.**

**Why:** everything imports them. One import back up ties most of the host into a single cycle.
**Checked by:** review only until its check lands (a leaf crate, so Cargo rejects the cycle).
**Fix:** move the type to its only user, or move the shared name down. The intent contract is in
`engine/intent/contract.rs`, beside the code that uses it, and `RuntimeKind` is in `runtime_names.rs`,
which imports only `contracts`.
**Not:** a `pub use` at the old path, which keeps the cycle, or a trait that only hides the import.

### L2

**Inside `evy-host`, modules import only downward.**

**Why:** an upward import means that neither module can be read, tested or changed alone.
**Checked by:** review only until its check lands. The planned `scripts/layers.toml` will declare the
order.
**Fix:** put the shared type in the lower module. `Verb`, `Outcome` and `Denial` are words of the hook
contract, so they are in `contracts.rs`, and both the engine and the HTTP route import them from there.
**Not:** a second copy of the type, or a callback passed down only to avoid the import.

### L3

**The largest import cycle does not grow.**

**Why:** the engine loop is one actor in several files, and it is the only cycle allowed.
**Checked by:** review only until its check lands.
**Fix:** a new engine file takes what it needs as arguments and returns a result, as
`engine/clock.rs` and `engine/facts.rs` do. Only the loop's own steps add an `impl Core` block.
**Not:** reaching into `Core` from a helper because the field is visible.

### L4

**`evy-desktop` uses `evy_host::api` and a few listed helpers.**

**Why:** the desktop is a client. If it reads the host's internals, they cannot change without it.
**Checked by:** review only until its check lands, which will also hold the list.
**Fix:** add what the view needs to `api` as display data. The transcript shows `api::ToolView`, not
the tool record the store keeps.
**Not:** making a host module `pub` for one view, or rebuilding a host rule in the desktop.

### L5

**No `super::super::`, and nothing is `pub` that the crate does not export.**

**Why:** a path that climbs two levels breaks when a file moves. A `pub` that nothing outside can
reach tells the reader about an interface that does not exist.
**Checked by:** `scripts/rules.sh`; rustc `unreachable_pub`.
**Fix:** name the module from the crate root, and give the item the smallest visibility that compiles:

```rust
// Wrong: use super::super::{inside, normalize, resolve};
use crate::engine::facts::{inside, normalize, resolve};
```

Use `pub(super)` for the parent module and `pub(crate)` for the crate.
**Not:** a `pub use` that makes the item reachable, or `super::{super::x}`.

### L6

**A value both the hooks and the host need comes from `config/contracts`.**

**Why:** the hooks are Python and TypeScript and the host is Rust, so no compiler notices when one
copy changes.
**Checked by:** review only until its check lands. `the_hooks_block_with_the_contracts_texts` already
ties the texts a hook blocks with to `preflight.json`; it does not cover every shared value.
**Fix:** put the value in the contract file and tie the hook's copy to it with a test. The sentence a
hook shows when EVY gives no usable answer is `denials.unavailable` in `config/contracts/preflight.json`.
**Not:** a literal in the hook with a comment that asks people to keep it the same.

## Build and checks

### B1

**The build has no warnings.**

**Why:** one tolerated warning hides the next one.
**Checked by:** `warnings = "deny"` in the lint tables of `Cargo.toml`, in every cargo command: rustc,
Clippy and rustdoc. The linker's own messages (`linker_messages`) stay warnings.
**Fix:** remove the cause. For a deprecated call, move to its replacement; for an unused item, delete
it with whatever only it used.
**Not:** turning the warning off for the workspace, or a `_` prefix on something that should be deleted.

### B2

**`check.sh` and CI run the same checks.**

**Why:** a check in only one of them is found too late or not at all.
**Checked by:** `scripts/rules.sh`. Each CI step that runs a command says in a comment on its name
which check of `scripts/check.sh` it is, and the step and the check must share a telling word of the
command. The script's header lists the markers.
**Fix:** put the check in a script, call it from both, and mark the CI step. Clippy is
`scripts/clippy.sh` in `scripts/check.sh`, in CI and in the pre-push hook:

```yaml
- name: Clippy # check: clippy
  run: scripts/clippy.sh
```

**Not:** `# CI only` on a step that can run locally.

### B3

**The git hooks are installed (`prek install`).**

**Why:** without them, a violation is first seen in CI.
**Checked by:** `scripts/check.sh`, which stops before its checks. The Claude Code session hook installs them when they are missing.
**Fix:** run `prek install` once in each clone. If `prek` is missing, install it first;
`scripts/versions.env` names the version CI uses.
**Not:** `git commit --no-verify`, or removing a hook that is slow.
