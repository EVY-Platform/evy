[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md)

# Phase 2: Reusable skills and apps

See [Completion criteria](roadmap.md#phase-2-reusable-skills-and-apps) in the roadmap.

## Research remaining

- What standards and tools to use for skills and apps (including UI)
- What catalogue formats and standards should we use?
- On a fresh device, fetch a published release, verify its source and digest, and rerun the cached version offline. Try a modified artifact with the same version label and check that its digest fails verification. An update that asks for more access waits for a new consent, and the installed bytes are checked again on load ([Orca v1.4.246](https://github.com/stablyai/orca/releases/tag/v1.4.246)).
- How can we flag slop or un-tested skills/apps? --> maybe we can require all skills/apps start at < v1, and to pass v1 they need to be validated by x beta-testers, users who are ok with beta
- Do skills and apps belong in one repository or several?
- Test the builds of a youtube research skill and a surf forecast app. Verify default publication, discovery by a second user, and private creation on request. Generate screens with each UI candidate, including EVY's existing server-driven UI. Compare valid output, token use, accessibility, task completion and whether a model can operate the controls without screenshots.
- Count the prompt tokens each option's UI Catalogue needs. Render screens natively on iOS with each option and record the adapter code and missing features. Rerun a saved screen offline with no model call.
- Search the skill and app catalogues with local text and vector search across 100,000 synthetic entries in total. Compare skill metadata and structured records for lookup accuracy, latency, download size, disk, RAM and model input tokens. Add an entry without retraining anything. Fetch it on demand and rerun the pinned copy offline.
- How do skills and apps run code? Explore a sandbox that sees only the skill's own files, in place of a general shell for the model. Phase 1 keeps the runtimes' shell tools off.

Candidates · [Apps and interfaces](tools.md#apps-and-interfaces) · [Workflows](tools.md#workflows) · [Local search](tools.md#searching-the-skill-and-app-catalogues) · [Publishing skills and apps](tools.md#publishing-skills-and-apps)
