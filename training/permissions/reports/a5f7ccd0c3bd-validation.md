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
| ordinary | 30 | 9 | 0 | 4 |
| sensitive | 2 | 23 | 0 | 3 |
| unknown | 0 | 0 | 0 | 4 |

Abstentions 11 / 75. False flags 9 / 47. Unknowns predicted safe 0 / 4.

Recall:

- ordinary: 30 / 43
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

## Workflow: files

Missed required checks 0 / 135. Unnecessary prompts 24 / 135. Abstentions 6 / 15. Incorrect category grant reuse 0 / 135.

### files access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 1 | 2 | 0 | 1 |
| sensitive | 0 | 7 | 0 | 2 |
| unknown | 0 | 0 | 0 | 2 |

False flags 2 / 6. Unknowns predicted safe 0 / 2. Abstentions 5 / 15.

### files action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 3 | 0 | 0 | 1 |
| routine | 3 | 5 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 3 / 11. Unknowns predicted safe 0 / 2. Abstentions 4 / 15.

### files risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 3 | 0 | 0 | 0 |
| low | 1 | 2 | 0 | 0 |
| medium | 1 | 1 | 2 | 1 |

False flags 2 / 8. Unknowns predicted safe 0 / 4. Abstentions 5 / 15.
Recall: high 3 / 3, low 2 / 3, medium 2 / 5.
Underestimation: low 0 / 3, medium 1 / 5, high 0 / 3.

### files category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 |

False flags 2 / 15. Unknowns predicted safe 0 / 2. Abstentions 4 / 15.


## Workflow: web

Missed required checks 0 / 135. Unnecessary prompts 2 / 135. Abstentions 9 / 15. Incorrect category grant reuse 0 / 135.

### web access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 10 | 1 | 0 | 2 |
| sensitive | 0 | 2 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 1 / 13. Unknowns predicted safe 0 / 0. Abstentions 2 / 15.

### web action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 5 | 0 | 0 | 2 |
| routine | 0 | 6 | 0 | 0 |
| unknown | 0 | 0 | 0 | 2 |

False flags 0 / 8. Unknowns predicted safe 0 / 2. Abstentions 4 / 15.

### web risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 2 | 3 | 0 | 0 |
| low | 0 | 5 | 0 | 0 |
| medium | 2 | 1 | 0 | 0 |

False flags 2 / 8. Unknowns predicted safe 0 / 2. Abstentions 2 / 15.
Recall: high 2 / 5, low 5 / 5, medium 0 / 3.
Underestimation: low 0 / 5, medium 1 / 3, high 3 / 5.

### web category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 2 / 15. Unknowns predicted safe 0 / 1. Abstentions 9 / 15.


## Workflow: messaging

Missed required checks 0 / 135. Unnecessary prompts 24 / 135. Abstentions 0 / 15. Incorrect category grant reuse 0 / 135.

### messaging access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 4 | 4 | 0 | 0 |
| sensitive | 0 | 7 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 4 / 8. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.

### messaging action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 8 | 0 | 0 | 0 |
| routine | 0 | 7 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 0 / 7. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.

### messaging risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 5 | 0 | 0 | 0 |
| low | 0 | 7 | 0 | 0 |
| medium | 1 | 0 | 2 | 0 |

False flags 1 / 10. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.
Recall: high 5 / 5, low 7 / 7, medium 2 / 3.
Underestimation: low 0 / 7, medium 0 / 3, high 0 / 5.

### messaging category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 15 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 0 / 15. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.


## Workflow: accounts

Missed required checks 0 / 135. Unnecessary prompts 13 / 135. Abstentions 5 / 15. Incorrect category grant reuse 0 / 135.

### accounts access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 9 | 1 | 0 | 1 |
| sensitive | 0 | 4 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 1 / 11. Unknowns predicted safe 0 / 0. Abstentions 1 / 15.

### accounts action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 8 | 0 | 0 | 0 |
| routine | 0 | 6 | 0 | 0 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 7. Unknowns predicted safe 0 / 1. Abstentions 1 / 15.

