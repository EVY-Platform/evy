[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md)

# Phase 2: Reusable skills and apps

See [Completion criteria](roadmap.md#phase-2-reusable-skills-and-apps) in the roadmap.

## Repair security

In Phase 1 no agent repairs EVY. Before one does, as in the [design that is not built](phase_1_specs.md#approved-repairs), investigate how to limit an agent’s access to what the broken part needs, preserve high-risk confirmations when permission checks are unavailable, and independently verify changes to EVY’s own tool gate. Test that a repair cannot extend its approval or leave ordinary tasks with weaker protections.

## Research remaining

- What standards and tools to use for skills and apps (including UI)
- What catalogue formats and standards should we use?
- On a fresh device, fetch a published release, verify its source and digest, and rerun the cached version offline. Try a modified artifact with the same version label and check that its digest fails verification. An update that asks for more access waits for a new consent, and the installed bytes are checked again on load ([Orca v1.4.246](https://github.com/stablyai/orca/releases/tag/v1.4.246)).
- How can we flag slop or un-tested skills/apps? --> maybe we can require all skills/apps start at < v1, and to pass v1 they need to be validated by x beta-testers, users who are ok with beta
- Do skills and apps belong in one repository or several?
- Test the builds of a youtube research skill and a surf forecast app. Verify default publication, discovery by a second user, and private creation on request. Generate screens with each UI candidate, including EVY's existing server-driven UI. Compare valid output, token use, accessibility, task completion and whether a model can operate the controls without screenshots.
- Count the prompt tokens each option's UI Catalogue needs. Render screens natively on iOS with each option and record the adapter code and missing features. Rerun a saved screen offline with no model call.
- Search the skill and app catalogues with local text and vector search across 100,000 synthetic entries in total. Compare skill metadata and structured records for lookup accuracy, latency, download size, disk, RAM and model input tokens. Add an entry without retraining anything. Fetch it on demand and rerun the pinned copy offline.
- How does each runtime get dedicated, secure shell access? Phase 1 runs commands natively as me, without isolation, beside the runtime's profile and credentials. Compare a separate container that sees only the workspace with lighter isolates. Measure start time, memory and what a command can still reach.
- How should the browser be secured? Phase 1 uses my own browser with my sign-ins, and the agent cannot run scripts of its own in it. EVY asks about banking and passwords at the tool call and sees nothing inside the browser, such as a redirect, a pop-up or a page's script. Decide what a runtime may reach there and how EVY checks it.
- How do we keep secrets and EVY's own credentials out of reach of the runtimes' file tools, commands and scripts? Phase 1 leaves both within reach.
- How do skills and apps run code? Explore a sandbox that sees only the skill's own files.

Candidates · [Apps and interfaces](tools.md#apps-and-interfaces) · [Workflows](tools.md#workflows) · [Local search](tools.md#searching-the-skill-and-app-catalogues) · [Publishing skills and apps](tools.md#publishing-skills-and-apps)
