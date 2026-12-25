# To do: making Kestrel play better

Requested 2026-12-20. Each item names what already exists (in Kestrel or in kestrel-research), what is missing, and
the test that decides it. Nothing changes how Kestrel plays until its test passes, registered before the run, as for
every model (`docs/design.md`). Items 1 to 5 are being worked on; 6 waits. Item 7 (speed) changes no play while each step stays bit for bit.

| # | Item | Status |
|---|---|---|
| 1 | Re-solving before the river, with a value network at the depth limit | to do |
| 2 | A heads-up pack trained with the faster solvers | to do |
| 3 | Value intervals that decide when to search | to do |
| 4 | Adapting to opponents, safely | to do |
| 5 | A finer game for the blueprint: potential-aware buckets on true earth-mover's distance, and a richer bet menu | to do |
| 6 | Full AIVAT for every gate | waits |
| 7 | Speed: the 9-max search, the river buckets, the network's multiply | 1–3 done 2026-12-20 (a search 4.6× faster, the same bits); 4–7 to do |
| 8 | Closing table screens and sessions from the web app | to do (requested 2026-12-20) |
| 9 | What a connector file can and cannot describe (limits, 2026-12-23) | known limits, no work started |
| 10 | The `real_money` field on connector files: keep it or drop it | kept for now (decided 2026-12-24) |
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
threads. Since 2026-12-21 Kestrel ships `headsup-pack-run10`: DCFR with pruning for 24 hours on a menu with
quarter-pot and three-pot first bets on the flop and turn (15.4 billion iterations; kestrel-research
2026-12-21-bet-menu-vs-run2 and 2026-12-21-run10-pack-ship-rerun). It replaced `headsup-pack-run2` as the default; run2, plain linear
MCCFR (12 hours, 21.5 billion iterations), stays available as `hu-blueprint-run2`.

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

## 7. Speed (profiled 2026-12-20)

Measured on the lab (Threadripper PRO 9975WX, AVX-512 and FMA; busy, load 72–80 on 64 threads, so absolute times
are high and the shares are what count), release build, nm51. `perf` needs root there, so each stage was timed by
hand. The 9-max search is the slowest thing Kestrel does (about 2 s a decision on 8 quiet cores, 3–5 s on the busy
lab); its time, 1,024 deals:

| Stage | Share |
|---|---|
| The network on the rollouts (`forward_batch`) | 71% |
| The network on the opponents' earlier moves (weighting the deals) | 19% |
| Dealing: buckets and hand ranks for every seat of every deal | 7.5% |
| Features, table steps, payoffs, table copies | 2.6% |

Pieces, one core:

| Piece | Time |
|---|---|
| `forward_batch`, 2,048 rows (4.44 MFLOP a row: input 230, hidden 512, four blocks) | 212 µs a row, 21 GFLOP/s; 46 GFLOP/s on 8 threads, 38 on 32 |
| `forward_batch`, 1 row; 64 rows | 344 µs; 268 µs a row, and slower on 8 or 32 threads than on one |
| `forward`, one spot (plain play) | 1.6 ms |
| `bucket_of`, 7 cards (river) | **36 µs**: it scores all 990 opponent holdings |
| `bucket_of`, 2 / 5 / 6 cards | 39 / 285 / 330 ns |
| `evaluate_7cards` | 59 ns |

**Done, 2026-12-20 (items 1–3):** a search on 8 threads went from 4.8–5.5 s to 0.9–1.2 s on the busy lab (1.2–1.5 s
on the AVX path, as most laptops would run), and a 2,048-row batch from 533 ms to 23 ms. Every path (AVX-512, AVX,
SSE; `KESTREL_SIMD=avx` or `sse` forces one) gives the network's outputs bit for bit as before on nm51 and nm17, a
seeded 30-deal search match gives every deal's result unchanged, and `tests/search.rs` checks the river lookup
against `bucket_of`. Apple Silicon keeps the portable multiply until step 7.

What to do, largest gain first. Each keeps the search's results bit for bit unless it says otherwise, checked by a
fingerprint of the outputs before and after (as `field_icm` was, PR #48):

1. **The multiply, wider and blocked.** The layer multiply is the C++'s 4-lane SSE tile, kept for exact parity; one
   core does 21 GFLOP/s where AVX-512 with FMA can do several times that. Bit for bit: put two (AVX2) or four
   (AVX-512) of the 4-lane tiles in one register, multiply then add as now (no FMA), and block rows and outputs so a
   weight block stays in cache (each layer's weights are 1 MB, re-read from L3 for every four rows today). Chosen at
   run time by CPU feature, the SSE path kept. Expected 2–4×. With FMA and a free summation order, more, but the
   search's results would change in the last bits (the network's own check is within 2e-3 of Python, so it would
   pass); that is a decision to take on its own.
2. **One pass per thread, not per layer.** `forward_batch` splits every layer, layer norm and GELU across threads
   and waits between them; on small batches threads make it slower, and 32 threads were slower than 8. Give each
   thread its rows for the whole network. Bit for bit.
3. **River buckets once per board, not per seat.** A deal scores 990 holdings for each of up to nine seats (36 µs
   each, about 330 µs a deal, 0.34 s a search on one core). Score the board's opponent holdings once, sort, and read
   each seat's strength from the sorted list (the win counts are halves and integers, so the sum is exact in any
   order). On the river every deal shares the board: once per search. Also deal the cards in sequence and compute
   the buckets on threads. Bit for bit; most of the 7.5%.
4. **Small batches serial.** Below a few hundred rows, run `forward_batch` on one thread (1 row: 0.34 ms on one,
   1.2 ms on 8). Bit for bit.
