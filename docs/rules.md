# Rules

This file owns every rule. `AGENTS.md` lists them in one line each, and a failing check names the
rule's id. Fix the cause the rule points at; do not quiet the check.

The standing rules are in [`AGENTS.md`](../AGENTS.md).

## How to read an entry

- **Checked by** says what fails. "Review" means that no program can check the rule.
- **Fix** and **Not** are the right fix and the tempting wrong one. The scripts print both with each
  violation, joined to one line, so each is one paragraph that makes sense alone. **Example** has the
  rest.
- `scripts/rules.sh --all` compares some rules (C2, F2, W3, S2) with the merge base of the base
  branch: the one a branch is stacked on, else the default branch. On the default branch itself there
  is nothing to compare: the pull request was the check.
- Changing a check, a threshold or this file needs the owner and the `rules-change` label. The
  `EVY Rules change` job fails without it; `scripts/rules-change.sh` says which files count. The job
  runs the base branch's workflow and script, so a pull request cannot edit the check it has to pass,
  and the job does not run on the pull request that introduces it.
- The same label lets a needed increase of W3 or S2 through: the `EVY Rules` job then prints each one
  as allowed and passes, and every other rule still fails. `scripts/check.sh` and local runs always
  fail on an increase.
- The owner decides on that label, and applies it or tells an agent to. An agent never applies it on
  its own judgement. This is a written rule: GitHub lets anyone with triage rights apply it, an agent
  that uses the owner's `gh` login included, and nothing checks who did.

## Comments

### C1

**A `TODO`, `FIXME`, `HACK` or `XXX` carries a link, or is not written.**

**Why:** a marker without a link has no owner and nothing ever closes it.
**Checked by:** `scripts/rules.sh`.
**Fix:** do it now, or put the link of its issue on the same line.
**Not:** rewording the marker so the check misses it.
**Example:** `// TODO(https://github.com/<owner>/<repo>/issues/<n>): <what is left>`.

### C2

**A comment describes the code, not its history.**

**Why:** the reader has only the present code. What it replaced is in git, and a comment about it is
wrong at the next change.
**Checked by:** `scripts/rules.sh`, on changed lines.
**Fix:** say what the code does today, and leave its history to the commit message.
**Not:** a synonym that still tells the history.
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
**Fix:** say what the module owns, and move each detail to the item it describes.
**Not:** the overflow in a `//` block, or lines joined to fit.
**Example:** the fake agent's flags are documented on its `Args` fields, and its header only points
there.

### C4

**No commented-out code.**

**Why:** it is never compiled or tested, and the reader cannot tell whether it matters.
**Checked by:** `scripts/rules.sh`, by a heuristic, and Ruff's `ERA001` for Python.
**Fix:** delete it, git keeps it.
**Not:** `#[cfg(any())]`, `if false`, or an unused function that holds it.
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
and give the reason, as `process_group.rs` does:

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
**Fix:** fix the finding, or write the reason after the directive or on the comment line above it.
**Not:** a filler reason such as "needed".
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
**Fix:** write code the lint accepts, or offset the increase; one that is needed takes the owner's
`rules-change` label.
**Not:** one existing suppression widened to cover more code.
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
**Fix:** write `WORKAROUND(docs/upstream/<file>)` with the file that describes the limitation.
**Not:** rewording the comment, or an empty file.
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
**Fix:** wait for the state itself, under a deadline. `tests/sync.rs` does this with
`evy_test_support::waits`:

```rust
waits::until("A and B connect", T.timeout(), || /* both report the connection */).await;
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
**Fix:** handle or propagate the error; where discarding it is right, use `let _ =` under
`#[expect(clippy::let_underscore_must_use, reason = "...")]`, or a helper such as `channel::tell`.
**Not:** another pattern Clippy does not see, `drop(result)`, `.ok()`, `unwrap_or_default()`, an unused
`_name` binding, or an empty `if let Err(_)`.
**Example:** the engine's start propagates the error of the saved counts with its context:

```rust
// Wrong
snap.counts = store.counts().unwrap_or_default();
// Right
snap.counts = store.counts().context("counting the saved chats")?;
```

If a failure is harmless, handle it by name in one place and say why. `queue` in `acp.rs` returns
whether the line was taken, and its doc says why a caller may ignore a `false`. Clippy does not catch
all the wrong fixes above; they break the rule all the same.

