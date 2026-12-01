[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md)

# Phase 1: Personal intelligence

See [Completion criteria](roadmap.md#phase-1-personal-intelligence) in the roadmap.

## Hot-swappable agent runtimes

We do not want EVY locking users into one agent runtime, and we do not need to invent another agent protocol when open ones already cover the wire. Each allowlisted runtime owns its model loop, planning and retries, and delegates every tool invocation to EVY. EVY keeps the user's schedules, permissions, channels, history, sandbox and local model proxy, then talks to the runtime over existing standards:

| Standard | Used for |
| --- | --- |
| MCP | EVY-gated tools (memory, schedules, history search, connectors) |
| Zed/JetBrains ACP | Workspace file operations through EVY on every adapter, plus optional local subprocess control |
| Open Responses | Inference through EVY's local model and egress proxy |
| AG-UI | Optional event streaming to EVY clients |
| A2A | Delegating tasks to external agents (not controlling EVY's own runtime) |

Users can swap between allowlisted runtimes without losing tasks, permissions or history. A runtime joins the allowlist with an ACP-compatible signed install manifest, an adapter and a passing run of EVY's conformance suite. See [LLM agent runtimes](llm_runtimes.md) and [Runtime interface](runtime_interface.md) for the contract and candidate scores.

## Local tool and credential broker

Phase 1 delivers EVY’s own on-device tool and credential broker. Every tool call, including calls from extensions and subagents, goes through EVY. The runtime receives a read-only bundle, private session storage and a broker channel. EVY serves workspace files through ACP and runs shell commands in separate jobs with scoped inputs. EVY binds each run to its user, grants and egress policy and attaches provider credentials only to approved outbound requests. See [credential brokers to evaluate](tools.md#credential-brokers-to-evaluate) for reuse options and device tests.

Ship a signed preset list of trusted tools, starting with EVY's own ACP text read/write handlers and its history and clarification tools. Validate the tool release first, then assess the proposed action against the authenticated user's request. Deterministic code rules handle clear cases without calling a model. Decision models and LoRA-trained intent models categorise ambiguous actions and pick which permissions to check. The classifier is reasoning-blind: it sees only the authenticated user request, the pinned tool schema and the concrete proposed arguments, never the runtime's justification or prior tool outputs. Code validates the concrete operation and enforces live grants before execution. See the [broker contract](runtime_interface.md#local-tool-and-credential-broker) and [tool verification paths](phase_2.md#tool-verification).

## Research remaining

- Finish EVY's [runtime interface, install manifest and conformance suite](runtime_interface.md). Test it with Pi Durable and Hermes on low-cost mobile devices and laptops: scheduled jobs, a mid-task crash and restart, a tool limited to one folder, an approval prompt and hot-swapping between the two without losing state.
- Benchmark Pi Durable and Hermes in resource-capped containers across three profiles (limits cover the EVY host and runtime worker, excluding local LLM weights; measure whether the decision or LoRA intent model fits inside the container limit or shares the model server):

| Profile | Limits | What runs |
| --- | --- | --- |
| Base | 512 MB RAM, 0.5 CPU | Agent loop, tools, scheduling and recovery, no local browser |
| Local browser | 1 GB RAM, 1 CPU | Browser automation inside the container |
| Remote browser | 512 MB RAM, 0.5 CPU | Browser tasks offloaded to [Browserless](https://github.com/browserless/browserless) (freemium cloud, open Docker image for local runs) |

- Test intent separately from tool routing. Give a trusted tool both read and send permissions, ask only for a summary, and verify EVY reads the notes and refuses to send them. Measure false allows, false denials, clarification rate and latency on the base device. Benchmark ranged ACP reads and one brokered search with identical model-visible output.
- Send single, mixed and ambiguous requests. Measure routing accuracy, false activations, completion time, full model calls and remote spend. Compare a local classifier against a small model.
- Pair a phone from outside the home network. Start a task in one channel and continue it in another. Repeat with EVY running standalone on the phone.
- Disconnect one channel and confirm the other keeps working. Revoke the paired phone's access and confirm it can no longer reach the computer.
- Ask for private task history from an unknown sender and from a group chat, and confirm EVY rejects both. Resend an authorised message and confirm EVY runs the action once.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows and permissions](tools.md#workflows-and-permissions)
