# To do: making Kestrel play better

Requested 2026-12-20. Each item names what already exists (in Kestrel or in kestrel-research), what is missing, and
the test that decides it. Nothing changes how Kestrel plays until its test passes, registered before the run, as for
every model (`docs/design.md`). Items 1 to 5 are being worked on; 6 waits.

| # | Item | Status |
|---|---|---|
| 1 | Re-solving before the river, with a value network at the depth limit | to do |
| 2 | A heads-up pack trained with the faster solvers | to do |
| 3 | Value intervals that decide when to search | to do |
| 4 | Adapting to opponents, safely | to do |
| 5 | A finer game for the blueprint: potential-aware buckets on true earth-mover's distance, and a richer bet menu | to do |
| 6 | Full AIVAT for every gate | waits |
| — | Calibrated hand ranges (conformal) | done, 2026-12-20: `POST /v1/ranges`, `GET /v1/gossip/calibration?ranges=0.2` |

## 1. Re-solving before the river

**Sources:** DeepStack (Moravčík et al. 2017), safe nested subgame solving (Brown and Sandholm 2017), ReBeL (Brown
et al. 2020).

**Exists.** Kestrel re-solves heads-up rivers safely (`kestrel/src/core/resolve.rs`, the Burch gadget with CFR+, 500
iterations by default, a floor on the opponent's reach), measured +105 [+42, +168] against LBR with its floor.
Research has a safe turn re-solver with exact rivers (`blueprint/resolve_turn.cpp`), but it takes 322–501 s and up
to 2.3 GB a spot, and on 200 spots it did not beat the blueprint; the decision then (2026-11-27) was that the
blueprint's own leaves suffice. A depth-limited flop solve with a turn value MLP (`scripts/depth_limited.py`) agreed
with the full solve 0.77 of the time against the flop model's 0.80, at 526 s a spot. 9-max does no subgame solving:
it searches by rolling the network out (`ninemax_search.rs`).

**Missing.** What makes earlier re-solving fast enough to play is a value network at the depth limit: given both
players' ranges and the board, the counterfactual value of each hand, so a turn solve stops at the river instead of
enumerating 46 rivers. It was never built.

**Plan.**
1. Generate river spots from the blueprint's own play (ranges from its reach, as the turn re-solver builds them) and
   solve each with the river re-solver; the targets are each hand's counterfactual values.
2. Train a river value network (ranges in, values out; DeepStack's layout) and check it on held-out spots: error in
   pots, and the exploitability of a turn solve that uses it against one that enumerates rivers.
3. A depth-limited safe turn re-solve in Kestrel using the network.

**Test (registered first).** The turn re-solve with the network against the river-only bot: a duplicate match
(the head-to-head harness), LBR, then Slumbot with luck adjustment. Pass: better than river-only on LBR and no worse
head to head, within a time budget of 2 s a turn decision on the lab.

## 2. A heads-up pack from the faster solvers

**Sources:** Discounted CFR (Brown and Sandholm 2019), Predictive CFR+ (Farina et al. 2021).

**Exists.** The trainer has both (`blueprint/mccfr.cpp --dcfr`, `--pcfr`; `mccfr_vec.cpp`). At three hours, LBR
read about +100 for plain linear MCCFR (run4), +60 for DCFR, +30 for PCFR+ and +35 for vector CFR on half the
threads. The pack Kestrel ships (`headsup-pack-run2`) is still plain linear MCCFR (12 hours, 21.5 billion
iterations).

**Missing.** A pack trained with PCFR+ (or vector DCFR) for as long as run2, gated and shipped.

**Plan.** Train for 12 hours with the same 200 buckets, export it as the pack, run Kestrel's self-test on it.

**Test (registered first).** Against run2: in-abstraction best response (`br_vec`), LBR, and the duplicate match,
with and without the river re-solve. Pass: lower exploitability on both measures and no worse head to head; then
release as `headsup-pack-run<N>`.

## 3. Value intervals that decide when to search

**Sources:** conformal regression and conformalised quantile regression (Romano et al. 2019); research's idea file,
proposal 4.

**Exists.** The 9-max network has a value head (`net.rs`); the 9-max search falls back to the network when its
samples are too few (`ninemax_search.rs`), the only gating today. Heads-up river re-solves take about 0.3 s each and
are never skipped; the heads-up pack keeps no values.

**Missing.** An interval around the network's value, calibrated on positions where the search's answer is known,
and a rule: search only when the interval is wide.

**Plan.** Sample 9-max decision points from self-play, run the network and the search on each, calibrate split
conformal intervals on half.

**Test (registered first).** Coverage within 2 points of target, and the interval's width predicting "the search
changes the action" at AUC ≥ 0.65. Only then a gated bot against the always-search bot in a duplicate match: no worse
in bb/100 and faster per decision.

## 4. Adapting to opponents, safely

**Sources:** safe opponent exploitation (Ganzfried and Sandholm 2015), restricted Nash response (Johanson et al.
2007), data-biased response (Johanson and Bowling 2009). Each bounds what an exploit can lose to a player who is not
what the model thinks.

**Exists.** The opponent book (`connectors/opponents.rs`) keeps per-player counts, with a forgetting window for
players who change; Kestrel reads over-shovers, calling stations and over-bluffers from them and adjusts a few spots
(`core/play_rules.rs`). Calibrated ranges per hand (`core/ranges.rs`). Research's adaptive bot won against weak bots
but lost −22.9 [−96, +47] bb/100 to Slumbot: its call-down rule against aggressive players backfired against a strong
one. Online threshold updates per opponent did not pass (2026-12-20-adaptive-ranges).

**Missing.** A general, bounded way to move away from the model's own play, in Rust:
1. **An opponent model per player:** the action model of `core/ranges.rs` with a per-player offset per street and
   action, shrunk towards the population by the number of hands seen (an empirical-Bayes prior), so a player seen 20
   hands is barely moved and one seen 2,000 is read on their own.
2. **A response with a loss bound:** at a decision, compare the model's action with the best response to the
   opponent's modelled range (equity against the calibrated set). Deviate only when (a) the gain under the model is
   above a margin, (b) the loss if the opponent plays like the population instead is under a cap, and (c) the cap
   grows with the hands seen and with what exploiting this player has already won (the safe-exploitation rule: risk
   only what was gained above the game's value).
3. **Learning from play, without touching the shared weights:** feedback from opponents does adjust a network, but
   only a small per-opponent (or per-pool) adapter on top of the shipped one: logit offsets or a low-rank layer,
   fitted in batches from that opponent's finished hands (and gossip's), regularised towards zero so it starts as
   the base model. The base network changes only through the training pipeline and its gate. Updating the base
   weights online from live play is ruled out: an opponent could steer it (feed it a pattern, then switch), a few
   hundred noisy hands would undo what self-play learned, and a model that changes every hand has no version a gate
   can judge or a rollback can restore. The adapter is versioned with the opponent's book and can be dropped.
4. **A kill switch:** stop exploiting a player whose results under exploitation fall below the model's own baseline
   by more than chance (luck-adjusted), and record it.

**Test (registered first).** The test platform's bots, which include a calling station, a maniac-like odd raiser, a
tight player and one that switches from tight to station after 150 hands: the adaptive bot against the plain model
in duplicate, with all-in luck adjustment. Pass: better against the exploitable bots, no worse than −2 bb/100 against
the tight bot, the switcher's later hands and Slumbot. Only for Kestrel's own tables and the test platform; never
for real-money play.

## 5. A finer game for the blueprint: buckets and bet sizes

**Sources:** potential-aware imperfect-recall abstraction with EMD (Ganzfried and Sandholm 2014).

**Exists.** Equity-squared percentile buckets (200 a street) in the shipped pack; potential-aware buckets in
`blueprint/abstraction_pa.cpp` (50-bin next-street histograms, k-means with k = 500), but with squared L2 between
cumulative histograms standing in for EMD and the next street's histograms not themselves clustered (the paper
measures distance over the next street's clusters). Measured level: run4 (potential-aware) matched run2 on LBR, and
9-max nm33 against nm31 read −0.4/+0.2 bb/100.

**Missing.** The paper's version: river buckets first, then turn histograms over river clusters with EMD on the
ground distance between those clusters, then the flop over turn clusters.

**Plan.** Implement it in `abstraction_pa.cpp` (or a sibling), train heads-up with PCFR+ on it for the same hours as
item 2's pack.

**Test (registered first).** Against item 2's pack at equal training time: best response cannot compare across
abstractions, so LBR and the duplicate match. Pass: better on LBR and no worse head to head. Given two level results
before it, the expected gain is small; it runs after items 2 and 1.

**The bet menu (from Slumbot).** Slumbot's strength is mostly scale and care in the abstraction, including more bet
sizes than ours. The tree has four post-flop bets (⅓, ⅔, 1 and 2 pots), raises to pot or 2.5×, and all-in
(277,406 nodes); an opponent's bet off the menu is mapped to the sizes either side by pseudo-harmonic translation
(Ganzfried and Sandholm 2013; `core/headsup.rs`), with the river re-solve correcting what it can.

- **Plan.** A menu with more sizes where they matter most (small and overbets: ¼, ½, ¾, 1¼ and 3 pots; a min-raise
  and a 3× raise), measured first by tree size and memory (`mccfr --dry-run`), then trained with item 2's solver for
  the same hours. Where the tree grows too large, extra sizes go only on the flop and turn, which the river
  re-solve cannot reach.
- **Test (registered first).** Both bet menus must be judged on the same footing: LBR with its own bet sizes, and a
  dedicated off-menu probe (an opponent that bets only the sizes neither menu has: 0.4, 0.8, 1.5 pots), plus the
  duplicate match. Pass: lower LBR and lower loss to the off-menu probe, no worse head to head, within Kestrel's
  memory and decision-time budgets.
- Buckets and bet sizes both change what the blueprint is trained on, so each is tested alone before they are
  combined.

## 6. Full AIVAT (waits)

**Source:** AIVAT (Burch et al. 2018). `aivat_lite.py` adjusts all-in equity and card luck (variance 1.5–1.8×
lower); full AIVAT uses the bot's own values at every decision and should cut the hands each gate needs several times.
