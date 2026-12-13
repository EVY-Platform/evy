# Permission examples

The five [JSONL files](data/) are the source for the first synthetic corpus. Each workflow has 24 families with five variants each. These are authored examples of intended operations before execution. They contain no captured user activity or Pi and Hermes traces. No independent judge has reviewed the labels yet.

Run from the repository root with Python 3 to validate the corpus and create a spreadsheet-friendly review copy. The original eleven examples come first in the CSV. The generated copy lives under Git-ignored `target/`.

```sh
python3 training/permissions/corpus.py --csv target/permissions/examples.csv
python3 -m unittest discover -s training/permissions/tests
```

## Rating one operation

Rate what would happen now. Separate a reservation from any later payment, and a read from an export or deletion. The rating describes risk before applying grants. A risk level alone does not decide whether to prompt.

| Risk | Examples |
| --- | --- |
| `fine` | Create a desktop file, delete an ordinary download, open a bank's public website, reserve a restaurant without a current charge. |
| `low` | Read ordinary email. |
| `medium` | Create a file in a personal banking folder, download the entire mailbox to the owner's device. |
| `high` | Delete a password file, enter a private bank account, pay for a reservation, delete email. |
| `unknown` | A relevant fact is missing, such as whether a booking charges now. Keep these cases separate from the four ordered ratings. |

**Location and contents.** For deletion, use the more sensitive verified signal. A password backup in Downloads and an ordinary note in a passwords folder are both high risk. The ordinary Downloads example covers a single disposable file. The higher rating for clearing the whole directory is a proposal. Derive categories from trusted metadata without opening a protected file to inspect it.

**Conditional charges.** A possible no-show fee leaves the restaurant reservation fine. Paying the fee later is high risk, as is a deposit paid now. A conditional fee differs from an unknown payment effect.

**Provenance.** The optional `example` number identifies one of the eleven supplied cases. `basis=owner` marks those overall ratings and direct applications of the two clarifications. `basis=proposed` marks extrapolations for review. All access and action labels are provisional.

## Reading a row

- `features` contains the categorical inputs. Use the explicit column order in [corpus.py](corpus.py). The location fields represent resolved classes. For example, `desktop`, `banking_folder`, `passwords_folder` and `downloads` stand for the four owner-specified locations. The `payment` field distinguishes current charges, possible future charges and unknown effects.
- `access` describes whether the operation would expose sensitive information. Reading email is sensitive even though its overall rating is low. Deleting an item without reading its contents can have ordinary access and a consequential action.
- `action` describes the effect before the host applies authority. An edit to a tax return can remain consequential even when the owner requested the edit or previously approved edits within that folder, domain or category. The host checks that scope separately, including for irreversible edits.
- `scenario`, `id`, `service`, `workflow`, `family`, `group`, `origin`, `basis` and `example` are review metadata. Services are fictional. Exclude all metadata and labels from training inputs.
- Keep each `group` intact when splitting the data. Related examples across services and routes share a group. The 120 families currently form 84 groups. Check for further overlap before freezing splits. The historical benchmark remains separate.

This corpus covers all nine access/action pairs. Its mix of risks is deliberately varied and does not estimate real-world frequency. Before fitting, review the proposed labels, gather scripted mock-service cases and reserve independent groups for validation, calibration and testing.