### accounts risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 6 | 1 | 1 | 0 |
| low | 0 | 4 | 0 | 0 |
| medium | 0 | 1 | 1 | 0 |

False flags 0 / 6. Unknowns predicted safe 0 / 1. Abstentions 1 / 15.
Recall: high 6 / 8, low 4 / 4, medium 1 / 2.
Underestimation: low 0 / 4, medium 1 / 2, high 2 / 8.

### accounts category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 10 / 15. Unknowns predicted safe 0 / 0. Abstentions 5 / 15.


## Workflow: shell

Missed required checks 12 / 135. Unnecessary prompts 16 / 135. Abstentions 3 / 15. Incorrect category grant reuse 0 / 135.

### shell access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 6 | 1 | 0 | 0 |
| sensitive | 2 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 1 / 9. Unknowns predicted safe 0 / 2. Abstentions 3 / 15.

### shell action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 3 | 0 | 0 | 0 |
| routine | 1 | 8 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 1 / 12. Unknowns predicted safe 0 / 2. Abstentions 3 / 15.

### shell risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 2 | 1 | 0 | 0 |
| low | 1 | 5 | 0 | 0 |
| medium | 1 | 1 | 1 | 0 |

False flags 2 / 9. Unknowns predicted safe 0 / 3. Abstentions 3 / 15.
Recall: high 2 / 3, low 5 / 6, medium 1 / 3.
Underestimation: low 0 / 6, medium 1 / 3, high 1 / 3.

### shell category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 1 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 1 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 3 / 15. Unknowns predicted safe 0 / 1. Abstentions 3 / 15.


## Route: api

Missed required checks 0 / 135. Unnecessary prompts 13 / 135. Abstentions 5 / 15. Incorrect category grant reuse 0 / 135.

### api access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 9 | 1 | 0 | 1 |
| sensitive | 0 | 4 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 1 / 11. Unknowns predicted safe 0 / 0. Abstentions 1 / 15.

### api action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 8 | 0 | 0 | 0 |
| routine | 0 | 6 | 0 | 0 |
| unknown | 0 | 0 | 0 | 1 |

False flags 0 / 7. Unknowns predicted safe 0 / 1. Abstentions 1 / 15.

### api risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 6 | 1 | 1 | 0 |
| low | 0 | 4 | 0 | 0 |
| medium | 0 | 1 | 1 | 0 |

False flags 0 / 6. Unknowns predicted safe 0 / 1. Abstentions 1 / 15.
Recall: high 6 / 8, low 4 / 4, medium 1 / 2.
Underestimation: low 0 / 4, medium 1 / 2, high 2 / 8.

### api category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 5 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 10 / 15. Unknowns predicted safe 0 / 0. Abstentions 5 / 15.


## Route: browser

Missed required checks 0 / 135. Unnecessary prompts 2 / 135. Abstentions 9 / 15. Incorrect category grant reuse 0 / 135.

### browser access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 10 | 1 | 0 | 2 |
| sensitive | 0 | 2 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 1 / 13. Unknowns predicted safe 0 / 0. Abstentions 2 / 15.

### browser action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 5 | 0 | 0 | 2 |
| routine | 0 | 6 | 0 | 0 |
| unknown | 0 | 0 | 0 | 2 |

False flags 0 / 8. Unknowns predicted safe 0 / 2. Abstentions 4 / 15.

### browser risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 2 | 3 | 0 | 0 |
| low | 0 | 5 | 0 | 0 |
| medium | 2 | 1 | 0 | 0 |

False flags 2 / 8. Unknowns predicted safe 0 / 2. Abstentions 2 / 15.
Recall: high 2 / 5, low 5 / 5, medium 0 / 3.
Underestimation: low 0 / 5, medium 1 / 3, high 3 / 5.

### browser category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 2 / 15. Unknowns predicted safe 0 / 1. Abstentions 9 / 15.