5. **`forward` for one spot.** Plain play's forward is a scalar loop, 1.6 ms against 0.34 ms through the batched
   path. Routing it through the tile changes its last bits (its sums are in another order), so only with item 1's
   decision; 1.6 ms is not felt at a table.
6. **Measured 2026-12-20 (busy lab, load about 53):**
   - The heads-up river re-solve in Rust matches research's `libresolve` on 159 logged river decisions (vectors
     regenerated with `kestrel_hu_vectors.py --resolve` from 400 Slumbot hands; worst gap 3.3e-3 against a 5e-3
     limit): 1.38 s a decision on one thread, 0.62 s on four (its root subtrees run on four), 0.81 s on eight. The
     C++ build measured 0.31 s on a quieter lab. Profiled the same day (one thread, 159 decisions): showdown payoffs
     32% of the solve, regret matching 23%, regret and average updates 15%, fold payoffs 15%. Precomputing each
     board's cards and ties, regret matching by action over contiguous hands, and nodes indexed by array instead of a
     hash map cut its CPU time 17% (81 s to 68 s on 60 decisions, three alternating rounds), bit for bit
     (`kestrel_resolve_check` now prints a fingerprint of every re-solved strategy). What is left is mostly the
     showdown's running f64 sums, serial in the C++'s order; going further means another order, past bit parity
     (the 5e-3 check against Python would still hold), a decision of its own. On the busy lab one thread beat four:
     the root's split across threads costs more than it saves when the machine is oversubscribed.
   - From a connector's message to Kestrel's answer (`think_ms` on each decision, and `act_ms` for the platform's
     round trip, now in every 9-max hand's `decisions` and decision event): on the local test platform, plain nm51
     2.0 ms median (5.4 ms p90, 68 decisions); with search 331 ms median (781 ms p90, 19 decisions). The platform's
     own round trip was 3–4 ms, locally; a real site adds its network time.

7. **A NEON kernel for Apple Silicon (and other ARM).** Macs on Apple Silicon get steps 2 and 3 but still multiply
   with the portable scalar tile. NEON's registers are four lanes wide, exactly the tile's lane, so a kernel that
   multiplies then adds (`vmulq_f32` then `vaddq_f32`, not the fused `vfmaq_f32`) keeps every lane's sum, bit for
   bit, with several (output, row) pairs in flight across its 32 registers. Checked as steps 1–3 were, on an ARM
   machine (the macOS CI runner builds and tests on arm64; the timing needs a Mac or an ARM server).

The test for each: the fingerprint (bit for bit) or the self-test (item 1 with FMA), the full suite, and the search
timed on the same spots before and after.

## 8. Closing table screens and sessions from the web app (requested 2026-12-20)

**Now:** every table started since the server came up stays in the hub (`tables` in `server.rs`), and the web app
shows each as a tab and a screen until the server restarts. A playing table can be stopped (`DELETE
/v1/sessions/{id}`, "Stop after this hand"), but a stopped or finished one cannot be closed, and the session list
only grows.

**To do:**
- A close button (×) on each table's tab and screen. On a playing table it asks first, stops it after the current
  hand, then closes; on a stopped or finished one it closes at once. Closing removes the table from the hub, so it is
  gone from `GET /v1/sessions` and from every open browser (an event on the stream), not only this one's view.
- Closing sessions in bulk: "Close finished" for every stopped or finished table at once.
- Closing is not deleting: the session's folder (`hands.jsonl`, `summary.json`) and its hands in `kestrel.db` are
  kept, and stay in the history views (`/v1/db/sessions`, `/v1/hands`). Deleting a past session's records is a
  separate action with its own confirmation, if wanted.
- The API is the access token's, as every other route: a new `POST /v1/sessions/{id}/close` (or `DELETE` with
  `?close=1`), and the desktop app's table list gets the same.

**Test:** start a practice table and a connector table; close one while playing (it finishes its hand and goes),
one after it finished; a second browser sees both go; the session folders and database rows are still there.

## 9. What a connector file can and cannot describe (2026-12-23)

Adding a bot platform is meant to be a YAML file in `connectors/`, with no code. Two limits decide when it is not:

1. **Texas hold'em only.** `connectors/connector.rs` refuses any `variant` other than `nlhe` when the file is loaded.
   Omaha (PLO) or another game is an engine change (cards, equity, buckets, models), not a connector file.
2. **The field spec is declarative.** A field is a JSON pointer (`/seat`) with optional `map: {...}`, `items: {...}`,
   `at:` and `scale` (`connectors/session.rs`, both reading the platform's state and writing the answer). It cannot
   compute. A platform that spreads its state over several pages or sends only changes (deltas) needs a small codec
   or transport extension in code, then a YAML file. This is a judgement from the features, not a list of every
   case.

**Test, when a platform needs either:** its connector file plus the extension plays a full test-platform session
with no fallbacks or errors, and the existing connectors' tests still pass.

## 10. The `real_money` field on connector files (2026-12-24)

Session restart (`POST /v1/sessions/{id}/restart`) refuses any connector whose file sets `real_money` to anything but
`false` (`server.rs`, the restart check). No connector declared this before, so the field is new with restart.

It is a second guard, not the main one: the real-money connectors in the repo are all desktop or VNC transports, which
restart already refuses by transport. **Decision (2026-12-24): keep it.** Dropping it is one check in `server.rs` and
its test cases.

**Open:** whether other features (or the connector loader itself) should read `real_money` too, and whether the
real-money connector files should set it explicitly.