### F2

**Changed code does not say "fallback", "falls back", "degraded", "best effort", "for now" or "carry on without".**

**Why:** these words usually mark the place where a missing required part is passed over.
**Checked by:** `scripts/rules.sh`, on changed lines, comments and text included. It also matches
"fall back to" and "falling back". A call to someone else's `.fallback(` method passes.
**Fix:** repair the missing part or stop with an error, and in prose name what really happens.
**Not:** a synonym for the same behaviour.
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

**Every ignored test is run by a named CI job or the pre-push hook, except the ones listed with a reason.**

**Why:** a test that only runs by hand stops being run, and then stops being true.
**Checked by:** `scripts/ignored-tests.sh`, in `scripts/check.sh` and by the pre-push hook. A job or the
hook selects its ignored tests with a profile of `.config/nextest.toml`, and the script asks nextest
which tests that is. A test neither selects must be in `scripts/manual-tests.json`, with what it needs
that no hosted runner and not every developer's computer has. An entry fails when its test is gone or
something runs it. The limits: it sees the tests of the platform it runs on, and it proves that a
command in a workflow or in `scripts/pre-push.sh` selects the test, not that it runs. An `if: false` or
a `continue-on-error` passes it, and so does a hook that is taken out of `.pre-commit-config.yaml`;
those files need the owner's label, so that part is review. The hook leaves out the live tests on the
scripted model, which take 20 minutes: `scripts/pre-push.sh --live` runs them, when someone asks for them.
**Fix:** remove what keeps the test from running unattended, then add it to the profile of a job or of
the hook.
**Not:** an entry in the list for a test that a runner or the hook could run.
**Example:** `live_browser` needed browser paths for Linux; with those, `EVY Live smoke` runs one of its tests. What is not a test, such as a generator, is a cargo example.

### T3

**A test does not read the environment to decide whether to run.**

**Why:** a test that skips itself passes, so a missing part looks like a success.
**Checked by:** Clippy `disallowed_methods` and `disallowed_macros`, configured in `clippy.toml`, for
`std::env::var` and its kin and for `option_env!`. No line shows whether a read configures a test or
decides that it runs, so test code reads no variable at all. Only
`crates/test-support/src/environment.rs` does, and its functions return what the test needs or panic;
none returns an `Option` or a `bool`, and a change to it needs the owner's label. `env!` is fixed by
the build and passes. The limits: a test that looks for a file or a port and returns early is not
seen, nor is one that asks the settings the host resolved.
**Fix:** let the test fail when its part is missing: ask `crates/test-support/src/environment.rs` for
it, and use `#[ignore]` with a reason, and a CI job or the pre-push hook, if not every machine has it.
**Not:** an early `return`, with or without a printed line, or the same read behind a helper elsewhere.
**Example:** the classifier's tests ask for their parts, and the failure says which script fetches
them:

```rust
environment::required_part("EVY_TEST_CATBOOST_LIBRARY", place, "run scripts/fetch-classifier.sh")
```

The desktop scenes behind `EVY_LIVE=1` printed "skipped" and passed when their setting was invalid;
they and their switch were deleted.

### T4

**Every fixture is read by a test, and none is a copy of another tracked file.**

**Why:** an unread fixture proves nothing. A test that compares a file with its copy fails only when
someone edits one of them, and then asks for the same edit twice.
**Checked by:** `scripts/rules.sh`. `scripts/lib/fixture-readers.awk` lists what counts as a read:
`include_str!`, a file read, or a path that code uses. A comment, a message, and a path bound to a
name nothing uses do not count.
**Fix:** load the fixture in the test that needs it, or delete the file; read the original of a copy.
**Not:** a mention that loads nothing, or a changed byte in a copy.
**Example:** the desktop settings test reads the packaged `config/desktop.json`, not a copy under
`config/fixtures/`.

### T5

**A new or changed test fails when the code it covers is broken.**

**Why:** a test that cannot fail costs time and gives false confidence.
**Checked by:** review.
**Fix:** break the code by hand once and watch the test fail; if it passes, add the assertion that
fails.
**Not:** asserting that a call returned, or copying the code's output into the expected value unread.

