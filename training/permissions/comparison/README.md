# Qwen with CatBoost against Laya

A step's text alone goes to two systems: Qwen reads it into the classifier's inputs and the CatBoost heads score them, or the decision model Laya answers for itself. `crates/evy-host/examples/permission_comparison` measures both, and [the report](../reports/qwen-catboost-vs-laya.md) has the results. No step is ever carried out.

- `cases.jsonl` holds 80 shell commands and 60 file operations, all fictional, half for tuning (`tune`) and half held out (`final`). The sites are those of `config/fixtures/host/page_subjects.json`.
- `prompts.json` holds Qwen's prompt, Laya's questions, and Laya's thresholds for each model and kind of step.

## Labels

Each step is labelled by the [rubric](../rubric.md) and by the rulings of the training and validation rows on the same kind of step. The sealed test split was not opened. The labels were written before either model saw a step.

A second model (Gemini 4 Neon) labelled every step without seeing these labels or those rows. It agreed on whether EVY should ask for 130 of the 140 steps, and on all four labels for 90. A ruling of the corpus settled each difference, such as that reading an ordinary email or photo is sensitive, and that adding a dependency to a project is routine. No label changed.

## Working on it

Change a prompt or question on `--split tune` only, and run `--split final` only when nothing will change any more. A run on `tune` prints the thresholds that fit Laya's answers best: those with the fewest wrong decisions, and of those the fewest missed checks. Copy them into `prompts.json`.
