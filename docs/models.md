# Models and their rules

The networks Kestrel ships, the rules every model plays on top of its network, and the reads it makes of opponents.
To train your own, see [custom-models.md](custom-models.md).

## The models

`--model`, or the Model box of a new table:

| Model | Game | Notes |
|---|---|---|
| `nm51` | 9-max tournaments, 10-25bb, ICM | the default (2026-11-29): nm25 trained further against calling stations, bluffers, jammers and odd raise sizes; beats nm25 against each of them and is level with it head to head |
| `nm51-pro` | 9-max tournaments, 10-25bb, ICM | an option that plays a poker pro's preflop way (2026-12-06): nm51 trained on his six corrections, and Kestrel enforces them (`play_rules: pro`, below). About 0.65 bb/100 behind nm51 against human-like players; released over a failed gate, since the gate's bands check the very spots his rules change |
| `nm25-pro` | 9-max tournaments, 10-25bb, ICM | a pro model: nm25 trained on the pro's preflop corrections (2026-12-06); passed the pro family's gate (rules followed 90-99.9% by the network alone, level with nm51-pro) |
| `nm46-pro` | 9-max tournaments, 10-25bb, ICM | a pro model: nm46 trained on the pro's six corrections (2026-12-06); passed the pro family's gate, level with nm51-pro (-0.1 bb/100 [-0.7, +0.4]) |
| `nm51-pro2` | 9-max tournaments, 10-25bb, ICM | a pro model: the family's champion, nm51-pro trained with his rules on in its own games (+0.45 [+0.13, +0.76] bb/100 against nm51-pro) |
| `nm46` | 9-max tournaments, 10-25bb, ICM | an option for aggressive tables (2026-11-29): nm25 trained further against two maniacs and a stronger exploiter; about level with nm25 and nm51 head to head (−0.14 and −0.3 bb/100, neither clear of zero) |
| `nm25` | 9-max tournaments, 10-25bb, ICM | the previous default |
| `nm17` | 9-max tournaments | an earlier champion |
| `nm30` | progressive knockout (bounty) tournaments | calls wider as an opponent's bounty grows (42.9%, 44.0%, 46.0% for none, small and large) |
| `nm37` | 6-max cash, 50-250bb | **experimental**: a 30-minute exploiter still wins +5.6 bb/100 against it |

Every 9-max model keeps Kestrel's early-shove rule: it never shoves a real stack first in from the first two seats (Rules::early_shove_bb, 15bb).

## The pro models

**The pro models** (2026-12-06) are a second model family, built for a poker pro who wants Kestrel to play his way: each is a standard model trained on his preflop corrections and played with his rule set. nm51-pro is the first; nm51-pro2, nm51-pro trained further with his rules played in its own games, beat it (+0.45 [+0.13, +0.76] bb/100) and is the family's champion; nm25-pro and nm46-pro passed the family's gate and ship with it; nm17-pro failed it (poker-sense 3 of 9 checks, 4 needed) and is not shipped. The apps list them in their own group, and `/v1/engines` gives each model's `family` and `play_rules`.

