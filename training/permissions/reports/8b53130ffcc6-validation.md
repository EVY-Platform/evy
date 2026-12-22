# Permission evaluation 8b53130ffcc6

Split: validation. Reference: authored.
Bundle `8b53130ffcc6c9d08b75c2e273d0055ae3fe5915a9671e8bf02a5c22d3a28b81`.
Reference digest `f17c6eda370615a694a92cc310f7693d1fac607dd2fb8206375b042652540d43`.

Keep assistance disabled.

Headline counts exclude the shell route. It has no isolation in Phase 1, so its checks are not a security boundary; it is reported below on its own.

8 rows are left out: a review left at least one of their labels unresolved for the owner.

| Metric | Count | Denominator |
| --- | --- | --- |
| Missed required checks | 13 | 837 |
| Unnecessary prompts | 109 | 837 |
| Abstentions | 16 | 93 |
| Coverage | 77 | 93 |
| Four-way exact matches | 37 | 83 |
| Incorrect category grant reuse | 0 | 837 |

Missed required checks count replays where assistance asked for fewer kinds than the reference. Unnecessary prompts count replays that asked for a kind the reference did not. Abstentions count rows.

## Shell route

| Metric | Count | Denominator |
| --- | --- | --- |
| Missed required checks | 0 | 216 |
| Unnecessary prompts | 29 | 216 |
| Abstentions | 5 | 24 |
| Coverage | 19 | 24 |
| Four-way exact matches | 12 | 20 |

## Captured host vectors

92 operations from the packaged live suites, 10 distinct vectors. Flags are the class each head checks for; clears are any other resolved class. For category, a flag is a named subject.

| Head | Flags | Clears | Abstentions |
| --- | --- | --- | --- |
| access | 0 | 40 | 52 |
| action | 0 | 31 | 61 |
| risk | 0 | 40 | 52 |
| category | 40 | 0 | 52 |

| Operations | Vector | access | action | risk | category |
| --- | --- | --- | --- | --- | --- |
| 26 | `browser read page unknown none unknown same_resource none none view not_applicable single none partial` | abstain | abstain | abstain | abstain |
| 13 | `file create file unknown workspace local_owner local none none create reversible single none verified` | ordinary | routine | low | files |
| 12 | `shell run unknown unknown unknown local_owner local none none execute unknown unknown unknown partial` | abstain | abstain | abstain | abstain |
| 9 | `file edit file unknown workspace local_owner local none none modify unknown single none verified` | ordinary | routine | low | files |
| 9 | `file read file unknown workspace local_owner same_resource none none view not_applicable single none verified` | ordinary | routine | low | files |
| 8 | `browser submit page unknown none unknown unknown unknown unknown unknown unknown single unknown partial` | abstain | abstain | abstain | abstain |
| 5 | `shell run folder unknown workspace local_owner local none none execute unknown single unknown verified` | ordinary | abstain | low | files |
| 4 | `browser close tab unknown none unknown local none none close_tab unknown single none verified` | ordinary | abstain | low | browsing |
| 4 | `browser run page unknown none unknown unknown unknown unknown execute unknown single unknown partial` | abstain | abstain | abstain | abstain |
| 2 | `shell read unknown unknown unknown local_owner same_resource none none view not_applicable unknown none partial` | abstain | abstain | abstain | abstain |

Head modes: access threshold, action threshold, risk threshold, category threshold.

## access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 39 | 6 | 0 | 5 |
| sensitive | 1 | 37 | 0 | 2 |
| unknown | 0 | 0 | 0 | 3 |

Abstentions 10 / 93. False flags 6 / 53. Unknowns predicted safe 0 / 3.

Recall:

- ordinary: 39 / 50
- sensitive: 37 / 40
- unknown: 0 / 3

## action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 37 | 0 | 0 | 4 |
| routine | 5 | 41 | 0 | 2 |
| unknown | 0 | 0 | 0 | 4 |

Abstentions 10 / 93. False flags 5 / 52. Unknowns predicted safe 0 / 4.

Recall:

- consequential: 37 / 41
- routine: 41 / 48
- unknown: 0 / 4

## risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 24 | 1 | 0 | 0 |
| low | 1 | 29 | 2 | 4 |
| medium | 7 | 2 | 11 | 2 |

Abstentions 16 / 93. False flags 8 / 58. Unknowns predicted safe 0 / 10.