### T6

**A new or changed test is not flaky.**

**Why:** a test that fails at random teaches everyone to rerun, and can hide a real race.
**Checked by:** `scripts/stress-changed.sh`, by the pre-push hook and by `scripts/check.sh --changed`; the
hook repeats the live tests too, and `EVY Live install` those of `live_install`. It runs the tests in the files and modules the branch changes 20 times, and those that share a
changed support file as well. When they are too many it runs them fewer times, or for live tests not
again, and says so; the script's header has the limits. A changed test file that selects no test fails. It does not repeat the tests of code that
changed without them.
**Fix:** find the race, in the test or in the product, and wait for the state itself.
**Not:** a retry, a longer timeout, or running the test alone.
**Example:** `grants_two_first_opens_at_once_create_one_schema` failed with "database is locked" because
SQLite does not apply the busy timeout to the switch to WAL. `set_pragma` in `store.rs` waits for the
other writer, and the test did not need to change.

### T7

**An inline `#[cfg(test)]` module is at most 300 lines.**

**Why:** long inline tests hide the size of the code and get in the way of reading it.
**Checked by:** `scripts/rules.sh`.
**Fix:** move the module to a sibling `tests.rs`.
**Not:** a split into two inline modules.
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
**Fix:** move out a part that has its own name, with its tests, to offset the increase; one that is
needed takes the owner's `rules-change` label.
**Not:** a `helpers.rs`, or lines joined to fit.
**Example:** `engine/policy.rs` went from 2,762 lines to 730 when its operation type moved to
`policy/operation.rs` and its tests to `policy/tests.rs`.

### L1

**Contracts, model and shared names do not import behaviour.**

**Why:** everything imports them. One import back up ties most of the host into a single cycle.
**Checked by:** Cargo; `scripts/layers.sh`. They are the crate `evy-contracts`, which the host and
the desktop depend on, so Cargo refuses the way back as a cycle. Cargo would still allow a crate
that does not use it, and a dev-dependency even on the host; the script refuses every crate of the
workspace, of any kind.
**Fix:** move what needs the other crate out of `evy-contracts`, to its user.
**Not:** a rename of the dependency, a copy of its code, a `pub use` at the old path, which hides the
owner, or a trait that only hides the import.
**Example:** the intent contract is in `engine/intent/contract.rs`, beside the code that uses it, and
`RuntimeKind` is in `evy_contracts::runtime_names`. `now_ms` and `new_id` read the clock, so they are in
the host's `fresh.rs` and not beside the records they stamp.

### L2

**Inside `evy-host`, modules import only downward.**

**Why:** an upward import means that neither module can be read, tested or changed alone.
**Checked by:** `scripts/layers.sh`. `order` in `scripts/layers.json` lists the top-level modules,
lowest first. The files of one module may import each other; L3 covers them. A new module needs its
place, and `#[path]` is refused outside the tests, since the script knows a module by where its file
is. The host's binaries are not checked: nothing imports them.
**Fix:** move what is shared to the lower module, or the code that needs it to the higher one.
**Not:** a second copy, a callback that only hides the import, a new order that fits the import, a
module put in another's folder to avoid its place in the order, or `include!`, which hides a file too.
**Example:** `Verb`, `Outcome` and `Denial` are words of the hook contract, so they are in
`evy-contracts`, and both the engine and the HTTP route import them from there.

### L3

**No import cycle, except the ones listed with a reason.**

**Why:** the engine loop is one actor in several files, and it is the only cycle allowed.
**Checked by:** `scripts/layers.sh`, in every crate. `cycles` in `scripts/layers.json` names each
member, so a cycle that gains a module fails. One member, the `hub`, may import the others and they
it; every other import inside the cycle is in `edges`, with its reason. An entry that is no longer
true fails too. The limit: the engine's steps also call each other's methods on `Core`, which is no
import, so the script does not see that. It does not judge imports to and from the hub either. L3 is
all a new crate gets, and the host's binaries are outside it.
**Fix:** move what both need into a module that imports neither, or pass it as an argument.
**Not:** a longer list of cycles or edges, the same import through the hub, or reaching into `Core`
from a helper because the field is visible.
**Example:** `chat_view/question.rs` holds what a question asks, so `approval.rs` and `chat_view.rs` both
import it. `engine/turn_state.rs` does the same for the turn, the scheduler and the supervisor. A new
engine file takes what it needs as arguments and returns a result, as `engine/clock.rs` and
`engine/facts.rs` do. Only the loop's own steps add an `impl Core` block.

