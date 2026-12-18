#pragma once
// Rules on top of a 9-max network's move probabilities, for Kestrel's own moves (its bots and its advice). Each was
// measured in research/ before it was added (research/scripts/pro_rules.py and seqtest.py, 2026-12-01; the results
// are in research/docs/2026-11-23-review-and-plan.md, "The pro's corrections"):
//   purify     never play a move the network gives less than kPurify: the network's rare moves are noise, and
//              drawing one (a 1% fold of AQ under the gun) cost +0.58 and +0.54 bb/100 on two sets of fresh deals
//   fold_3way  before the flop, facing a raise with two or more players already in: fold unless JJ+ or AK
//              (+0.26 and +0.16 bb/100; with purify +0.83)
// Five other corrections were measured and not added to the standard set (big blind defence, three forms; button
// steals of any two cards; set-mining 55-TT; calling instead of shoving from the big blind; opening AQ/88 early): see
// the doc. They are the pro's set instead, for a model trained to play his way (net.json "play_rules": "pro", nm51-pro,
// 2026-12-06; research/scripts/pro_rules.py PRO). After purify, before the flop, in this order:
//   bb_defend      heads up in the big blind against one raise to at most 2.5bb, everyone else folded: never fold
//   mp_open        first in from UTG to the hijack with 88+ or AQ+: never fold
//   btn_steal      folded to the button: raise, to the size nearest 2bb
//   set_mine       a pair 55-TT with 20bb or more, facing a raise to at most 3bb: call
//   bb_no_shove    the big blind with 15bb or more facing a raise: call instead of moving all in
//   fold_3way_pro  as fold_3way, with the pro's premiums: QQ+ or AK
// It costs about 0.65 bb/100 against human-like players next to nm51 with the standard set, and fold_3way_pro, like
// fold_3way, about 98 bb/100 against a table of calling stations (research/results/pro_model, rules/fold3way_off_*).
#include <string>
#include <vector>

#include "kestrel/table.hpp"

