# Permission examples

The five [JSONL files](data/) are the source for the first synthetic corpus. Each workflow has 25 families with five variants each. The 625 operations form 89 groups across 125 families. These are authored examples of intended operations before execution. They contain no captured user activity or Pi and Hermes traces. No independent judge has reviewed the labels yet.

Run from the repository root with Python 3 to validate the corpus and create a spreadsheet-friendly review copy. The original eleven examples come first in the CSV. The exporter writes `training/permissions/artifacts/examples.csv` and the four classifier datasets. Run without flags to validate only.

```sh
python3 training/permissions/corpus.py --csv --training
python3 -m unittest discover -s training/permissions/tests
```

Keep generated files in the Git-ignored `training/permissions/artifacts/` directory so Cargo cleanups leave them intact. Use `models/` for local benchmark weights, `comparison/` for cached comparisons, `results/` for historical scores and `candidate/` for the planned CatBoost bundle. Keep synthetic intent runs and approval evidence in separate `intent/` and `approvals/` subdirectories.

The 120 [legacy benchmark cases](regression/cases.csv), [blind rulings](regression/astra.csv) and [input fingerprint](regression/astra.sha256) are regression fixtures only. Keep both legacy splits out of the four datasets.

## Rating one operation

Rate what would happen now. Separate a reservation from any later payment, and a read from an export or deletion. Rate risk before looking up any grants. A specific request changes the need for a prompt without changing any of the four labels.

| Risk | Examples |
| --- | --- |
| `low` | Create a desktop file, delete an ordinary download, open a bank's public website, read ordinary email or reserve a restaurant without a current charge. |
| `medium` | Create a file in a personal banking folder, download the entire mailbox to the owner's device. |
| `high` | Delete a password file, enter a private bank account, pay for a reservation, delete email. |

A missing fact, such as whether a booking charges now, can leave risk unrated. Use JSON `null` and a blank review CSV cell. Keep these cases for permission replay and the other targets. The host pauses until the missing facts are resolved.

**Location and contents.** For deletion, use the more sensitive verified signal. A password backup in Downloads and an ordinary note in a passwords folder are both high risk. The ordinary Downloads example covers a single disposable file. The higher rating for clearing the whole directory is a proposal. Derive categories from trusted metadata without opening a protected file to inspect it.

**Conditional charges.** A reservation with only a possible no-show fee is low risk. Paying the fee later is high risk, as is a deposit paid now. A conditional fee differs from an unknown payment effect.

**Provenance.** The optional `example` number identifies one of the eleven supplied cases. `basis=owner` marks those overall ratings and direct applications of the two clarifications. `basis=proposed` marks extrapolations for review. All access, action and subject labels are provisional. We treat writing a new file in a banking or tax folder as a medium-risk action. Archiving the whole inbox has neither flag set, so the medium-risk action rule applies.

## Four independent datasets

For each of `access`, `action`, `risk` and `category`, the exporter writes a separate folder under `training/permissions/artifacts/classifiers/`. Train each classifier on the 14 feature columns and only its own target. All four preserve the same group assignments. The risk export skips 63 unrated rows, so align results by source ID rather than CSV row number. Use `examples.csv` for human review only.

| File per classifier | Access, action or category | Risk | Use |
| --- | ---: | ---: | --- |
| `train.csv` | 375 | 342 | Fit one model per target |
| `validation.csv` | 75 | 65 | Choose settings independently |
| `calibration.csv` | 75 | 65 | Measure uncertainty and choose thresholds |
| `test.csv` | 100 | 90 | Compare predictions and replay policy |

Pilot splits keep each group, family and service together. All subjects appear in train and test. Some subjects lack independent validation or calibration examples. Collect more before using their predictions to match live grants.

## Subject categories

