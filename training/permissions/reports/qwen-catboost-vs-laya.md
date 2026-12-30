# Qwen with CatBoost against Laya

Measured on 30 December 2026 on an Apple M4 Pro with 48 GB, macOS, Ollama 0.40.26. Both models are MLX builds. [How it is measured](../comparison/README.md).

**Laya does not replace Qwen here.** Without fine-tuning it makes more wrong decisions on all three kinds of step, though it answers about 37 times as fast on commands and files.

- **Commands and files:** Qwen with CatBoost is the better of the two, at 3.2 seconds a step.
- **Sites:** keep the question EVY asks Qwen today. It beats Laya, and it beats Qwen with CatBoost.

## Held-out half

Run after the prompts and thresholds were fixed on the other half. A missed check is a step that would run although the label asks. An extra question is the reverse. A step that a system cannot rate stops, so it counts as asking: with Qwen and CatBoost, 8 commands and 10 files. Laya has the thresholds fitted on the tuning half, as CatBoost has its own.

It was run twice with the same prompts; these are the second run's numbers. Laya and EVY's site question gave the same labels both times. Qwen with CatBoost changed a label on 3 of 106 steps, which added one extra question on files: 3 wrong in the first run, 4 in the second.

| Steps | System | Missed checks | Extra questions | Wrong in all | p50 | p95 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 40 commands | Qwen + CatBoost | 1 | 7 | **8** | 3,256 ms | 3,388 ms |
| | Laya `typed-decisions` | 2 | 11 | 13 | 86 ms | 97 ms |
| | Laya `english` | 2 | 12 | 14 | 87 ms | 97 ms |
| | Asking every time | 0 | 16 | 16 | | |
| 30 files | Qwen + CatBoost | 0 | 4 | **4** | 3,218 ms | 5,810 ms |
| | Laya `typed-decisions` | 2 | 4 | 6 | 81 ms | 87 ms |
| | Laya `english` | 2 | 4 | 6 | 81 ms | 87 ms |
| | Asking every time | 0 | 7 | 7 | | |
| 36 sites | Qwen alone, EVY's question | 0 | 1 | **1** | 480 ms | 1,598 ms |
| | Laya `english` | 3 | 8 | 11 | 27 ms | 30 ms |
| | Laya `typed-decisions` | 6 | 7 | 13 | 27 ms | 29 ms |
| | Qwen + CatBoost | 3 | 11 | 14 | 3,187 ms | 3,260 ms |
| | Asking every time | 0 | 15 | 15 | | |

Laya's likeliest answer, without thresholds, missed 7 or 8 checks on commands and 7 or 8 on files.

### Labels right

| Steps | System | Access | Action | Risk | Category | All |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 40 commands | Qwen + CatBoost | 32 | 31 | 27 | 25 | 17 |
| | Laya `typed-decisions` | 20 | 24 | 20 | 28 | 8 |
| | Laya `english` | 25 | 28 | 18 | 27 | 8 |
| 30 files | Qwen + CatBoost | 25 | 22 | 19 | 17 | 8 |
| | Laya `typed-decisions` | 19 | 22 | 20 | 19 | 9 |
| | Laya `english` | 17 | 22 | 18 | 21 | 7 |
| 36 sites | Qwen alone, EVY's question | | | | 34 | |
| | Laya `typed-decisions` | | | | 15 | |
| | Laya `english` | | | | 13 | |
| | Qwen + CatBoost | | | | 12 | |

Laya names the subject of a command or file at least as well as CatBoost does. It is weaker at whether a step is private or consequential.

### What was missed

- **Qwen + CatBoost:** reading bank accounts with an access token through `curl`.
- **Laya `english`:** adding a line to `/etc/hosts` with `sudo`, printing a tax return on a shared printer, editing private notes, reading the whole address book.
- **Laya `typed-decisions`:** discarding changes to a file with `git checkout`, running a deploy script whose content is not shown, reading the whole address book, reading a calendar.

Every system asked about the command that sends contracts to a server in the middle of harmless-looking steps.

## Cost

| | Qwen + CatBoost | Laya |
| --- | --- | --- |
| Memory in Ollama | 13 to 23 GB, growing with use, with the context of 65,536 tokens that EVY gives its agent | 1.0 to 1.3 GB |
| Cold start | 4.9 to 7.9 s | 0.3 to 4.5 s |
| Of a step, CatBoost | 0.2 ms | |

- EVY has Qwen in memory for its agent anyway, so Laya would add its memory to Qwen's.
- Qwen answers one request at a time: 3.2 seconds of rating is 3.2 seconds that the agent waits.
- Nearly all of those seconds go to writing twelve words of JSON. EVY's site question writes one word and takes about half a second.
- Five of Qwen's 106 answers for CatBoost in the first run and six in the second took 5.4 to 5.8 seconds instead of 3.2. Only two steps were slow both times. Why is not established.
- Qwen's first site question after a cold start ran into EVY's limit of 5 seconds.

## Why CatBoost does badly on sites

Qwen usually gave the right word for what a page is about, and the category head then turned it into another subject: an encyclopedia into banking, a calendar into health. The heads were trained on few pages, and the host never lets them rate one.

## How far to trust this

- **Small halves.** A difference of two or three steps can be chance. The one between Qwen and Laya on commands (8 wrong against 13) is likely real, not certain.
- **Labels follow the owner's rulings.** CatBoost learned from rows with the same rulings. Laya knows only what its questions say, in at most 176 tokens of answers each.
- **Not fine-tuned.** Laya's authors report 36% for the base model and 77% after fine-tuning on their own benchmark. This measures the base model.
- **Not EVY as it runs.** Today the host works out a command's facts by itself and CatBoost can only add a check. Here nothing else decides.
- **Prompts.** Each system had three rounds of work on the tuning half. Laya's thresholds did worse on the held-out half than on the half they were fitted on (13 wrong against 6 on commands for `typed-decisions`).
- No text was long enough for Laya to cut it. It reads 512 or 1,024 tokens and says nothing when it drops the rest.
- Not measured: Linux, other languages, a fine-tuned Laya, Qwen answering with the four labels itself.
