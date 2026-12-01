[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md)

# Phase 2: Reusable skills and apps

See [Completion criteria](roadmap.md#phase-2-reusable-skills-and-apps) in the roadmap.

## Tool verification

EVY ships a signed preset list of tool releases that devices can verify offline. Each entry binds the tool ID, publisher, immutable artifact digest and declared capabilities. An unlisted release stays unavailable for real tasks until the device accepts evidence through one of these paths.

| Path | Evidence the device evaluates | Scope |
| --- | --- | --- |
| Automatic | Verify the release digest and provenance, validate its manifest and tool schemas, and exercise the declared behaviour in a disposable sandbox with synthetic inputs and credentials. Record the checks and results. | The local verification policy specifies which results qualify for automatic acceptance. Failed or inconclusive checks leave the tool unavailable for automatic use. |
| User | Show the publisher, requested capabilities, available test results and warnings. Let the user inspect or trial the tool in isolation and explicitly accept that release. | Applies to that user’s installation. |
| Community | Verify signed reviews that identify the reviewer, tool digest, capabilities examined and supporting tests. | Each device chooses which reviewers and review policy it accepts. Publication or a popularity score alone grants no trust. |

Persist the acceptance path and evidence with the pinned release. A changed artifact or expanded capability declaration needs fresh verification. Reject hash mismatches and known revocations, let the user withdraw local trust, and check the active trust record at dispatch. A verified tool still needs task alignment and the user’s grants for every invocation. The [runtime contract](runtime_interface.md#local-tool-and-credential-broker) defines that check.

## Research remaining

- What standards and tools to use for skills and apps (including UI)
- What catalogue formats and standards should we use?
- Test all three verification paths on a fresh device. Try a forged review, a changed artifact with the same version label, an expanded capability request and a withdrawn release. Decide the default reviewer policy and how long cached community evidence remains usable offline.
- How can we flag slop or un-tested skills/apps? --> maybe we can require all skills/apps start at < v1, and to pass v1 they need to be validated by x beta-testers, users who are ok with beta
- Do skills and apps belong in one repository or several?
- Test the builds of a youtube research skill and a surf forecast app. Verify default publication, discovery by a second user, and private creation on request. Generate screens with each UI candidate, including EVY's existing server-driven UI. Compare valid output, token use, accessibility, task completion and whether a model can operate the controls without screenshots.
- Count the prompt tokens each option's UI Catalogue needs. Render screens natively on iOS with each option and record the adapter code and missing features. Rerun a saved screen offline with no model call.
- Search the skill and app catalogues with local text and vector search across 100,000 synthetic entries in total. Compare skill metadata and structured records for lookup accuracy, latency, download size, disk, RAM and model input tokens. Add an entry without retraining anything. Fetch it on demand and rerun the pinned copy offline.
- Run an app with limited permissions. Try to read an unrelated file, send private data and call an unapproved tool. Check that EVY blocks each operation. For an app that ships executable code, repeat the checks inside its sandbox.

Candidates · [Apps and interfaces](tools.md#apps-and-interfaces) · [Workflows and permissions](tools.md#workflows-and-permissions) · [Local search](tools.md#searching-the-skill-and-app-catalogues) · [Publishing skills and apps](tools.md#publishing-skills-and-apps)
