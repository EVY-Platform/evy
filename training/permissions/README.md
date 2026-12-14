# Permission classifiers

The frozen [labeling rubric](rubric.md) records the rules used to collect the original judgments. Policy version 2 requires fresh confirmation for every high-risk operation, including when the request matches. The current replay tests and validation report use version 2. Export the bundle again after updating the policy.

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