### L4

**`evy-desktop` uses `evy_host::api` and a few listed helpers.**

**Why:** the desktop is a client. If it reads the host's internals, they cannot change without it.
**Checked by:** `scripts/layers.sh`. `desktop` in `scripts/layers.json` is the list, with a reason
for each path; one that nothing uses any more fails too. So that nothing gets round it, `api` has no
`pub use`, and `evy-host` and `evy-contracts` are the only crates of the workspace among the app's
`[dependencies]`. The desktop's `tests/` and dev-dependencies are outside this rule.
**Fix:** add what the view needs to `evy_host::api` as display data, or put what is plain data for both
in `evy-contracts`.
**Not:** a longer list, a re-export or a type alias, a crate that passes the host on, a host module made
`pub` for one view, or a host rule rebuilt in the desktop.
**Example:** the transcript shows `api::ToolView`, not the tool record the store keeps, and `short_id`
is in `evy-contracts`.

### L5

**No `super::super::`, and nothing is `pub` that the crate does not export.**

**Why:** a path that climbs two levels breaks when a file moves. A `pub` that nothing outside can
reach tells the reader about an interface that does not exist.
**Checked by:** `scripts/rules.sh`, also where a `use` tree splits the path; rustc `unreachable_pub`.
**Fix:** write the path from `crate::`, and give the item the smallest visibility that compiles:
`pub(super)` for the parent module and `pub(crate)` for the crate.
**Not:** a re-export that hides the distance or makes the item reachable, or `super::{super::x}`.
**Example:**

```rust
// Wrong: use super::super::{inside, normalize, resolve};
use crate::engine::facts::{inside, normalize, resolve};
```

### L6

**A value both the hooks and the host need comes from `config/contracts`.**

**Why:** the hooks are Python and TypeScript and the host is Rust, so no compiler notices when one
copy changes.
**Checked by:** tests, in two steps. Both hook suites compare all their hook sends, reads and shows
with `config/fixtures/hooks/wire.json`, and the tests in
`crates/evy-host/src/tools/permissions/tests.rs` hold that file to
`config/contracts/preflight.json`, with a case for each of its words.
**Fix:** put the value in the contract file and tie the hook's copy to it with a test. The sentence
a hook shows when EVY gives no usable answer is `denials.unavailable` in
`config/contracts/preflight.json`, and the field in which Pi's hook reports an MCP server's
structured content is `report.structured_content`.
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
**Checked by:** `scripts/rules.sh`. The names `scripts/check.sh --list` prints have to be the ones the
workflows run with `scripts/check.sh --only <name>`. `ONE_SIDED` in `scripts/rules.sh` names the
exceptions, each with where it does run and why not in the others: a check too slow for CI runs in the
pre-push hook, whose names `scripts/pre-push.sh --list` prints (the live ones run only with `--live`). An entry fails when the check runs
anywhere else than it says. The limits: a step that `if: false` skips passes, and a step that
runs a command of its own is not seen; `.github/` needs the owner's label, so both are review. The
checks are the same, not the platform: CI runs them on Linux, and only `scripts/check.sh` and the
pre-push hook, on the owner's Mac, check the macOS build.
**Fix:** make it a check of `scripts/check.sh`, and run it in CI with `scripts/check.sh --only <name>` as
the whole command.
**Not:** the check's command written out in the workflow, or an entry in `ONE_SIDED` for a check that is
fast enough for CI.
**Example:**

```yaml
- name: Clippy
  run: scripts/check.sh --only clippy
```

### B3

**The git hooks are installed (`prek install`).**

**Why:** without them, a violation is first seen in CI.
**Checked by:** `scripts/check.sh`, which stops before its checks. The Claude Code session hook installs them when they are missing.
**Fix:** run `prek install` once in each clone. If `prek` is missing, install it first;
`scripts/versions.env` names the version CI uses.
**Not:** `git commit --no-verify`, or removing a hook that is slow.

A throwaway line that tests EVY Rules change.
