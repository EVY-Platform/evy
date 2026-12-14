# Permission classifiers

Python 3.12 and CatBoost 1.2.8. From the repository root:

```sh
uv pip compile --python-version 3.12 --generate-hashes training/permissions/requirements.in -o training/permissions/requirements.lock
uv venv --python 3.12 training/permissions/artifacts/venv
uv pip install --python training/permissions/artifacts/venv/bin/python --require-hashes -r training/permissions/requirements.lock
```

The virtualenv is created under `training/permissions/artifacts/`, which Git ignores.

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

Fit and calibrate with the pinned environment. The second training directory is a reproducibility check. Compare selected iterations, class order and validation probabilities within `probability_parity_tolerance` in `experiment.json`.

```sh
training/permissions/artifacts/venv/bin/python training/permissions/train.py \
  --config training/permissions/experiment.json \
  --out training/permissions/artifacts/candidate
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

## Rust parity

The host loads the same bundle through the CatBoost 1.2.8 model library, behind the `permission-catboost` Cargo feature (off by default; the default build never needs the library). The library is loaded at runtime and refused unless its SHA-256 is pinned in `config/contracts/permission-classifier.json`. Download it into the Git-ignored artifacts directory and check the digest:

```sh
mkdir -p training/permissions/artifacts/native
curl -L -o training/permissions/artifacts/native/libcatboostmodel-darwin-universal2-1.2.8.dylib \
  https://github.com/catboost/catboost/releases/download/v1.2.8/libcatboostmodel-darwin-universal2-1.2.8.dylib
shasum -a 256 training/permissions/artifacts/native/libcatboostmodel-darwin-universal2-1.2.8.dylib
```

The release publishes no checksum, so the digest in the contract is the one recorded when the file was first downloaded. Then run the parity tests against the exported bundle:

```sh
cargo test -p evy-host --features permission-catboost classifier -- --nocapture
```

They read `training/permissions/artifacts/candidate/bundle` and the library above, or `EVY_TEST_PERMISSION_BUNDLE` and `EVY_TEST_CATBOOST_LIBRARY`, and skip with a note when either is absent. They print the largest probability drift per head over every golden vector. Loading refuses a stale contract, a changed threshold, a bad checksum, swapped heads, a dimension mismatch, any drift above `probability_parity_tolerance` or any decision that differs from Python's.

The `classifier` section of `config/host.json` sets the mode (`off`, the default, or `shadow`), the bundle and library paths inside the data directory, and the timeout, queue and file size bounds. Without the feature, or when anything fails to load, `shadow` behaves as `off`. The engine does not load or call the classifier during turns yet, so `shadow` has no effect today and the host's permission rules decide alone.