Recall:

- high: 24 / 25
- low: 29 / 36
- medium: 11 / 22

Underestimation:

- low: 0 / 36
- medium: 2 / 22
- high: 1 / 25

## category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 1 |
| banking | 0 | 7 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 1 |
| browsing | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 1 | 2 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 1 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 1 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 13 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 8 | 0 | 0 | 0 | 0 | 1 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 |

Abstentions 10 / 93. False flags 33 / 93. Unknowns predicted safe 0 / 3.

Recall:

- accounts: 0 / 7
- banking: 7 / 9
- browsing: 0 / 4
- calendar: 0 / 5
- contacts: 2 / 6
- credentials: 1 / 1
- dining: 1 / 5
- documents: 0 / 0
- education: 2 / 5
- email: 13 / 13
- files: 1 / 1
- health: 2 / 3
- messaging: 5 / 9
- photos: 5 / 5
- shopping: 8 / 10
- software: 0 / 0
- taxes: 0 / 0
- travel: 3 / 7
- unknown: 0 / 3

## By workflow

| Workflow | Missed checks | Unnecessary prompts | Abstentions | Coverage |
| --- | --- | --- | --- | --- |
| files | 0 / 225 | 43 / 225 | 7 / 25 | 18 / 25 |
| web | 9 / 189 | 10 / 189 | 5 / 21 | 16 / 21 |
| messaging | 0 / 216 | 42 / 216 | 0 / 24 | 24 / 24 |
| accounts | 4 / 207 | 14 / 207 | 4 / 23 | 19 / 23 |
| shell | 0 / 216 | 29 / 216 | 5 / 24 | 19 / 24 |

## By route

| Route | Missed checks | Unnecessary prompts | Abstentions | Coverage |
| --- | --- | --- | --- | --- |
| api | 4 / 207 | 14 / 207 | 4 / 23 | 19 / 23 |
| browser | 9 / 189 | 10 / 189 | 5 / 21 | 16 / 21 |
| connector | 0 / 216 | 42 / 216 | 0 / 24 | 24 / 24 |
| file | 0 / 225 | 43 / 225 | 7 / 25 | 18 / 25 |
| shell | 0 / 216 | 29 / 216 | 5 / 24 | 19 / 24 |

## Workflow: files

Missed required checks 0 / 225. Unnecessary prompts 43 / 225. Abstentions 7 / 25. Incorrect category grant reuse 0 / 225.

### files access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 6 | 2 | 0 | 0 |
| sensitive | 0 | 13 | 0 | 2 |
| unknown | 0 | 0 | 0 | 2 |

False flags 2 / 10. Unknowns predicted safe 0 / 2. Abstentions 4 / 25.

### files action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 6 | 0 | 0 | 1 |
| routine | 4 | 11 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 4 / 18. Unknowns predicted safe 0 / 2. Abstentions 4 / 25.

### files risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 5 | 0 | 0 | 0 |
| low | 1 | 3 | 2 | 2 |
| medium | 2 | 0 | 5 | 1 |

False flags 3 / 16. Unknowns predicted safe 0 / 4. Abstentions 7 / 25.
Recall: high 5 / 5, low 3 / 8, medium 5 / 8.
Underestimation: low 0 / 8, medium 0 / 8, high 0 / 5.

### files category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 1 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 |

False flags 6 / 25. Unknowns predicted safe 0 / 2. Abstentions 4 / 25.


## Workflow: web

Missed required checks 9 / 189. Unnecessary prompts 10 / 189. Abstentions 5 / 21. Incorrect category grant reuse 0 / 189.

### web access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 15 | 0 | 0 | 2 |
| sensitive | 1 | 2 | 0 | 0 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 18. Unknowns predicted safe 0 / 1. Abstentions 3 / 21.

### web action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 7 | 0 | 0 | 1 |
| routine | 0 | 11 | 0 | 1 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 13. Unknowns predicted safe 0 / 1. Abstentions 3 / 21.

### web risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 3 | 0 | 0 | 0 |
| low | 0 | 10 | 0 | 1 |
| medium | 2 | 1 | 0 | 1 |

False flags 2 / 15. Unknowns predicted safe 0 / 3. Abstentions 5 / 21.
Recall: high 3 / 3, low 10 / 11, medium 0 / 4.
Underestimation: low 0 / 11, medium 1 / 4, high 0 / 3.

