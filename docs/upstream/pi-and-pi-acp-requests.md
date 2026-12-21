# Pi and pi-acp: requests from a host that runs Pi over ACP

DRAFT NOTES, not posted, and **not postable as written to Pi**. Pi's `CONTRIBUTING.md` says issues must use one of its templates, fit on one screen, and be written "in your own voice (do not use an LLM to generate text, if you must, follow up with a clearly AI labeled comment)"; issues from new contributors are auto-closed until a maintainer reopens them, and agent-generated issue spam gets accounts blocked. Use these notes as the facts for an issue the owner writes, one at a time. pi-acp has no contribution guide or templates.

Evidence: probes on 21 December 2026 against Pi 1.8.0 (`@earendil-works/pi-coding-agent`, published `dist/`) and pi-acp `69377cb5` (package 0.0.35), macOS, a scripted model. `<agent>` is the agent folder.

Context for every post: a desktop host runs Pi through pi-acp and decides every tool call itself, with one small extension on `tool_call` and `tool_result`. It runs pi-acp and `pi` with an isolated `HOME` and `PI_CODING_AGENT_DIR` so the owner's own skills and settings stay out.

## Recommendation per item

| Item | Upstream state (21 Dec 2026) | Recommendation |
| --- | --- | --- |
| (a) pi-acp storage | Open issue pi-acp#32; PR #111 (`PI_ACP_DATA_DIR`) closed by its author; still `homedir()` on `main` (`src/acp/paths.ts:10`) | Comment on #32 |
| (b) command environment | Pi#2088 closed: "you can override the bash tool to do this" | Do not post; use `shellCommandPrefix` or `spawnHook` |
| (c) conditional write | Nothing found | New issue, Contribution Proposal template |
| (d) required extension | Pi#12599 (dangling symlink skipped) and #11822 closed not planned | Optional; only with a short, concrete case |
| (e) disable auto-discovery | #6517, #11283 closed not planned; `!` exclusions already apply to discovered entries | Do not post; test the exclusion |
| (f) background processes | Pi#8225 closed not planned (maintainer: Pi "does not retain ownership of daemons created by completed commands") | Do not post; keep the host's own process marks |

## (a) pi-acp: comment on #32 "Support custom location for session-map.json"

pi-acp keeps `session-map.json` in `join(homedir(), ".pi", "pi-acp")` (`dist/index.js:454-461`), while Pi follows `PI_CODING_AGENT_DIR`. A host can only move pi-acp's state by changing `HOME`, which `pi` and every command then inherit. An environment variable (as #111 proposed), or deriving the folder from `PI_CODING_AGENT_DIR` when set, would let us keep `HOME` untouched for pi-acp.

## (b) Command environment: notes only

Commands get Pi's own environment (`getShellEnv`, `dist/utils/shell.js:201-212`). Our host rewrites each `bash` call to `<prefix>\n<command>` from its `tool_call` hook. `shellCommandPrefix` (`docs/settings.md:146`, `docs/shell-aliases.md:38-48`; joined with a newline at `dist/core/tools/bash.js:200`) does the same thing as a setting, applies to `!` commands too, and is the better place for a fixed `HOME`/`PATH` export. Its limits: values are shell text the host must quote, and the shell starts with Pi's environment before the prefix runs. `spawnHook` (`docs/extensions.md:2445-2456`) sets the real spawn environment but only for a `bash` tool an extension re-registers. Given #2088, switch the host to one of these rather than ask again.

## (c) Pi: new issue, "Contribution Proposal" (What / Why / How)

- **What:** an optional precondition on `write`, e.g. `expectedSha256` or `mustNotExist`, checked inside the file mutation queue just before writing.
- **Why:** `write` takes `{path, content}` and overwrites unconditionally (`dist/core/tools/write.js:8-11`, `30-47`). A host that approved a write against the file's content minutes earlier (the user was asked) cannot stop it overwriting a file that changed, or that appeared at a path that was empty. `edit` already fails safe because it must find `oldText` (`dist/core/tools/edit.js:103-127`). Read from source; not reproduced in a probe.
- **How:** a host adds the field by assigning onto `event.input` in `tool_call`; `write` compares the current hash (or uses a `wx` open for `mustNotExist`) and fails the call with a clear message. Whether the model should see the field in the schema is open.

## (d) Pi: required extension, notes for an optional issue

- Pi exits when an extension throws while loading (probed: `session/new` failed with `Failed to load extension "…": load throw`).
- A path in `settings.extensions` that does not exist is skipped (`collectFilesFromPaths`, `dist/core/package-manager.js:2243-2247`). Probe: `session/new` succeeded, a `bash` call `touch ran.txt` ran, stderr empty. A missing `-e` path is reported as an error instead (`dist/core/resource-loader.js:431-438`; not run).
- A throw in `session_start` goes to `emitError` (`dist/core/extensions/runner.js:828-854`). Probe: same result, the call ran.
- Ask, if posted: a `required` marker so a missing or failing extension stops startup like a load failure. Our host already waits for the extension to report in at `session_start`, so this is a convenience, not a blocker.

## (e) Auto-discovery: notes only

Extensions in `<agent>/extensions/` load even when `settings.extensions` lists paths (`dist/core/package-manager.js:2229-2230`). Probe: with an explicit list, an allowed `write` created `<agent>/extensions/planted.ts`, and the next `session/new` started a new `pi` that loaded it (the file it wrote held the new process id). From the source, `"!extensions/**"` in the agent folder's `settings.json` should switch discovered user extensions off (`isEnabledByOverrides`, `dist/core/package-manager.js:565-581`), with `+<path>` to keep a listed one. **Not tested.** If it works, the host adds it and nothing needs posting.

## (f) Background processes: notes only

Each command runs in its own process group (`dist/core/tools/bash.js:78-82`), tracked only while it runs (`89-90`, untracked at `143-144`); on SIGTERM/SIGHUP, RPC mode kills the tracked groups (`dist/modes/rpc/rpc-mode.js:292-294`). Probe: one command started `sleep 610 &`, `nohup sleep 611 &` and a `setsid` `sleep 612`; another was still running `sleep 613`. After a normal stop, and separately after SIGKILL of pi-acp, `sleep 613` was gone and the other three were still running ten seconds later under PID 1. This matches the maintainer's answer on #8225, so the host keeps its own marks.

---

## Before posting (for the owner)

- [ ] Write any Pi issue yourself, in your own words, from these notes; do not paste this text. Use the Contribution Proposal or Bug template, keep it to one screen, and avoid posting on a Friday to Sunday.
- [ ] Test `"!extensions/**"` (item e) and decide between `shellCommandPrefix` and per-call rewriting (item b) before anything else.
- [ ] Re-check on the latest releases: Pi is at v1.10.0 (11 December) and `main` is about 5,100 commits past our 1.8.0; pi-acp's latest release is v0.0.36 (9 December) and `main` is 84 commits past our pin.
- [ ] Line numbers are for the published `dist/` files; cite the TypeScript sources in the repository when posting.
- [ ] Not verified: (c) is from source only; the `-e` missing-path error and the `!extensions/**` exclusion were not run.
