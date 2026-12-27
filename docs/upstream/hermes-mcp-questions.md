# Hermes: an MCP server's question reaches an ACP client without its call and, past four choices, without its choices

DRAFT, not posted. Target: `NousResearch/hermes-agent`, GitHub issues, one for each section. Evidence: the source of Hermes 1.1.1, read on 28 December 2026 (`tools/mcp/elicitation.py`, `tools/clarify_tool.py`, `acp_adapter/elicitation.py`).

## 1. More than four choices become text

**What happens.** When an MCP server asks with a field that has choices, Hermes passes them to the client only if there are at most four (`MAX_CHOICES`, `_choices` in `tools/mcp/elicitation.py`). For more it names them in the text, `(one of: Allow once, Always allow, ...; required)`, and waits for free text.

**Why it is a problem.** An ACP client that shows a permission card has nothing to offer: the card has only "Skip", which declines. Google's MCP servers ask before they send an email, with "Allow once", "Don't allow" and every lasting choice that applies, so an email can become impossible to send. A client that does take text has to read the choices out of a sentence.

**Ask.** Pass every choice on. The limit is for questions that the model writes. An ACP form (`elicitation/create`) and a permission request both take any number.

**What EVY does.** `acp/elicitation.rs` says that EVY takes a form, and `approval/google.rs` answers Google's question with the value `ALLOW_ONCE`, which Hermes accepts beside the label. It reads the list in the text only to see that this choice is offered.

## 2. The question does not say which call it is about

**What happens.** The request has an id of its own (`clarify-...`), and names the server only in its text, `google-mail asks: ...`. The id of the tool call that waits for the answer is not in it.

**Why it is a problem.** A client that has already decided about that call cannot tell for sure that the question is about it. With two calls to one server at once it can only count them. It also has to read the server's name out of a sentence that a new release may word differently.

**Ask.** Put the waiting call's id and the server's name in the request, for example in `_meta`.

**What EVY does.** `approval/google.rs` gives one answer for each call it allowed to that server.

## Before posting (for the owner)

- [ ] Run it again on the latest release, and look for issues that say the same.
- [ ] Section 1 is seen with Google's real question, not only with EVY's stand-in for it.