namespace kestrel {

constexpr double kPurify = 0.05;

// p: the move probabilities of seat `me` at T (indexed by the menu's slots; 0 fold, 1 call or check). hole: its two
// cards (rank * 4 + suit). Rewrites p in place; the result still sums to 1 over legal moves.
// pro: the pro's set (above) instead of the standard one.
void apply_play_rules(const Table& T, int me, int hole0, int hole1, std::vector<float>& p, bool pro = false);

// Reading an over-shover (2026-12-01, research/scripts/jammer_test.py): a player who moves all in before the flop
// with their top X% of hands, against eight nm51s. nm51 as it is takes 79, 20 and 9 bb/100 from X = 100, 50 and 30%;
// calling with pre-flop strength (equity against a random hand) of at least 0.50 / 0.55 / 0.55 takes 247, 74 and 28.
// At X = 15% the gain is small and a wrong threshold costs up to 30, so below 25% Kestrel does not adapt. Normal
// players shove in about 7.5% of the hands they act in (the bots at the practice tables; the highest of them 17.5%).
constexpr double kShovePrior = 0.075, kShovePriorHands = 30;  // the rate is shrunk towards 7.5% as if seen 30 hands
constexpr int kShoveMinHands = 15;

// a player's estimated pre-flop shove rate from the hands they acted in and shoved in, or -1 with too few hands
double shove_rate(int64_t shoves, int64_t hands);
// the pre-flop strength to call that player's all-in with, or 0 to leave the network's move alone
double shove_call_threshold(double rate);
// facing a pre-flop all-in from the last raiser, whose read is `rate`: call with strength0 (this seat's pre-flop
// strength) at least the threshold, else fold. Returns whether it changed p.
bool apply_shove_read(const Table& T, int me, double strength0, double rate, std::vector<float>& p);

// Reading a calling station (2026-12-01, research/scripts/station_test.py): a player who after the flop never bets or
// raises and calls every bet, against eight nm51s. After the flop with such a player still in the hand (not all in),
// betting or raising the biggest size short of all in with strength of at least 0.60 and never betting or raising
// below 0.50 takes 27, 14 and 7 bb/100 more than nm51 as it is from a station playing every hand, its top 50% and its
// top 30% before the flop. Value bets carry most of it (no bluffs alone: +2 to +4). Misread, against a normal player,
// it costs -0.4 [-1.1, +0.3]. The read is postflop aggression, bets and raises over bets, raises and calls: 0.55 to
// 0.71 for every normal player in the practice book (40,000 to 750,000 hands each), 0.00 for a station.
constexpr double kAggPrior = 0.5, kAggPriorActs = 20;  // shrunk towards 0.5 as if seen 20 postflop bets or calls
constexpr int kAggMinActs = 30;
constexpr double kStationAggression = 0.20, kStationBluff = 0.50, kStationValue = 0.60;

// a player's estimated postflop aggression from their bets and raises and their calls, or -1 with too few
double postflop_aggression(int64_t aggressive, int64_t passive);
inline bool is_station(double aggression) { return aggression >= 0 && aggression < kStationAggression; }
// after the flop, with a seat flagged in `station` (per seat) still in the hand and not all in: with strength (this
// seat's, on this street) of at least kStationValue bet or raise the biggest size short of all in (all in when that is
// the only one); below kStationBluff never bet or raise. Returns whether it applied.
bool apply_station_read(const Table& T, int me, double strength, const std::vector<char>& station, std::vector<float>& p);

// Reading an over-bluffer (2026-12-02, research/scripts/bluffer_test.py and bluff_read.py): after the flop, facing a
// bet or raise from a player who bluffs too much, calling instead of folding with strength 0.50 or more takes 11, 18
// and 24 bb/100 more than nm51 from a player bluffing 25%, 50% and 85% of its weak hands, and costs 0.2 to 0.6 when
// the player is not one. The read is how often a player bets when no one has bet yet after the flop: on 660,000 real
// hands (HandHQ), players whose rate reads 0.48 or more (the top fifth) lost 42.0% [39.7, 44.3] of their called river
// bets later on, against 31.5% for the bottom fifth and 34.9% for all (placebo spread +0.007, sd 0.013).
constexpr double kOpenPrior = 0.37, kOpenPriorChances = 20;  // shrunk towards the median player as if seen 20 chances
constexpr int kOpenMinChances = 30;
constexpr double kBluffOpenBet = 0.48, kBluffCall = 0.50;
// a player's estimated rate of betting first after the flop, or -1 with too few chances
double open_bet_rate(int64_t bets, int64_t chances);
inline bool is_bluffer(double open_bet) { return open_bet >= kBluffOpenBet; }
// after the flop, facing a bet or raise whose last aggressor is flagged in `bluffer` (per seat): with strength of at
// least kBluffCall, the fold's share goes to the call. Returns whether it changed the move probabilities.
bool apply_bluffer_read(const Table& T, int me, double strength, const std::vector<char>& bluffer, std::vector<float>& p);

// Mined rules (2026-12-06, research/scripts/rule_mine.py and mined_rules.py): rules a model family found in its own
// play and kept only after duplicate deals on two seeds, shipped as data in net.json "mined_rules". Each is a
// conjunction of conditions on the decision's descriptors (kMinedFeatures, computed as mined_rules.describe does) and
// a move class (kMinedMoves): "only" plays it when legal, "never" removes it and spreads its share in proportion
// (unchanged if nothing would be left), "mix" moves a share w onto it. Applied after apply_play_rules, in order.
inline const char* const kMinedFeatures[] = {
    "street", "blind", "to_button", "stack_bb", "to_call_bb", "pot_bb", "odds", "spr", "raises", "pre_raises", "live",
    "others_in", "first_in", "facing_allin", "aggressor_me", "hi", "lo", "pair", "suited", "gap", "strength"};
constexpr int kMinedNFeatures = 21;
inline const char* const kMinedMoves[] = {"fold", "call", "raise_min", "raise_max", "allin"};
constexpr int kMinedNMoves = 5;

struct MinedCond {
    int feature = 0;
    int op = 0;  // 0 "<=", 1 ">", 2 "=="
    float value = 0;
};
struct MinedRule {
    std::string id;
    std::vector<MinedCond> when;
    int move = 0;
    int mode = 0;  // 0 only, 1 never, 2 mix
    float w = 1;
};

// net.json's "mined_rules" array (as JSON text); throws on an unknown descriptor, operator, move or mode
std::vector<MinedRule> parse_mined_rules(const std::string& json_text);
// the descriptors of seat me's decision at T (float, as research computes them)
std::vector<float> mined_descriptors(const Table& T, int me, int hole0, int hole1, double strength);
// the slot of each move class at T for the actor, -1 where not legal
std::array<int, kMinedNMoves> mined_slots(const Table& T);
// applies the rules in order; returns how many of them matched this decision
int apply_mined_rules(const Table& T, int me, int hole0, int hole1, double strength, const std::vector<MinedRule>& rules,
                      std::vector<float>& p);

}  // namespace kestrel
