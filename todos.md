# Open items

As of 2026-12-16. Main is c167c22, Kestrel 0.5.8 is released and running on the lab, and no pull requests are open.
Nothing is half-done: each item below is waiting on a decision or a new idea.

## Decisions

### 1. The three-way fold: drop it or gate it

- **The rule:** in a raised pot before the flop that two or more others are already in, fold unless the hand is a
  premium.
  - Standard models play `fold_3way`, where a premium is JJ+ or AK.
  - Pro models play `fold_3way_pro`, where a premium is the pro's QQ+ or AK.
  - Code: `kestrel/core/src/play_rules.cpp` and `research/scripts/pro_rules.py`.
- **For keeping it:** in the overlay test on nm51 the rule was worth +0.26 bb/100.
- **Against it:** either version costs about 98 bb/100 at a table of calling stations (`research/results/rules/`;
  `kestrel/README.md`, "The pro's rule set").
- **The options:**
  - drop the rule;
  - or gate it, so that it doesn't apply when the table reads as calling stations. Kestrel has had a calling-station
    read since 0.5.5.
- **Either way:** change the rule and its entry in `kestrel/README.md` in the same commit, and replicate the evidence
  first (`.claude/skills/model-judging`).

### 2. The field-ICM default in multi-table tournaments

- **Now:** field ICM is on whenever a connector sends the field (`players_left`, plus `field_stacks` or
  `average_stack`). `game: {field_icm: off}` turns it off (`kestrel/connectors/src/session.cpp`).
- **Measured** with nm51 on the test platform, as a share of the prize pool, against the single-table view:

  | Field | Field ICM |
  | --- | --- |
  | 45 players, 9 paid, rule bots | −0.016 [−0.031, −0.000] |
  | 90 players, 14 paid, rule bots | +0.011 [−0.007, +0.028] |
  | a field of nm51 networks | −0.0068 [−0.0157, +0.0021] |

  It cashes less often and finishes high more often (`kestrel/docs/design.md`, Connector files).
- **The question:** should it be off by default, so a connector has to turn it on, or stay on?

### 3. Editing connectors through the public host name

- **Now:**
  - Adding or removing a connector (`POST` and `DELETE /v1/connectors`) works only from the computer Kestrel runs on,
    and never through a `--public-host` name, even with the access token.
  - The reason is that a connector says where Kestrel connects and which `KESTREL_*` variables (API keys) it sends
    there.
  - `--connector-edits token` lifts the restriction for anyone holding the token. The lab deployment doesn't set it.
- **The question:** should the lab's Kestrel accept connector edits through its public name? If not, connectors stay
  added on the lab itself.

## Ideas, no decision needed

- **The lab GPU is idle.** The pro rule cycle settled on nm51-pro2, the pro family's champion
  (`research/results/rules/cycle_pro2.json`). Training again needs a new recipe or idea.
- **nm17-pro is not shipped:** it passed 3 of 9 poker-sense checks, and 4 are needed
  (`research/results/models/nm17pro_gate.json`). It stays in `research/blueprint/`.