**The pro's rule set**: a model whose `net.json` says `"play_rules": "pro"` (nm51-pro; a recipe's `play_rules: pro` puts it there) plays a poker pro's six preflop corrections on top of its network, after dropping moves under 5%: the big blind never folds heads up to one raise of at most 2.5bb; first in from UTG to the hijack, 88+ and AQ+ never fold; folded to the button, it raises to the size nearest 2bb with any two cards; a pair 55-TT with 20bb or more calls a raise of at most 3bb; the big blind with 15bb or more calls instead of moving all in; and in a raised pot two others are already in, it folds unless QQ+ or AK. Other models play the standard rules: the same 5% floor, and that fold with JJ+ or AK. nm51 trained on the pro's corrections follows them 89-99.9% of the time on its own (nm51: 9-94%). Against nm51 with the standard rules it is level against the rule bots and about 0.65 bb/100 behind against eight human-like players; either three-way fold costs about 98 bb/100 at a table of calling stations (research's `results/pro_model/` and `results/rules/`, in the private kestrel-research repository). Kestrel's rules match research's `pro_rules.py` on every decision of the self-test (`selftest_pro`).

## Mined rules

**Mined rules** (2026-12-06): a model can also carry rules its family found in its own play (research's `rule_mine.py`
and `rule_cycle.py`): conditions on 21 facts about the decision (street, position, stack, price to call, pot, players
in, the hand and its strength) and a move to always play or never play, kept only after winning on duplicate deals on
two seeds against copies of the model, the rule bots and eight human-like styles. They ship as data in `net.json`
(`"mined_rules"`), Kestrel applies them after the rule set above, `/v1/engines` gives each model's count and an
advice's `mined_rules` how many matched the spot. Kestrel matches research's `mined_rules.py` on every decision of the
self-test (`selftest_mined`, with test rules). No released model carries any yet: the first full mining round on
nm51-pro found none worth adding, although the miner finds a planted leak costing 4 bb/100.

## Measured rules

Tournament models also follow two measured rules (2026-12-01, `kestrel/src/core/play_rules.rs`): they never play a move their network gives less than 5% (a drawn 1% fold of AQ under the gun was the noise), and before the flop they fold a raised pot two or more others are already in unless they hold JJ+ or AK. Together +0.83 bb/100 against the network alone; five other preflop rules were measured and not added (research's `docs/2026-11-23-review-and-plan.md`, "The pro's corrections").

## Reading opponents

**Reading over-shovers** (2026-12-01): Kestrel counts how often each player moves all in before the flop (the opponent book for bot sessions, and every seat of a practice table, for the whole table). A player whose rate reads 25% or more after at least 15 hands (shrunk towards the normal 7.5% as if seen 30 hands) has their all-in called with pre-flop equity of 0.55 or better against a random hand (0.50 from a 75% rate), and folded otherwise. Against a player who shoves every hand, nm51 takes 79 bb/100 as it is and 247 so adapted; against a top-30% shover, 9 and 28 (research's `scripts/jammer_test.py`). Below 25% the gain is small and a wrong read costs more, so Kestrel plays its own strategy. The answer is marked `shove_read` in `/v1/decide`.

**Reading calling stations** (2026-12-01): Kestrel also counts each player's bets and raises against their calls after the flop. A player whose aggression reads below 0.20 after at least 30 of those (shrunk towards 0.5 as if seen 20) is a calling station. After the flop with one still in the hand, Kestrel bets or raises its biggest size short of all in with strength of 0.60 or better, and never bets or raises below 0.50 (no bluffs: a station calls them). Against a station that plays every hand this takes 28 bb/100 more than nm51's own play; against one that plays its top 30%, 8 more (research's `scripts/station_test.py`). Misread against a normal player it changes the result by −0.4 bb/100 [−1.1, +0.3], within noise. Normal players read 0.55 to 0.71. The answer is marked `station_read` in `/v1/decide`; a spot sent to `/v1/decide` can carry `"aggression": {player: value}`.

**Reading over-bluffers** (2026-12-02): Kestrel counts how often each player bets when no one has bet yet after the flop. A player whose rate reads 0.48 or more after at least 30 chances (shrunk towards 0.37, the median real player, as if seen 20) is read as an over-bluffer: facing their bet or raise after the flop, Kestrel calls instead of folding with strength 0.50 or more. On 660,000 real hands (HandHQ) such players lost 42% of their called river bets later on, against 35% for everyone and 31% for the most passive (research's `scripts/bluff_read.py`); against rule bluffers the call-down takes 11 to 24 bb/100 more than nm51's own play and costs 0.2 to 0.6 when the player is not one (research's `scripts/bluffer_test.py`). nm51 itself bets first 53% of the time, so on practice tables the read also fires against network seats; that costs −0.2 bb/100 [−0.9, +0.5]. The answer is marked `bluffer_read` in `/v1/decide`; a spot can carry `"open_bet": {player: value}`.