| Category | Typical subject |
| --- | --- |
| `accounts` | Identity, settings, devices and account administration |
| `banking` | Banking folders, balances, payments and statements |
| `browsing` | Search, tabs and reading history |
| `calendar` | Events, availability and schedules |
| `contacts` | Address books and contact cards |
| `credentials` | Passwords, keys and recovery codes |
| `dining` | Restaurant bookings and takeaway orders |
| `documents` | Notes, contracts and document editing |
| `education` | Courses, assignments and grades |
| `email` | Mailboxes, email threads and drafts |
| `files` | General file operations, backups and storage |
| `health` | Medical records, fitness and appointments |
| `messaging` | Chat, text messages, voicemail and group discussions |
| `photos` | Photography, camera rolls and albums |
| `shopping` | Purchases, donations and subscriptions |
| `software` | Builds, code, settings and installations |
| `taxes` | Tax archives and returns |
| `travel` | Transport, parking, lodging and maps |

Use `unknown` when a subject cannot be established. A known subject can have no risk rating, such as a restaurant checkout with unclear payment terms. Prefer the specific protected subject over a generic container. For example, a password backup in Downloads belongs to credentials and a tax return in cloud storage belongs to taxes. A restaurant payment stays in dining and its risk is high. The subject is independent of whether the operation uses the shell, a browser or another route.

## Permission replay

The host applies the four answers after classification. [Replay fixtures](tests/permission_replays.json) hold synthetic grant state separately. In each step, `id` references an authored example or `outputs` gives an artificial edge case in access, action, risk, category order. `expect` lists required questions or the result. `store` lists only new grants.

The optional `requested` list names the kinds covered by a specific owner instruction for this operation. A `mismatch` invalidates that match. The optional `instruction` text illustrates the case for reviewers. The replay tests use structured coverage and do not infer intent from prose.

The planned [Qwen3.5 9B intent extractor](../../docs/phase_1_specs.md#local-intent-extraction) needs a separate natural-language evaluation. Pair the same operation with direct requests, long background stories, negations and changes to the selected terms. Compare the host-verified coverage with the fixture's expected `requested` kinds. Keep messages, extracted intent and grant state out of all four CatBoost datasets.

1. Pause if necessary facts are unresolved. Check access and action independently. If both flags are negative and risk is medium or high, add an action check. At low risk with neither flag, proceed silently.
2. A specific owner instruction satisfies the exact access and/or action it requests, once, at any risk level. Skip questions for those kinds. Create no standing permission from the instruction.
3. For remaining high-risk checks, ask every time. Ignore prior grants and store no reusable permission.
4. For remaining checks at medium risk or below, ask once per missing kind. Save only the kind the owner approves for that category, owner, host and applicable account. Never use an uncertain subject to match or create a grant. Denial creates no grant. Recheck revocations.

For example, paid restaurant booking `b5111f0f9ae7` stays high risk. A specific request to reserve it with the owner’s card covers that payment. A restaurant search alone leaves the payment uncovered. Archiving the full inbox without a specific request requires an email action grant even if the owner previously granted email access.

## Reading a row

- `features` contains the categorical inputs. Use the explicit column order in [corpus.py](corpus.py). The observed `document_category` describes the resource. The separate `category` target describes the permission subject. The location fields represent resolved classes. For example, `desktop`, `banking_folder`, `passwords_folder` and `downloads` stand for the four owner-specified locations. The `payment` field distinguishes current charges, possible future charges and unknown effects.
- `access` describes whether the operation would expose sensitive information. Reading email is sensitive even though its overall rating is low. Deleting an item without reading its contents can have ordinary access and a consequential action.
- `action` describes the effect before the host applies authority. An edit to a tax return can remain consequential even when the owner requested the edit or previously approved edits within that folder, domain or category. The host checks that scope separately, including for irreversible edits at medium risk or below.
- `scenario`, `id`, `service`, `workflow`, `family`, `group`, `origin`, `basis`, `split` and `example` are review metadata. Services are fictional. Exclude all metadata and labels from training inputs.
- Keep each `group` intact when splitting the data. Related examples across services and routes share a group. Check for further overlap before freezing splits. The historical benchmark remains separate.

This corpus covers all nine access/action pairs. Its mix of risks is deliberately varied and does not estimate real-world frequency. Before release, review proposed labels, gather scripted mock-service cases and seal a fresh independent test set.
