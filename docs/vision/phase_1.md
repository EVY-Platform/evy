[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md)

# Phase 1: Personal intelligence

See [Completion criteria](roadmap.md#phase-1-personal-intelligence) in the roadmap.

## Hot-swappable agent runtimes

EVY does not lock users into a single agent runtime. Users can hot-swap between runtimes on EVY's allowlist while EVY keeps schedules, permissions, channels and history intact; runtimes join the allowlist by supplying install instructions, an adapter and passing EVY's conformance checks. See [LLM agent runtimes](llm_runtimes.md) for the required runtime features, allowlist criteria and candidate evaluation.

## Research remaining

- Define EVY's [runtime interface, install manifest format and conformance test suite](runtime_interface.md). Test with Pi Durable and Hermes initially on low-cost mobile devices and laptops for scheduled jobs, a restart mid-task, a tool call limited to one folder, an approval prompt and hot-swapping between them without losing state.
- Benchmark Pi Durable and Hermes in resource-constrained containers across three profiles:
  - Base (512 MB RAM, 0.5 CPU): core agent loop, tools, scheduling and recovery without a local browser.
  - Local browser (1 GB RAM, 1 CPU): browser automation running inside the container.
  - Remote browser on small devices (512 MB RAM, 0.5 CPU): connect to [Browserless](https://www.browserless.io/) or [Browser Use](https://browser-use.com/) (whichever offers the best APIs) so low-RAM devices can still run browser tasks.
- Try single, mixed and ambiguous requests. Record routing accuracy, false activations, completion time, full model calls and remote spend. Compare a local classifier with a small model.
- Pair a phone from outside the home network. Start a task in one channel and continue it in another. Repeat with EVY running on a standalone phone.
- Disconnect one channel and confirm the other still works. Then revoke the paired phone's access and confirm it can no longer reach the computer.
- Request private task history from an unknown sender and from a group chat. EVY should reject both requests. Resend an authorised message and confirm EVY takes the requested action only once.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows and permissions](tools.md#workflows-and-permissions)
