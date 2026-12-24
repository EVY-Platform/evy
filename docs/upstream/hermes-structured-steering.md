# Hermes: a structured answer to a steering message over ACP

DRAFT, not posted. Three items for `NousResearch/hermes-agent`; each stands on its own.

Sources: Hermes at `2e0157dd` (1.0.0), pi-acp at `47dacdf9`. Probes on 24 December 2026, macOS, a scripted model, through `hermes -p <profile> acp` and a running gateway; session ids removed.

---

## 1. Answer `/steer` with data, not only with text

**What happens.** `hermes acp` runs `GatewayACPAgent`: `HermesACPAgent()` without a session manager returns one (`acp_adapter/server.py:285-289`). In it, a client reaches the running turn only with a second `session/prompt` that starts with `/steer` (`acp_adapter/gateway_commands.py`, `_steer`). While the turn runs, Hermes answers at once with one `agent_message_chunk` and `end_turn`:

```
⏩ Steer queued for the active turn: Make it a steamboat instead.
```

The text after the colon is the message, cut at 80 characters. If no turn of this client has started, or it ended meanwhile, the same prompt is submitted as an ordinary one: it waits for the running turn and then runs by itself, and nothing says so.

**Why it is a problem.** The client has to match that sentence to know whether its message changed the running turn or will run on its own later. A new wording breaks it. The chunk also has no request id, so another answer to the command cannot be told from the reply it arrives in.

**What does not help.** A second `session/prompt` without `/steer` is queued. The probe got no answer to it in 10 s, and then it ran as its own turn. The answers "Redirected the active turn with your correction." and "Queued for the next turn. (n queued)" (`acp_adapter/server.py:785-805`) belong to the in-process agent, which `hermes acp` does not start.

**Ask.** One of:

- The `_session/steering` extension method that pi-acp has: advertised as `_meta.steering.supported` on `initialize`, answering `injected`, `promptRequired` or `failed`, and starting nothing when the client sends `idleBehavior: "promptRequired"`. The gateway's `session.steer` already returns what it needs (`gateway/session_busy_controls.py`, `correct`).
- The `delivery: "steer" | "queue"` field on `session/prompt` proposed for ACP v2 (agent-client-protocol PR 1261), once it lands.

`session.redirect` over the same method would serve a correction better than `session.steer`: it restarts only the model call under way, so the correction need not wait for the reply to end.

[hermes-agent#170980](https://github.com/NousResearch/hermes-agent/pull/170980), open on 25 December 2026, adds the first of the two.

**EVY does not steer Hermes.** A message sent during a Hermes task waits and runs next. [What EVY does when the change lands](../phase_1_specs.md#upstream-work-to-come-back-to) is in the Phase 1 specs.

## 2. The reply to a late steer is sent twice

A steer that arrives after the last tool result becomes a follow-up inside the same admission. Its reply streams as usual, and then arrives again as one chunk before `end_turn`. The probe's turn, in order:

```
"The ferry left the harbour at dusk. "
"At dawn it reached the island."
"Noted."
"\n\nNoted."
```

`_final_remainder` (`acp_adapter/gateway_reply.py`) compares the final text, which is the follow-up's alone, with everything the admission streamed. It is no continuation of that, so the whole text is sent again.

EVY does not steer Hermes, so it does not meet this today. A client cannot remove the second copy itself: a model may repeat itself, and only Hermes knows which it is.

**Ask.** Close the streamed segment when a follow-up starts, as `message.interim` does.

## 3. A queued prompt can start before the prompt ahead of it is answered

The reply of a queued prompt is projected by the event pump, and the response to the prompt that ended by the coroutine that waits for it. In one of two probes the queued prompt's first `agent_message_chunk` was written before that response. Updates carry only the session id, so the client adds that text to the wrong turn.

**Ask.** Write the response to a prompt before any update of the next admission in its session.