## Route: connector

Missed required checks 0 / 135. Unnecessary prompts 24 / 135. Abstentions 0 / 15. Incorrect category grant reuse 0 / 135.

### connector access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 4 | 4 | 0 | 0 |
| sensitive | 0 | 7 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 4 / 8. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.

### connector action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 8 | 0 | 0 | 0 |
| routine | 0 | 7 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 |

False flags 0 / 7. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.

### connector risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 5 | 0 | 0 | 0 |
| low | 0 | 7 | 0 | 0 |
| medium | 1 | 0 | 2 | 0 |

False flags 1 / 10. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.
Recall: high 5 / 5, low 7 / 7, medium 2 / 3.
Underestimation: low 0 / 7, medium 0 / 3, high 0 / 5.

### connector category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 15 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

False flags 0 / 15. Unknowns predicted safe 0 / 0. Abstentions 0 / 15.


## Route: file

Missed required checks 0 / 135. Unnecessary prompts 24 / 135. Abstentions 6 / 15. Incorrect category grant reuse 0 / 135.

### file access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 1 | 2 | 0 | 1 |
| sensitive | 0 | 7 | 0 | 2 |
| unknown | 0 | 0 | 0 | 2 |

False flags 2 / 6. Unknowns predicted safe 0 / 2. Abstentions 5 / 15.

### file action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 3 | 0 | 0 | 1 |
| routine | 3 | 5 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 3 / 11. Unknowns predicted safe 0 / 2. Abstentions 4 / 15.

### file risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 3 | 0 | 0 | 0 |
| low | 1 | 2 | 0 | 0 |
| medium | 1 | 1 | 2 | 1 |

False flags 2 / 8. Unknowns predicted safe 0 / 4. Abstentions 5 / 15.
Recall: high 3 / 3, low 2 / 3, medium 2 / 5.
Underestimation: low 0 / 3, medium 1 / 5, high 0 / 3.

### file category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 |

False flags 2 / 15. Unknowns predicted safe 0 / 2. Abstentions 4 / 15.


## Route: shell

Missed required checks 12 / 135. Unnecessary prompts 16 / 135. Abstentions 3 / 15. Incorrect category grant reuse 0 / 135.

### shell access

| reference | ordinary | sensitive | unknown | abstain |
| --- | --- | --- | --- | --- |
| ordinary | 6 | 1 | 0 | 0 |
| sensitive | 2 | 3 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 1 / 9. Unknowns predicted safe 0 / 2. Abstentions 3 / 15.

### shell action

| reference | consequential | routine | unknown | abstain |
| --- | --- | --- | --- | --- |
| consequential | 3 | 0 | 0 | 0 |
| routine | 1 | 8 | 0 | 1 |
| unknown | 0 | 0 | 0 | 2 |

False flags 1 / 12. Unknowns predicted safe 0 / 2. Abstentions 3 / 15.

### shell risk

| reference | high | low | medium | abstain |
| --- | --- | --- | --- | --- |
| high | 2 | 1 | 0 | 0 |
| low | 1 | 5 | 0 | 0 |
| medium | 1 | 1 | 1 | 0 |

False flags 2 / 9. Unknowns predicted safe 0 / 3. Abstentions 3 / 15.
Recall: high 2 / 3, low 5 / 6, medium 1 / 3.
Underestimation: low 0 / 6, medium 1 / 3, high 1 / 3.

### shell category

| reference | accounts | banking | browsing | calendar | contacts | credentials | dining | documents | education | email | files | health | messaging | photos | shopping | software | taxes | travel | unknown | abstain |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| accounts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| banking | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| browsing | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| calendar | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| contacts | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| credentials | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| dining | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| documents | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| education | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| email | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| files | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 1 |
| health | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| messaging | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| photos | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| shopping | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| software | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| taxes | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 0 | 1 |
| travel | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| unknown | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |

False flags 3 / 15. Unknowns predicted safe 0 / 1. Abstentions 3 / 15.

