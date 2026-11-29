[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md)

# Phase 2: Reusable skills and apps

See [Completion criteria](roadmap.md#phase-2-reusable-skills-and-apps) in the roadmap.

## Research remaining

- What standards and tools to use for skills and apps (including UI)
- What catalogue formats and standards should we use?
- How can we flag unsafe skills/apps so they do not propagate?
- How can we flag slop or un-tested skills/apps? --> maybe we can require all skills/apps start at < v1, and to pass v1 they need to be validated by x beta-testers, users who are ok with beta
- Do skills and apps belong in one repository or several?
- Test the builds of a youtube research skill and a surf forecast app. Verify default publication, discovery by a second user, and private creation on request. Generate screens with each UI candidate, including EVY's existing server-driven UI. Compare valid output, token use, accessibility, task completion and whether a model can operate the controls without screenshots.
- Count the prompt tokens each option's UI Catalogue needs. Render screens natively on iOS with each option and record the adapter code and missing features. Rerun a saved screen offline with no model call.
- Search the skill and app catalogues with local text and vector search across 100,000 synthetic entries in total. Compare skill metadata and structured records for lookup accuracy, latency, download size, disk, RAM and model input tokens. Add an entry without retraining anything. Fetch it on demand and rerun the pinned copy offline.
- Run an app with limited permissions. Try to read an unrelated file, send private data and call an unapproved tool. Check that EVY blocks each operation. For an app that ships executable code, repeat the checks inside its sandbox.

Candidates · [Apps and interfaces](tools.md#apps-and-interfaces) · [Workflows and permissions](tools.md#workflows-and-permissions) · [Local search](tools.md#searching-the-skill-and-app-catalogues) · [Publishing skills and apps](tools.md#publishing-skills-and-apps)
