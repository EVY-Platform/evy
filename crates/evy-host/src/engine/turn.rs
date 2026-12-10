//! One turn (owner: Task 10): ensure-session + prompt + record.
//!
//! 1. **Admit**: capture `base = Store::turn_ids(conversation)`. Ensure the native session for
//!    (conversation, runtime):
//!
//!    | Native session row | Action before prompting |
//!    | --- | --- |
//!    | none, conversation has no turns | `session/new`, then `Store::put_runtime_session` |
//!    | `seen_hash == history_hash(base)`, not dirty, loaded in this ACP connection | none |
//!    | `seen_hash` matches, not dirty, not loaded (runtime restarted) | `session/load` |
//!    | missing, `seen_hash` differs, or dirty | `import_history` under a fresh `evy-<uuid>`, then `session/load`; save the mapping only if the load succeeds, then `discard_session` the old id |
//!
//! 2. **Mark dirty** (`Store::mark_runtime_session_dirty`) *before* sending the prompt.
//! 3. Send the prompt; forward chunks to the UI in order.
//! 4. On `Done(EndTurn)`: `Store::commit_turn` (conversation record if this is its first turn,
//!    turn record, projections, session row clean only if nothing else arrived). Only then publish
//!    `TurnFinished`.
//! 5. On cancel, failure or a crashed runtime: write no record; the row stays dirty.