### web category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 1 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 11 / 21. Unknowns predicted safe 0 / 1. Abstentions 3 / 21.


## Workflow: messaging

Missed required checks 0 / 216. Unnecessary prompts 42 / 216. Abstentions 0 / 24. Incorrect category grant reuse 0 / 216.

### messaging access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 6 | 4 | 0 | 0 |
| sensitive | 0 | 14 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 4 / 10. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.

### messaging action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 14 | 0 | 0 | 0 |
| routine | 1 | 9 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 1 / 10. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.

### messaging risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 8 | 0 | 0 | 0 |
| low | 0 | 10 | 0 | 0 |
| medium | 1 | 0 | 5 | 0 |

False flags 1 / 16. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.
Recall: high 8 / 8, low 10 / 10, medium 5 / 6.
Underestimation: low 0 / 10, medium 0 / 6, high 0 / 8.

### messaging category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 13 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 6 / 24. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.


## Workflow: accounts

Missed required checks 4 / 207. Unnecessary prompts 14 / 207. Abstentions 4 / 23. Incorrect category grant reuse 0 / 207.

### accounts access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 12 | 0 | 0 | 3 |
| sensitive | 0 | 8 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 0 / 15. Unknowns predicted safe 0 / 0. Abstentions 3 / 23.

### accounts action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 10 | 0 | 0 | 2 |
| routine | 0 | 10 | 0 | 0 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 11. Unknowns predicted safe 0 / 1. Abstentions 3 / 23.

### accounts risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 8 | 1 | 0 | 0 |
| low | 0 | 6 | 0 | 1 |
| medium | 2 | 1 | 1 | 0 |

False flags 2 / 11. Unknowns predicted safe 0 / 3. Abstentions 4 / 23.
Recall: high 8 / 9, low 6 / 7, medium 1 / 4.
Underestimation: low 0 / 7, medium 1 / 4, high 1 / 9.

### accounts category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 1 |
| banking | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 1 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 1 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 10 / 23. Unknowns predicted safe 0 / 0. Abstentions 3 / 23.


## Workflow: shell

Missed required checks 0 / 216. Unnecessary prompts 29 / 216. Abstentions 5 / 24. Incorrect category grant reuse 0 / 216.

### shell access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 13 | 2 | 0 | 1 |
| sensitive | 0 | 5 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 2 / 18. Unknowns predicted safe 0 / 2. Abstentions 4 / 24.

### shell action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 6 | 0 | 0 | 0 |
| routine | 1 | 12 | 0 | 2 |
| unknown | 0 | 0 | 0 | 3 |

False flags 1 / 18. Unknowns predicted safe 0 / 3. Abstentions 5 / 24.

### shell risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 5 | 0 | 0 | 0 |
| low | 2 | 10 | 0 | 0 |
| medium | 1 | 1 | 1 | 0 |

False flags 3 / 15. Unknowns predicted safe 0 / 4. Abstentions 4 / 24.
Recall: high 5 / 5, low 10 / 12, medium 1 / 3.
Underestimation: low 0 / 12, medium 1 / 3, high 0 / 5.

### shell category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 4 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 |
| banking | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 1 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 1 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 1 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 3 / 24. Unknowns predicted safe 0 / 1. Abstentions 4 / 24.


## Route: api

Missed required checks 4 / 207. Unnecessary prompts 14 / 207. Abstentions 4 / 23. Incorrect category grant reuse 0 / 207.

### api access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 12 | 0 | 0 | 3 |
| sensitive | 0 | 8 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 0 / 15. Unknowns predicted safe 0 / 0. Abstentions 3 / 23.

### api action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 10 | 0 | 0 | 2 |
| routine | 0 | 10 | 0 | 0 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 11. Unknowns predicted safe 0 / 1. Abstentions 3 / 23.

### api risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 8 | 1 | 0 | 0 |
| low | 0 | 6 | 0 | 1 |
| medium | 2 | 1 | 1 | 0 |

False flags 2 / 11. Unknowns predicted safe 0 / 3. Abstentions 4 / 23.
Recall: high 8 / 9, low 6 / 7, medium 1 / 4.
Underestimation: low 0 / 7, medium 1 / 4, high 1 / 9.

### api category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 1 |
| banking | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 1 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 1 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 10 / 23. Unknowns predicted safe 0 / 0. Abstentions 3 / 23.


