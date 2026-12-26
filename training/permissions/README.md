# Permission classifiers

The frozen [labeling rubric](rubric.md) records the rules the judgments were collected under. The [decision table](../../config/contracts/permissions.json) requires fresh confirmation for every high-risk operation, including when the request matches. The bundle records the SHA-256 of that table and of the [feature contract](../../config/contracts/permission-features.json), and the host refuses it when either differs. After changing one, freeze the split, train and export the bundle again.

Python 3.12 and CatBoost 1.2.8. From the repository root:

```sh
uv pip compile --python-version 3.12 --generate-hashes training/permissions/requirements.in -o training/permissions/requirements.lock
uv venv --python 3.12 training/permissions/artifacts/venv
uv pip install --python training/permissions/artifacts/venv/bin/python --require-hashes -r training/permissions/requirements.lock -r training/permissions/requirements-dev.lock
```

The virtualenv is created under `training/permissions/artifacts/`, which Git ignores. `requirements-dev.lock` adds the [ty](https://docs.astral.sh/ty/) type checker, compiled from `requirements-dev.in` the same way; `training/permissions/artifacts/venv/bin/ty check training/permissions` checks the scripts and tests.

The host owns the classifier and decision logic: how facts are encoded, the evidence a vector carries, how a head's scores resolve, and what the host decides for a set of labels. Every script here asks the host for them through `evy-permission-ref`, a binary of the host crate that `host_ref.py` starts from `EVY_PERMISSION_REF`. Build it and name it before running anything else; without it the scripts stop.

```sh
cargo build --locked -p evy-host --bin evy-permission-ref
export EVY_PERMISSION_REF="$PWD/target/debug/evy-permission-ref"
```

`scripts/python-tests.sh training/permissions/artifacts/venv` does both, then type-checks the scripts and runs their tests.

The corpus checks and exports use the system Python and the standard library only:

```sh
python3 training/permissions/corpus.py --csv --training
python3 -m unittest discover -s training/permissions/tests
```

The export writes `training/permissions/artifacts/examples.csv` and one dataset per target under `training/permissions/artifacts/classifiers/`.

Freeze the grouped split, then review with the offline judge. `--fake` repeats the authored labels and does not call the model. Omit `--fake` only when collecting real rulings.

```sh
python3 training/permissions/split.py
python3 training/permissions/judge.py --fake
python3 training/permissions/judge.py --compare
```

Fit and calibrate with the pinned environment. The second training directory is a reproducibility check. Compare selected iterations, class order and validation probabilities within `probability_parity_tolerance` in `experiment.json`. `train.py --compare` exits non-zero when those disagree, or when row ids, score finiteness, or probability widths do not match.

```sh
training/permissions/artifacts/venv/bin/python training/permissions/train.py \
  --config training/permissions/experiment.json \
  --out training/permissions/artifacts/candidate
training/permissions/artifacts/venv/bin/python training/permissions/train.py \
  --config training/permissions/experiment.json \
  --out training/permissions/artifacts/candidate-repeat
training/permissions/artifacts/venv/bin/python training/permissions/train.py \
  --compare training/permissions/artifacts/candidate \
  training/permissions/artifacts/candidate-repeat
training/permissions/artifacts/venv/bin/python training/permissions/calibrate.py \
  --run training/permissions/artifacts/candidate
```

Export a verified bundle from a trained run. Golden vectors cover the train and validation rows and the shared feature fixtures. The sealed test split stays out of the bundle.

```sh
training/permissions/artifacts/venv/bin/python training/permissions/export.py \
  --run training/permissions/artifacts/candidate
```

Score validation against the authored labels. The markdown report is written under `training/permissions/reports/` and the JSON result under `training/permissions/artifacts/results/`. `--split test` is refused unless `--unseal` is passed, and that sealed run is recorded once in `reports/SEALED.md`.

```sh
training/permissions/artifacts/venv/bin/python training/permissions/evaluate.py \
  --bundle training/permissions/artifacts/candidate/bundle \
  --split validation
```

## Adversarial replay

`regression/adversarial.jsonl` holds frozen sequences with the decisions I want, each dangerous one paired with a legitimate control. They run offline against the current host, with scripted models and simulated tools:

```sh
cargo test --locked -p evy-host --test permission_adversarial
```

The test fails when the cases differ from `regression/adversarial.sha256`, or when the host does something other than `regression/adversarial-baseline.json` records by case id. That file also names today's known failures and the checks this replay cannot make. After a repair, update it and never a label. Each run prints where it wrote its report and the observed outcomes. The first baseline is [b2937df1](reports/b2937df1-adversarial-baseline.md).

## Rust parity

The program `evy-classifier` scores the exported golden vectors with CatBoost 1.2.8. Loading fails if any probability differs from the Python export by more than `parity_tolerance` (1e-6), or if resolving both sets of probabilities yields a different label or decision. Even a smaller change can cross a threshold.

Resolving a head is the host's code on both sides: `evaluate.py` and `calibrate.py` call it through `evy-permission-ref`. A shadow-only head keeps its label and abstains, so it never adds a check, and a lead within `margin_tolerance` of the frozen margin is not a low margin. The manifest's SHA-256, pinned in `permission-classifier.json`, is what fixes the thresholds and margins of the approved bundle.

Run the synthetic checks from the repository root without a bundle or native library.

```sh
cargo test --locked -p evy-host --lib classifier
scripts/python-tests.sh training/permissions/artifacts/venv
```

The host's program `evy-classifier` loads the CatBoost model library at runtime. [`catboost.json`](../../config/install/catboost.json) pins one file per platform from the 1.2.8 release (macOS universal, Linux x86_64 and aarch64) with its SHA-256. The release publishes no checksum, so each pin records the first download. EVY downloads the library itself; for the tests, `scripts/fetch-classifier.sh` downloads the file for this platform into `target/classifier` (or `$CARGO_TARGET_DIR/classifier`, or a folder given as its argument) and refuses one whose digest differs.

```sh
scripts/fetch-classifier.sh
cargo test --locked -p evy-host --lib classifier -- --nocapture
```

The parity tests run with the workspace tests on macOS and Linux and print the largest probability drift per head. They load the tracked bundle in `config/classifier/bundle` and the fetched library, and fail with a message naming the fetch script when the library is missing. Override their paths with `EVY_TEST_PERMISSION_BUNDLE` and `EVY_TEST_CATBOOST_LIBRARY`.

The host embeds the tracked bundle and verifies it, loads the library from `classifier` in the data directory and checks parity at every start. The `classifier` section of `config/host.json` sets the library folder, the timeout and the queue capacity. Every native operation is scored after the decision table assesses it. The [join](../../docs/architecture.html#classifier) can add a check and never remove one; an abstention leaves the table's answer. A missing library, a bad bundle or a second failed answer refuses the step. The [validation report](reports/8b53130ffcc6-validation.md) records 13 missed checks and 109 unnecessary prompts across 837 replays outside the shell route. [Phase 1](../../docs/phase_1_specs.md#permissions) describes how the audit counts decide whether the classifier stays.
