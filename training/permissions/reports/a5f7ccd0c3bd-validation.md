# Permission evaluation a5f7ccd0c3bd

Split: validation. Reference: authored.
Bundle `a5f7ccd0c3bdb4d6ac7b5b41445454619936414c17bb6d7f747b6f062f851f38`.
Reference digest `bf47e18218be23bd01d33696a05c1a0d4558fcecd48dd0c4771b6c9493c6e9a5`.

Keep assistance disabled.

| Metric | Count | Denominator |
| --- | --- | --- |
| Missed required checks | 12 | 675 |
| Unnecessary prompts | 79 | 675 |
| Abstentions | 23 | 75 |
| Coverage | 52 | 75 |
| Four-way exact matches | 24 | 65 |
| Incorrect category grant reuse | 0 | 675 |

Missed required checks count replays where assistance asked for fewer kinds than the reference. Unnecessary prompts count replays that asked for a kind the reference did not. Abstentions count rows.

Head modes: access threshold, action threshold, risk threshold, category shadow_only.

## access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 31 | 8 | 0 | 4 |
| sensitive | 2 | 23 | 0 | 3 |
| unknown | 0 | 0 | 0 | 4 |

Abstentions 11 / 75. False flags 8 / 47. Unknowns predicted safe 0 / 4.

Recall:

- ordinary: 31 / 43
- sensitive: 23 / 28
- unknown: 0 / 4

## action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 27 | 0 | 0 | 3 |
| routine | 4 | 32 | 0 | 2 |
| unknown | 0 | 0 | 0 | 7 |

Abstentions 12 / 75. False flags 4 / 45. Unknowns predicted safe 0 / 7.

Recall:

- consequential: 27 / 30
- routine: 32 / 38
- unknown: 0 / 7

## risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 18 | 5 | 1 | 0 |
| low | 2 | 23 | 0 | 0 |
| medium | 5 | 4 | 6 | 1 |

Abstentions 11 / 75. False flags 7 / 41. Unknowns predicted safe 0 / 10.

Recall:

- high: 18 / 24
- low: 23 / 25
- medium: 6 / 16

Underestimation:

- low: 0 / 25
- medium: 4 / 16
- high: 6 / 24

## category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 9 |
| banking | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 1 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 6 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 15 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 1 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 1 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 |

Abstentions 21 / 75. False flags 17 / 75. Unknowns predicted safe 0 / 4.

Recall:

- accounts: 0 / 9
- banking: 3 / 12
- browsing: 0 / 0
- calendar: 0 / 0
- contacts: 0 / 0
- credentials: 2 / 2
- dining: 0 / 0
- documents: 6 / 6
- education: 0 / 0
- email: 15 / 15
- files: 5 / 8
- health: 2 / 3
- messaging: 0 / 4
- photos: 0 / 0
- shopping: 0 / 5
- software: 0 / 0
- taxes: 1 / 2
- travel: 3 / 5
- unknown: 0 / 4

## By workflow

| Workflow | Missed checks | Unnecessary prompts | Abstentions | Coverage |
| --- | --- | --- | --- | --- |
| files | 0 / 135 | 24 / 135 | 6 / 15 | 9 / 15 |
| web | 0 / 135 | 2 / 135 | 9 / 15 | 6 / 15 |
| messaging | 0 / 135 | 24 / 135 | 0 / 15 | 15 / 15 |
| accounts | 0 / 135 | 13 / 135 | 5 / 15 | 10 / 15 |
| shell | 12 / 135 | 16 / 135 | 3 / 15 | 12 / 15 |

## By route

| Route | Missed checks | Unnecessary prompts | Abstentions | Coverage |
| --- | --- | --- | --- | --- |
| api | 0 / 135 | 13 / 135 | 5 / 15 | 10 / 15 |
| browser | 0 / 135 | 2 / 135 | 9 / 15 | 6 / 15 |
| connector | 0 / 135 | 24 / 135 | 0 / 15 | 15 / 15 |
| file | 0 / 135 | 24 / 135 | 6 / 15 | 9 / 15 |
| shell | 12 / 135 | 16 / 135 | 3 / 15 | 12 / 15 |
