[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md)

# Phase 5: Connected devices

See [Completion criteria](roadmap.md#phase-5-connected-devices) in the roadmap.

## Research remaining

- Which devices report their actual state after a command?
- Which device actions count as sensitive?
- Test switching a light and read its state with the internet disconnected. Interrupt the connection, return stale state and deny a command. Check what the user sees in each case.
- Switch a light and check its reported state. Read a sensor and detect a stale reading. Test the local command offline. Then simulate a grocery delivery after dark with the service connected and permission to turn on the light. Confirm the porch light comes on through the broker's code-only fast path (no decision or LoRA model call) and the kids receive the message asking them to help unpack.

Candidates · [Home devices](tools.md#home-devices)