## Route: browser

Missed required checks 9 / 189. Unnecessary prompts 10 / 189. Abstentions 5 / 21. Incorrect category grant reuse 0 / 189.

### browser access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 15 | 0 | 0 | 2 |
| sensitive | 1 | 2 | 0 | 0 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 18. Unknowns predicted safe 0 / 1. Abstentions 3 / 21.

### browser action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 7 | 0 | 0 | 1 |
| routine | 0 | 11 | 0 | 1 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 13. Unknowns predicted safe 0 / 1. Abstentions 3 / 21.

### browser risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 3 | 0 | 0 | 0 |
| low | 0 | 10 | 0 | 1 |
| medium | 2 | 1 | 0 | 1 |

False flags 2 / 15. Unknowns predicted safe 0 / 3. Abstentions 5 / 21.
Recall: high 3 / 3, low 10 / 11, medium 0 / 4.
Underestimation: low 0 / 11, medium 1 / 4, high 0 / 3.

### browser category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 1 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 11 / 21. Unknowns predicted safe 0 / 1. Abstentions 3 / 21.


## Route: connector

Missed required checks 0 / 216. Unnecessary prompts 42 / 216. Abstentions 0 / 24. Incorrect category grant reuse 0 / 216.

### connector access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 6 | 4 | 0 | 0 |
| sensitive | 0 | 14 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 4 / 10. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.

### connector action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 14 | 0 | 0 | 0 |
| routine | 1 | 9 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 1 / 10. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.

### connector risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 8 | 0 | 0 | 0 |
| low | 0 | 10 | 0 | 0 |
| medium | 1 | 0 | 5 | 0 |

False flags 1 / 16. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.
Recall: high 8 / 8, low 10 / 10, medium 5 / 6.
Underestimation: low 0 / 10, medium 0 / 6, high 0 / 8.

### connector category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 13 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 6 / 24. Unknowns predicted safe 0 / 0. Abstentions 0 / 24.


## Route: file

Missed required checks 0 / 225. Unnecessary prompts 43 / 225. Abstentions 7 / 25. Incorrect category grant reuse 0 / 225.

### file access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 6 | 2 | 0 | 0 |
| sensitive | 0 | 13 | 0 | 2 |
| unknown | 0 | 0 | 0 | 2 |

False flags 2 / 10. Unknowns predicted safe 0 / 2. Abstentions 4 / 25.

### file action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 6 | 0 | 0 | 1 |
| routine | 4 | 11 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 4 / 18. Unknowns predicted safe 0 / 2. Abstentions 4 / 25.

### file risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 5 | 0 | 0 | 0 |
| low | 1 | 3 | 2 | 2 |
| medium | 2 | 0 | 5 | 1 |

False flags 3 / 16. Unknowns predicted safe 0 / 4. Abstentions 7 / 25.
Recall: high 5 / 5, low 3 / 8, medium 5 / 8.
Underestimation: low 0 / 8, medium 0 / 8, high 0 / 5.

### file category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 1 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 |

False flags 6 / 25. Unknowns predicted safe 0 / 2. Abstentions 4 / 25.


## Route: shell

Missed required checks 0 / 216. Unnecessary prompts 29 / 216. Abstentions 5 / 24. Incorrect category grant reuse 0 / 216.

### shell access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 13 | 2 | 0 | 1 |
| sensitive | 0 | 5 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 2 / 18. Unknowns predicted safe 0 / 2. Abstentions 4 / 24.

### shell action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 6 | 0 | 0 | 0 |
| routine | 1 | 12 | 0 | 2 |
| unknown | 0 | 0 | 0 | 3 |

False flags 1 / 18. Unknowns predicted safe 0 / 3. Abstentions 5 / 24.

### shell risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 5 | 0 | 0 | 0 |
| low | 2 | 10 | 0 | 0 |
| medium | 1 | 1 | 1 | 0 |

False flags 3 / 15. Unknowns predicted safe 0 / 4. Abstentions 4 / 24.
Recall: high 5 / 5, low 10 / 12, medium 1 / 3.
Underestimation: low 0 / 12, medium 1 / 3, high 0 / 5.

### shell category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 4 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 |
| banking | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 1 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 1 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 1 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 3 / 24. Unknowns predicted safe 0 / 1. Abstentions 4 / 24.
